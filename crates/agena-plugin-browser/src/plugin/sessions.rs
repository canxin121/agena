//! Session ownership and tool transactions over the embedded browser engine.

mod actions;
mod contexts;
mod observation;
pub(super) use observation::default_return_snapshot;
#[cfg(test)]
mod e2e_tests;
pub(super) mod handoff;
mod popups;
mod store;

use super::*;
use crate::driver::{
    BrowserAuthorization, BrowserDriver, BrowserRequestPolicy, CHROME_ERROR_DOCUMENT, CdpEvent,
    Document, PageEvents,
};
use crate::runtime::ChromeLease;
pub(super) use actions::BrowserActionInput;
use agena_plugin_host::sdk::PluginErrorKind;
use agena_plugin_host::sdk::permission_wait::Deadline;
pub(super) use contexts::BrowserContext;
use contexts::ContextAccess;
use contexts::ContextOwner;
pub(super) use observation::{BrowserSnapshotInput, browser_output};
use observation::{SnapshotOptions, browser_title_target};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use tokio::sync::{OwnedMutexGuard, mpsc};

pub(super) type BrowserOwner = agena_runtime_tools::TerminalOwner;

#[derive(Debug, Clone)]
pub(super) struct TabOpenedEvent {
    pub(super) page_id: String,
    pub(super) opener_page_id: String,
    pub(super) context_id: String,
}

struct TabEventBus(tokio::sync::broadcast::Sender<TabOpenedEvent>);

impl Default for TabEventBus {
    fn default() -> Self {
        let (tx, _) = tokio::sync::broadcast::channel(64);
        Self(tx)
    }
}

#[derive(Default)]
pub(super) struct BrowserSessions {
    local: ChromeRuntime,
    chrome_options: std::sync::Mutex<Option<ChromeOptions>>,
    global_network_override: std::sync::Mutex<Option<agena_domain::NetworkPermissionConfig>>,
    storage: Option<store::PersistentContextStore>,
    persistent: Mutex<BTreeMap<String, PersistentRuntimeEntry>>,
    activity_host: Option<Arc<dyn HostClient>>,
    plugin_generations: Mutex<std::sync::Weak<()>>,
    active_plugin: AtomicBool,
    root: Mutex<Option<BrowserRoot>>,
    pages: Mutex<BTreeMap<String, Arc<BrowserPage>>>,
    root_start: Mutex<()>,
    root_generation: AtomicU64,
    context_creation: Arc<Mutex<()>>,
    recent_frame: Mutex<Option<handoff::RecentFrame>>,
    pub(super) content: Mutex<super::browser_tools::ContentCache>,
    controls: std::sync::Mutex<BTreeMap<i64, std::sync::Weak<handoff::Control>>>,
    tab_events: TabEventBus,
}

pub(super) struct PersistentRuntimeEntry {
    pub(super) chrome: ChromeRuntime,
    pub(super) start_lock: Arc<Mutex<()>>,
    pub(super) context: Option<Arc<BrowserContext>>,
}

struct BrowserRoot {
    generation: u64,
    endpoint: String,
    driver: BrowserDriver,
    contexts: BTreeMap<String, Arc<BrowserContext>>,
}

pub(super) struct BrowserPage {
    pub(super) id: String,
    owner: BrowserOwner,
    last_actor: Mutex<BrowserOwner>,
    opener_id: Option<String>,
    pub(super) context: Arc<BrowserContext>,
    pub(super) driver: BrowserDriver,
    capture_console: bool,
    pub(super) preview: Option<ManagedPreviewTarget>,
    pub(super) uploads: Mutex<super::uploads::UploadStore>,
    gate: Arc<Mutex<()>>,
    control: Arc<handoff::Control>,
    activity: Mutex<PageActivity>,
    publish_gate: Mutex<()>,
    keep_alive: std::sync::Mutex<Option<ChromeLease>>,
}

impl BrowserPage {
    pub(super) fn is_keep_alive(&self) -> bool {
        self.keep_alive
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .is_some()
    }

    pub(super) fn set_keep_alive(&self, enabled: bool) -> SdkResult<bool> {
        let mut guard = self
            .keep_alive
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if enabled {
            if guard.is_none() {
                *guard = Some(self.context.lease()?);
            }
        } else {
            *guard = None;
        }
        Ok(guard.is_some())
    }

    pub(super) fn clear_keep_alive(&self) {
        *self
            .keep_alive
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = None;
    }
}

struct PageActivity {
    started_at_ms: i64,
    title: String,
    url: String,
    status: Option<BackgroundActivityStatus>,
}

/// Keep the action gate, Chrome lease, and callback identity until the last
/// command of a tool call has finished, including download cleanup.
pub(super) struct BrowserAccess {
    pub(super) page: Arc<BrowserPage>,
    _authorization: BrowserAuthorization,
    _lease: ChromeLease,
    _gate: OwnedMutexGuard<()>,
    _context: ContextAccess,
    pub(super) caller: BrowserOwner,
    _control: handoff::AgentAccess,
}

impl BrowserAccess {
    pub(super) fn cancel_requests(&self) {
        self._authorization.cancel_requests();
    }
}

impl BrowserSessions {
    pub(super) fn with_activity_host(host: Arc<dyn HostClient>) -> Self {
        Self::with_activity_host_and_storage(host, None)
    }

    pub(super) fn with_activity_host_and_storage(
        host: Arc<dyn HostClient>,
        storage_dir: Option<PathBuf>,
    ) -> Self {
        Self {
            activity_host: Some(host),
            storage: storage_dir.map(store::PersistentContextStore::open),
            ..Self::default()
        }
    }

    pub(super) fn activity_host(&self, fallback: &Arc<dyn HostClient>) -> Arc<dyn HostClient> {
        self.activity_host.as_ref().unwrap_or(fallback).clone()
    }

    pub(super) fn notify_tab_opened(
        &self,
        page_id: String,
        opener_page_id: String,
        context_id: String,
    ) {
        let _ = self.tab_events.0.send(TabOpenedEvent {
            page_id,
            opener_page_id,
            context_id,
        });
    }

    pub(super) fn subscribe_tab_events(&self) -> tokio::sync::broadcast::Receiver<TabOpenedEvent> {
        self.tab_events.0.subscribe()
    }

    pub(super) fn controller(
        self: &Arc<Self>,
        fake_ip_ranges: Vec<String>,
    ) -> Arc<dyn BrowserController> {
        let fallback: Arc<dyn HostClient> = Arc::new(agena_plugin_sdk::host_api::NoopHostClient);
        Arc::new(SessionBrowserController {
            state: Arc::downgrade(self),
            host: self.activity_host(&fallback),
            fake_ip_ranges,
        })
    }

    pub(super) async fn attach_plugin(&self) -> Arc<()> {
        let mut generations = self.plugin_generations.lock().await;
        let lease = generations.upgrade().unwrap_or_else(|| {
            let lease = Arc::new(());
            *generations = Arc::downgrade(&lease);
            lease
        });
        self.active_plugin.store(true, Ordering::Release);
        lease
    }

    pub(super) async fn detach_plugin(
        &self,
        lease: Option<Arc<()>>,
        host: &dyn HostClient,
    ) -> SdkResult<()> {
        let _generations = self.plugin_generations.lock().await;
        if lease.and_then(Arc::into_inner).is_some() {
            self.active_plugin.store(false, Ordering::Release);
            self.shutdown(host).await?;
        }
        Ok(())
    }

    pub(super) fn is_active(&self) -> bool {
        self.active_plugin.load(Ordering::Acquire)
    }

    pub(super) async fn running(&self) -> SdkResult<bool> {
        self.local.running().await
    }

    fn invocation_requires_sandbox() -> bool {
        agena_process::sandbox::enabled()
            && !agena_plugin_host::sdk::host_api::current_host_callback_context()
                .is_some_and(|context| context.sandbox_enabled == Some(false))
    }

    pub(super) fn render_runtime_available(&self) -> bool {
        self.require_render_runtime().is_ok()
    }

    pub(super) fn require_render_runtime(&self) -> SdkResult<()> {
        if !self.is_active() {
            return Err(PluginError::configuration_required(
                "web.fetch",
                "Enable the agena.browser plugin to render JavaScript pages.",
            ));
        }
        if Self::invocation_requires_sandbox()
            && !(self.chrome_options().mxc_sandbox
                && agena_process::sandbox_browser::is_supported())
        {
            return Err(PluginError::from_kind(
                PluginErrorKind::HostUnavailable,
                "JavaScript rendering inside the sandbox requires Linux MXC browser sandboxing (agena.browser mxc_sandbox: true). Use render_js: false for HTTP fetch or run in direct mode.",
            ));
        }
        Ok(())
    }

    pub(super) async fn render_endpoint(&self, host: &Arc<dyn HostClient>) -> SdkResult<String> {
        self.require_render_runtime()?;
        let mut options = self.chrome_options();
        if Self::invocation_requires_sandbox() {
            let sandbox_network = contexts::resolve_host_sandbox_network(host).await;
            if sandbox_network.is_none() {
                return Err(PluginError::from_kind(
                    PluginErrorKind::HostUnavailable,
                    "JavaScript rendering inside the sandbox could not resolve a native MXC network policy.",
                ));
            }
            options = options
                .with_sandbox_network(sandbox_network)
                .with_require_mxc_sandbox(true);
        } else if options.mxc_sandbox {
            let sandbox_network = contexts::resolve_host_sandbox_network(host).await;
            options = options.with_sandbox_network(sandbox_network);
        }
        self.local.endpoint(options).await
    }

    pub(super) fn set_chrome_options(&self, options: ChromeOptions) {
        *self
            .chrome_options
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(options);
    }

    pub(super) fn chrome_options(&self) -> ChromeOptions {
        self.chrome_options
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
            .unwrap_or_else(|| BrowserConfig::default().chrome_options())
    }

    pub(super) fn set_global_network_override(
        &self,
        network: Option<agena_domain::NetworkPermissionConfig>,
    ) {
        *self
            .global_network_override
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = network;
    }

    pub(super) fn global_network_override(&self) -> Option<agena_domain::NetworkPermissionConfig> {
        self.global_network_override
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }

    pub(super) fn lease(&self) -> SdkResult<ChromeLease> {
        self.local.lease()
    }

    async fn lock_page(&self, page: &Arc<BrowserPage>) -> SdkResult<OwnedMutexGuard<()>> {
        let guard = page.gate.clone().lock_owned().await;
        if !self.pages.lock().await.contains_key(&page.id) {
            return Err(PluginError::from_kind(
                PluginErrorKind::Disconnected,
                "The browser page has closed. Call browser.open to open a page.",
            ));
        }
        Ok(guard)
    }

    async fn close(
        &self,
        page: &Arc<BrowserPage>,
        status: BackgroundActivityStatus,
        message: &str,
        host: &dyn HostClient,
    ) -> SdkResult<()> {
        let _gate = self.lock_page(page).await?;
        self.close_locked(page, status, message, host).await
    }

    pub(super) async fn close_locked(
        &self,
        page: &BrowserPage,
        status: BackgroundActivityStatus,
        message: &str,
        host: &dyn HostClient,
    ) -> SdkResult<()> {
        page.context.root.close_target(&page.id).await?;
        page.driver.disconnect();
        self.finish_closed_page(page, status, message, host).await;
        Ok(())
    }

    async fn finish_closed_page(
        &self,
        page: &BrowserPage,
        status: BackgroundActivityStatus,
        message: &str,
        host: &dyn HostClient,
    ) {
        page.clear_keep_alive();
        self.pages.lock().await.remove(&page.id);
        self.content.lock().await.remove_page(&page.id);
        page.publish(status, Some(message), host).await;
    }

    async fn shutdown(&self, host: &dyn HostClient) -> SdkResult<()> {
        let root = {
            let mut root = self.root.lock().await;
            self.root_generation.fetch_add(1, Ordering::AcqRel);
            root.take()
        };
        if let Some(root) = &root {
            root.driver.disconnect();
        }
        let persistent_entries = std::mem::take(&mut *self.persistent.lock().await);
        let pages = std::mem::take(&mut *self.pages.lock().await);
        *self.content.lock().await = Default::default();
        let mut stopped = self.local.shutdown().await;
        for (_, entry) in persistent_entries {
            if let Some(ctx) = entry.context {
                ctx.root.close_browser().await;
                ctx.root.disconnect();
            }
            if let Err(error) = entry.chrome.shutdown().await
                && stopped.is_ok()
            {
                stopped = Err(error);
            }
        }
        for page in pages.values() {
            page.publish(
                BackgroundActivityStatus::Stopped,
                Some("Browser plugin stopped."),
                host,
            )
            .await;
        }
        stopped
    }
}

pub(super) fn action_timeout() -> PluginError {
    PluginError::timeout_with_public_detail(
        "browser action active deadline elapsed",
        "Browser action exceeded its time budget.",
    )
}

pub(super) fn document_changed() -> PluginError {
    PluginError::from_kind(
        PluginErrorKind::InvalidParams,
        "The browser document changed. Take a fresh observation.",
    )
}

impl BrowserPage {
    pub(super) fn shared(&self) -> bool {
        !matches!(&self.context.owner, ContextOwner::Session(_))
    }

    pub(super) async fn verify_preview_lease(&self) -> SdkResult<()> {
        if let Some(preview) = &self.preview {
            preview.validate().await.map_err(managed_preview::denied)?;
        }
        Ok(())
    }

    async fn verify_url(&self, raw: &str) -> SdkResult<()> {
        if raw == CHROME_ERROR_DOCUMENT {
            return Err(self
                .driver
                .navigation_error(&self.driver.main_frame().await?));
        }
        if raw == "about:blank" && self.opener_id.is_some() && self.preview.is_none() {
            return Ok(());
        }
        let url = url::Url::parse(raw).map_err(|error| PluginError::internal_error(&error))?;
        if let Some(preview) = &self.preview {
            return preview
                .validate_url(&url)
                .await
                .map_err(managed_preview::denied);
        }
        network_policy::validate_proxy_target(&url)
    }

    pub(super) async fn committed_url(&self) -> SdkResult<String> {
        let frame = self.driver.main_frame().await?;
        let url = frame["url"].as_str().expect("main frame URL checked");
        if url == CHROME_ERROR_DOCUMENT || frame["unreachableUrl"].is_string() {
            return Err(self.driver.navigation_error(&frame));
        }
        Ok(format!(
            "{url}{}",
            frame["urlFragment"].as_str().unwrap_or_default()
        ))
    }

    pub(super) async fn verify_committed_url(&self) -> SdkResult<()> {
        self.verify_url(&self.committed_url().await?).await
    }

    pub(super) async fn verify_navigation_scope(&self) -> SdkResult<()> {
        let frame = self.driver.main_frame().await?;
        let url = frame["url"].as_str().expect("main frame URL checked");
        if url == CHROME_ERROR_DOCUMENT {
            return match (&self.preview, frame["unreachableUrl"].as_str()) {
                (None, _) => Ok(()),
                (Some(_), Some(attempted)) => self.verify_url(attempted).await,
                (Some(_), None) => Err(self.driver.navigation_error(&frame)),
            };
        }
        self.verify_url(url).await
    }
}

struct SessionBrowserController {
    state: std::sync::Weak<BrowserSessions>,
    host: Arc<dyn HostClient>,
    fake_ip_ranges: Vec<String>,
}

#[async_trait]
impl BrowserController for SessionBrowserController {
    async fn browser_control(
        &self,
        session_id: i64,
        command: agena_plugin_sdk::browser::BrowserControlCommand,
        network: Option<Arc<dyn agena_plugin_sdk::browser::BrowserNetworkAuthority>>,
    ) -> SdkResult<agena_plugin_sdk::browser::BrowserControlResult> {
        let state = self.state.upgrade().ok_or_else(handoff::closed)?;
        state
            .operator_command(
                session_id,
                command,
                network,
                self.host.clone(),
                &self.fake_ip_ranges,
            )
            .await
    }

    async fn browser_stream(
        &self,
        session_id: i64,
        network: Option<Arc<dyn agena_plugin_sdk::browser::BrowserNetworkAuthority>>,
    ) -> SdkResult<agena_plugin_sdk::browser::BrowserStreamHandle> {
        let state = self.state.upgrade().ok_or_else(handoff::closed)?;
        Ok(state.open_operator_stream(session_id, network, self.fake_ip_ranges.clone()))
    }
}

/// Close an incompletely opened page even if the invoking tool was cancelled.
struct OpeningTarget {
    root: BrowserDriver,
    target: Option<String>,
}

impl OpeningTarget {
    async fn create(root: &BrowserDriver, context: Option<&str>) -> SdkResult<Self> {
        let root = root.clone();
        let context = context.map(str::to_owned);
        // Dropping the returned guard closes a target created after caller cancellation.
        tokio::spawn(async move {
            let target = root.create_blank_target(context.as_deref()).await?;
            Ok(Self {
                root,
                target: Some(target),
            })
        })
        .await
        .map_err(|error| PluginError::internal_error(&error))?
    }
}

impl Drop for OpeningTarget {
    fn drop(&mut self) {
        let Some(target) = self.target.take() else {
            return;
        };
        let root = self.root.clone();
        tokio::spawn(async move {
            if let Err(error) = root.close_target(&target).await {
                log_secondary_plugin_failure("close incomplete browser page", &error);
                root.disconnect();
            }
        });
    }
}

pub(super) fn browser_owner(context: &ToolInvokeContext<'_>) -> SdkResult<BrowserOwner> {
    Ok(BrowserOwner {
        workspace: if context.is_global() {
            PathBuf::new()
        } else {
            Path::new(context.workspace_root)
                .canonicalize()
                .map_err(|error| PluginError::internal_error(&error))?
        },
        session_id: Some(context.session_id),
    })
}

impl BrowserPlugin {
    async fn visible_page(
        &self,
        owner: &BrowserOwner,
        target: &str,
    ) -> SdkResult<Arc<BrowserPage>> {
        let missing = || {
            PluginError::invalid_params(
                "Browser page is unavailable. Use browser.list to find an accessible tab.",
            )
        };
        let page = self
            .browser_state
            .pages
            .lock()
            .await
            .get(target)
            .filter(|page| !page.driver.is_closed())
            .cloned()
            .ok_or_else(missing)?;
        if !self.can_access_context(owner, &page.context).await? {
            return Err(missing());
        }
        Ok(page)
    }

    async fn ensure_browser_controller(&self, control: &handoff::ControlState) -> SdkResult<()> {
        let host = self.state()?.host.clone();
        let fake_ip_ranges = self.config()?.fake_ip_ranges.clone();
        control
            .controller
            .get_or_try_init(|| async {
                let controller: Arc<dyn BrowserController> = Arc::new(SessionBrowserController {
                    state: Arc::downgrade(&self.browser_state),
                    host: self.browser_state.activity_host(&host),
                    fake_ip_ranges,
                });
                host.register_browser_controller(controller.clone()).await?;
                Ok(controller)
            })
            .await
            .map(|_| ())
    }

    pub(super) async fn browser_access(
        &self,
        context: &ToolInvokeContext<'_>,
        target: &str,
    ) -> SdkResult<BrowserAccess> {
        self.browser_access_until(
            context,
            target,
            false,
            &Deadline::new(Duration::from_secs(30)),
        )
        .await
    }

    pub(super) async fn browser_access_until(
        &self,
        context: &ToolInvokeContext<'_>,
        target: &str,
        download: bool,
        deadline: &Deadline,
    ) -> SdkResult<BrowserAccess> {
        deadline
            .run(self.admit_browser(context, target, download))
            .await
            .map_err(|_| {
                PluginError::from_kind(
                    PluginErrorKind::Timeout,
                    "Browser action timed out waiting for admission",
                )
            })?
    }

    async fn admit_browser(
        &self,
        context: &ToolInvokeContext<'_>,
        target: &str,
        download: bool,
    ) -> SdkResult<BrowserAccess> {
        let control = handoff::agent_access(self.browser_state.control(context.session_id)).await?;
        let caller = browser_owner(context)?;
        let page = self.visible_page(&caller, target).await?;
        let lease = page.context.lease()?;
        let context_use = if download {
            page.context.download_access().await?
        } else {
            ContextAccess::Read {
                _guard: page.context.access()?,
            }
        };
        let gate = self.browser_state.lock_page(&page).await?;
        self.require_page_access(&page).await?;
        {
            let mut last_actor = page.last_actor.lock().await;
            if *last_actor != caller {
                page.driver.invalidate_refs()?;
                if page.owner != caller {
                    // Delayed CDP logs cannot reliably be attributed across
                    // conversations after a shared tab changes hands.
                    page.driver.stop_retaining_diagnostics()?;
                }
                last_actor.clone_from(&caller);
            }
        }
        let authorization = page
            .driver
            .authorize(self.browser_request_policy(page.preview.clone())?)?;
        Ok(BrowserAccess {
            page,
            _authorization: authorization,
            _lease: lease,
            _gate: gate,
            _context: context_use,
            _control: control,
            caller,
        })
    }

    async fn require_page_access(&self, page: &BrowserPage) -> SdkResult<()> {
        if let Some(preview) = &page.preview {
            managed_preview::require_upstream_permission(preview, self.state()?.host.as_ref())
                .await?;
            page.verify_navigation_scope().await?;
        } else if page.shared() {
            let document = page.driver.document(None).await?;
            self.require_document_access(page, &document).await?;
            if page.driver.document(None).await? != document {
                return Err(document_changed());
            }
        }
        Ok(())
    }

    pub(super) async fn require_document_access(
        &self,
        page: &BrowserPage,
        document: &Document,
    ) -> SdkResult<()> {
        if document.url.starts_with("chrome-error://") && page.preview.is_none() {
            // Chrome error pages (failed navigations or blocked/unreachable iframes) hold no
            // remote network content; never block inspection, screenshots, or recovery on them.
            return Ok(());
        }
        if matches!(document.url.as_str(), "about:blank" | "about:srcdoc")
            || document.url.starts_with("data:")
            || document.url.starts_with("blob:")
        {
            if let Some(origin) = document
                .origin
                .as_deref()
                .filter(|origin| origin.starts_with("http://") || origin.starts_with("https://"))
            {
                let url = prepare_fetch_url(origin).map_err(PluginError::invalid_params)?;
                return self
                    .validate_browser_destination(page.preview.as_ref(), &url)
                    .await;
            }
            if page.preview.is_none()
                && (document.url.starts_with("data:") || document.url.starts_with("blob:"))
            {
                return Ok(());
            }
            return Err(PluginError::from_kind(
                PluginErrorKind::PolicyDenied,
                "Browser document has no verifiable network origin",
            ));
        }
        self.require_source_access(page, &document.url).await
    }

    pub(super) async fn require_source_access(
        &self,
        page: &BrowserPage,
        raw: &str,
    ) -> SdkResult<()> {
        let url = prepare_fetch_url(raw).map_err(PluginError::invalid_params)?;
        self.validate_browser_destination(page.preview.as_ref(), &url)
            .await
    }

    pub(super) async fn authorized_frame(
        &self,
        page: &BrowserPage,
        frame: Option<&str>,
    ) -> SdkResult<Document> {
        let doc = page.driver.document(frame).await?;
        if page.shared() || page.preview.is_some() || frame.is_some() {
            self.require_document_access(page, &doc).await?;
            if page.driver.document(frame).await? != doc {
                return Err(document_changed());
            }
        }
        Ok(doc)
    }

    pub(super) async fn validate_browser_destination(
        &self,
        preview: Option<&ManagedPreviewTarget>,
        url: &url::Url,
    ) -> SdkResult<()> {
        if managed_preview::authorize_request(preview, url, true, self.state()?.host.as_ref())
            .await?
        {
            return Ok(());
        }
        network_policy::require_browser_target(
            url,
            &self.config()?.fake_ip_ranges,
            self.state()?.host.as_ref(),
        )
        .await
    }

    fn browser_request_policy(
        &self,
        preview: Option<ManagedPreviewTarget>,
    ) -> SdkResult<BrowserRequestPolicy> {
        let host = self.state()?.host.clone();
        let fake_ip_ranges = self.config()?.fake_ip_ranges.clone();
        Ok(Arc::new(move |raw, is_document| {
            let host = host.clone();
            let fake_ip_ranges = fake_ip_ranges.clone();
            let preview = preview.clone();
            Box::pin(async move {
                let url = prepare_fetch_url(&raw).map_err(PluginError::invalid_params)?;
                if managed_preview::authorize_request(
                    preview.as_ref(),
                    &url,
                    is_document,
                    host.as_ref(),
                )
                .await?
                {
                    return Ok(());
                }
                network_policy::require_browser_target(&url, &fake_ip_ranges, host.as_ref()).await
            })
        }))
    }

    pub(super) async fn open_browser(
        &self,
        context: &ToolInvokeContext<'_>,
        input: &BrowserOpenInput,
    ) -> SdkResult<ToolInvokeOutput> {
        let deadline = Deadline::new(Duration::from_millis(input.timeout_ms));
        deadline
            .run(self.open_browser_page(context, input, &deadline))
            .await
            .map_err(|_| action_timeout())?
    }

    async fn open_browser_page(
        &self,
        context: &ToolInvokeContext<'_>,
        input: &BrowserOpenInput,
        deadline: &Deadline,
    ) -> SdkResult<ToolInvokeOutput> {
        let control = self.browser_state.control(context.session_id);
        let agent_access = handoff::agent_access(control.clone()).await?;
        let owner = browser_owner(context)?;
        let target = managed_preview::open_target(input)?;
        let selected = if let Some(id) = input.context_id.as_deref() {
            let selected = self.accessible_context(&owner, id).await?;
            if matches!(&target, managed_preview::OpenTarget::Preview(_))
                && !matches!(&selected.owner, ContextOwner::Session(_))
            {
                return Err(PluginError::invalid_params(
                    "Managed previews require a session-scoped browser context",
                ));
            }
            Some(selected)
        } else {
            None
        };
        let (url, preview) = match target {
            managed_preview::OpenTarget::Public(raw) => (
                prepare_fetch_url(raw).map_err(PluginError::invalid_params)?,
                None,
            ),
            managed_preview::OpenTarget::Preview(id) => {
                let preview = agena_web::managed_preview::resolve_managed_preview(
                    &owner.workspace,
                    &context.session_id.to_string(),
                    id,
                )
                .await
                .map_err(managed_preview::denied)?;
                (preview.url().clone(), Some(preview))
            }
        };
        self.validate_browser_destination(preview.as_ref(), &url)
            .await?;
        self.ensure_browser_controller(&agent_access).await?;
        let host = self.browser_state.activity_host(&self.state()?.host);
        let browser_context = match selected {
            Some(context) => context,
            None => self.default_context(owner.clone()).await?,
        };
        let _lease = browser_context.lease()?;
        let _context = browser_context.access()?;
        let mut opening =
            OpeningTarget::create(&browser_context.root, browser_context.cdp_context_id()).await?;
        let id = opening.target.clone().expect("newly opened target");
        let (events, event_rx) = mpsc::channel(512);
        let capture_console = self.config()?.capture_console_text;
        let driver = browser_context
            .root
            .connect_page(
                &browser_context.endpoint,
                &id,
                browser_context.cdp_context_id(),
                PageEvents::Activity {
                    sender: events,
                    capture_console,
                    allow_popups: preview.is_none(),
                    context_failure: self
                        .browser_state
                        .page_context_failure(&browser_context, host.clone()),
                },
            )
            .await?;
        let page = Arc::new(BrowserPage {
            id,
            last_actor: Mutex::new(owner.clone()),
            owner,
            opener_id: None,
            context: browser_context,
            driver,
            capture_console,
            preview,
            uploads: Mutex::default(),
            gate: Arc::new(Mutex::new(())),
            control,
            publish_gate: Mutex::default(),
            activity: Mutex::new(PageActivity {
                started_at_ms: chrono::Utc::now().timestamp_millis(),
                title: format!("Browser · {}", browser_title_target(&url)),
                url: url.to_string(),
                status: None,
            }),
            keep_alive: std::sync::Mutex::new(None),
        });
        if input.keep_alive {
            page.set_keep_alive(true)?;
        }
        let _authorization = page
            .driver
            .authorize(self.browser_request_policy(page.preview.clone())?)?;
        page.driver
            .action_and_settle(
                navigation_command(&url, input.timeout_ms),
                deadline.remaining(),
            )
            .await?;
        let snapshot = page.snapshot(&SnapshotOptions::default()).await?;
        let _gate = page.gate.lock().await;
        let mut pages = self.browser_state.pages.lock().await;
        if page.driver.is_closed() || page.context.root.is_closed() || page.context.is_retiring() {
            return Err(PluginError::from_kind(
                PluginErrorKind::Disconnected,
                "The browser context closed while opening the page",
            ));
        }
        pages.insert(page.id.clone(), page.clone());
        drop(pages);
        self.browser_state.observe(&page, event_rx, host.clone());
        page.publish_snapshot(&snapshot, host.as_ref()).await;
        opening.target = None;
        Ok(snapshot.output("Open browser page", serde_json::json!({
            "session_id": page.id,
            "context_id": page.context.id,
            "keep_alive": page.is_keep_alive(),
            "preview_id": page.preview.as_ref().map(ManagedPreviewTarget::preview_id),
            "preview_generation": page.preview.as_ref().map(ManagedPreviewTarget::generation),
            "managed_preview_network_policy": page.preview.as_ref().map(|_| managed_preview::POLICY_DESCRIPTION),
            "snapshot": snapshot,
        })))
    }

    pub(super) async fn set_keep_alive(
        &self,
        context: &ToolInvokeContext<'_>,
        input: &BrowserKeepAliveInput,
    ) -> SdkResult<ToolInvokeOutput> {
        let owner = browser_owner(context)?;
        match (input.session_id.as_deref(), input.context_id.as_deref()) {
            (Some(page_id), None) => {
                let visible = self.visible_contexts(&owner, None).await?;
                let page = self
                    .browser_state
                    .pages
                    .lock()
                    .await
                    .get(page_id)
                    .filter(|page| {
                        !page.driver.is_closed()
                            && visible.iter().any(|ctx| Arc::ptr_eq(ctx, &page.context))
                    })
                    .cloned()
                    .ok_or_else(|| {
                        PluginError::invalid_params(
                            "Browser tab was not found. Use browser.list to inspect active tabs.",
                        )
                    })?;
                let enabled = page.set_keep_alive(input.keep_alive)?;
                let verb = if enabled { "enabled" } else { "disabled" };
                Ok(browser_output(
                    "Browser keep-alive",
                    format!("Keep-alive {verb} for tab {}", page.id),
                    serde_json::json!({
                        "session_id": page.id,
                        "context_id": page.context.id,
                        "keep_alive": enabled,
                    }),
                ))
            }
            (None, Some(context_id)) => {
                let visible = self.visible_contexts(&owner, None).await?;
                let is_live_visible = visible.iter().any(|ctx| ctx.id == context_id);
                let is_persisted_visible =
                    self.browser_state
                        .persisted_records()
                        .into_iter()
                        .any(|record| {
                            record.id == context_id
                                && record.owner.to_context_owner().visible(&owner, None)
                        });
                if !is_live_visible && !is_persisted_visible {
                    return Err(PluginError::invalid_params(
                        "Browser context was not found. Use browser.contexts to inspect available contexts.",
                    ));
                }
                let enabled = self
                    .browser_state
                    .set_context_keep_alive(context_id, input.keep_alive)
                    .await?;
                let verb = if enabled { "enabled" } else { "disabled" };
                Ok(browser_output(
                    "Browser keep-alive",
                    format!("Keep-alive {verb} for context {context_id}"),
                    serde_json::json!({
                        "context_id": context_id,
                        "keep_alive": enabled,
                    }),
                ))
            }
            _ => Err(PluginError::invalid_params(
                "Supply exactly one of session_id or context_id.",
            )),
        }
    }

    pub(super) async fn list_browsers(
        &self,
        context: &ToolInvokeContext<'_>,
        context_id: Option<&str>,
    ) -> SdkResult<ToolInvokeOutput> {
        let control = self.browser_state.control(context.session_id);
        let control = control.read().await;
        if let Some(status) = control.waiting_status() {
            return Ok(browser_output(
                "List browser pages",
                status.into(),
                serde_json::json!({"status": "waiting_for_user", "message": status}),
            ));
        }
        let owner = browser_owner(context)?;
        let previews = agena_web::managed_preview::list_managed_previews(
            &owner.workspace,
            &context.session_id.to_string(),
        )
        .await
        .map_err(managed_preview::denied)?;
        let visible = self.visible_contexts(&owner, context_id).await?;
        let pages: Vec<_> = self
            .browser_state
            .pages
            .lock()
            .await
            .values()
            .filter(|page| {
                visible
                    .iter()
                    .any(|context| Arc::ptr_eq(context, &page.context))
            })
            .cloned()
            .collect();
        let mut sessions = Vec::new();
        for page in pages {
            if page.driver.is_closed() {
                continue;
            }
            let Ok(_context) = page.context.access() else {
                continue;
            };
            let (title, url) = if page.driver.is_private() {
                ("Browser tab".into(), String::new())
            } else if page.shared() {
                let Ok(document) = self.authorized_frame(&page, None).await else {
                    continue;
                };
                ("Browser tab".into(), document.url)
            } else {
                let meta = page.activity.lock().await;
                (meta.title.clone(), meta.url.clone())
            };
            sessions.push(serde_json::json!({
                "session_id": page.id, "opener_session_id": page.opener_id,
                "context_id": page.context.id, "title": title, "url": url, "attached": true,
                "keep_alive": page.is_keep_alive(),
            }));
        }
        let running = self.browser_state.local.running().await?;
        let summary = format!(
            "{} browser pages · {} previews",
            sessions.len(),
            previews.len()
        );
        let mut rows = sessions
            .iter()
            .map(|row| {
                let title = row["title"].as_str().unwrap_or_default();
                let id = row["session_id"].as_str().unwrap_or_default();
                let url = row["url"].as_str().unwrap_or_default();
                format!("- {title} · {id}  {url}").trim_end().to_owned()
            })
            .collect::<Vec<_>>();
        rows.extend(
            previews
                .iter()
                .map(|preview| format!("- Preview · {}", preview.preview_id)),
        );
        let text = if rows.is_empty() {
            "No accessible browser pages or previews.".into()
        } else {
            rows.join("\n")
        };
        let data = serde_json::json!({"browser_running": running, "sessions": sessions, "previews": previews});
        Ok(ToolInvokeOutput::from_parts(
            "List browser pages",
            summary,
            text,
            Some(data),
            Default::default(),
            Vec::new(),
        ))
    }

    pub(super) async fn close_browser(
        &self,
        context: &ToolInvokeContext<'_>,
        id: &str,
    ) -> SdkResult<ToolInvokeOutput> {
        let _control =
            handoff::agent_access(self.browser_state.control(context.session_id)).await?;
        let page = self.visible_page(&browser_owner(context)?, id).await?;
        let _lease = self.browser_state.lease()?;
        let _context = page.context.access()?;
        self.browser_state
            .close(
                &page,
                BackgroundActivityStatus::Stopped,
                "Browser tab closed.",
                self.state()?.host.as_ref(),
            )
            .await?;
        Ok(browser_output(
            "Close browser page",
            "Browser page closed".into(),
            serde_json::json!({"session_id": id, "closed": true}),
        ))
    }

    async fn owned_browsers(&self, owner: &BrowserOwner) -> Vec<Arc<BrowserPage>> {
        self.browser_state
            .pages
            .lock()
            .await
            .values()
            .filter(|page| &page.owner == owner)
            .cloned()
            .collect()
    }

    pub(super) async fn close_owned_browsers(
        &self,
        context: &ToolInvokeContext<'_>,
    ) -> SdkResult<ToolInvokeOutput> {
        let _control =
            handoff::agent_access(self.browser_state.control(context.session_id)).await?;
        let owner = browser_owner(context)?;
        let _lease = self.browser_state.lease()?;
        let host = self.browser_state.activity_host(&self.state()?.host);
        let mut closed = Vec::new();
        let mut failures = Vec::new();
        for context in self.browser_state.private_contexts(&owner).await {
            match self
                .browser_state
                .close_context(context, host.clone(), "Closed by owning session.")
                .await
            {
                Ok(tabs) => closed.extend(tabs),
                Err(error) => failures.push(error.failure.user.fallback.clone()),
            }
        }
        for page in self
            .owned_browsers(&owner)
            .await
            .into_iter()
            .filter(|page| !matches!(&page.context.owner, ContextOwner::Session(_)))
        {
            let _context = match page.context.access() {
                Ok(guard) => guard,
                Err(error) => {
                    failures.push(format!("{}: {}", page.id, error.failure.user.fallback));
                    continue;
                }
            };
            match self
                .browser_state
                .close(
                    &page,
                    BackgroundActivityStatus::Stopped,
                    "Closed by owning session.",
                    host.as_ref(),
                )
                .await
            {
                Ok(()) => closed.push(page.id.clone()),
                Err(error) => {
                    failures.push(format!("{}: {}", page.id, error.failure.user.fallback))
                }
            }
        }
        Ok(browser_output(
            "Close owned browser pages",
            format!("{} closed · {} failures", closed.len(), failures.len()),
            serde_json::json!({"closed_sessions": closed, "failures": failures}),
        ))
    }

    pub(super) async fn inspect_browser(
        &self,
        context: &ToolInvokeContext<'_>,
        input: &BrowserSnapshotInput,
    ) -> SdkResult<ToolInvokeOutput> {
        let access = self.browser_access(context, &input.session_id).await?;
        let options = input.options();
        let document = self
            .authorized_frame(&access.page, options.frame_id.as_deref())
            .await?;
        let snapshot = access.page.snapshot(&options).await?;
        if access
            .page
            .driver
            .document(options.frame_id.as_deref())
            .await?
            != document
        {
            return Err(document_changed());
        }
        access.page.verify_preview_lease().await?;
        Ok(snapshot.output(
            "Browser snapshot",
            serde_json::json!({"session_id": input.session_id, "snapshot": snapshot}),
        ))
    }

    pub(super) async fn run_browser_command(
        &self,
        access: &BrowserAccess,
        action: &str,
        command: serde_json::Value,
        deadline: &Deadline,
        snapshot: bool,
    ) -> SdkResult<ToolInvokeOutput> {
        let page = &access.page;
        let frame_id = command["frameId"].as_str().map(str::to_owned);
        let action_frame = deadline
            .run(async {
                if let Some(frame) = frame_id.as_deref() {
                    self.authorized_frame(page, Some(frame)).await?;
                }
                Ok::<_, PluginError>(())
            })
            .await
            .map_err(|_| action_timeout())?;
        action_frame?;
        let action_result = deadline
            .run(page.driver.action_and_settle(command, deadline.remaining()))
            .await
            .unwrap_or_else(|_| Err(action_timeout()));
        let result = match action_result {
            Ok(result) => result,
            Err(error)
                if action != "wait"
                    && matches!(
                        error.kind,
                        PluginErrorKind::Timeout | PluginErrorKind::Disconnected
                    ) =>
            {
                let next_step = if page.driver.is_closed() {
                    "Check browser.list before opening another page."
                } else {
                    "Take a browser.snapshot and check whether the action took effect."
                };
                return Ok(browser_output(
                    "Browser action",
                    format!("Browser {action} outcome is unknown. {next_step}"),
                    serde_json::json!({"session_id": page.id, "action": {"kind": action, "status": "outcome_unknown"}, "next_step": next_step}),
                ));
            }
            Err(error) => return Err(error),
        };
        let mut payload = serde_json::json!({"session_id": page.id, "action": {"kind": action, "status": "completed", "result": result}});
        let observation = deadline
            .run(async {
                let opened = page.driver.settle_popups().await;
                if !opened.is_empty() {
                    payload["opened_sessions"] = serde_json::json!(opened);
                }
                page.verify_preview_lease().await?;
                if result["dialogOpened"] == true {
                    return Ok(None);
                }
                if snapshot {
                    let before = self.authorized_frame(page, frame_id.as_deref()).await?;
                    let snapshot = page
                        .snapshot(&SnapshotOptions {
                            frame_id: frame_id.clone(),
                            interactive: true,
                            ..SnapshotOptions::default()
                        })
                        .await?;
                    if page.driver.document(frame_id.as_deref()).await? != before {
                        return Err(document_changed());
                    }
                    page.verify_preview_lease().await?;
                    Ok(Some(snapshot))
                } else {
                    page.verify_committed_url().await.map(|()| None)
                }
            })
            .await
            .unwrap_or_else(|_| Err(action_timeout()));
        if result["dialogOpened"] == true && observation.is_ok() {
            return Ok(browser_output(
                "Browser action",
                "A JavaScript dialog is open. Resolve it with browser.action using kind dialog."
                    .into(),
                payload,
            ));
        }
        match observation {
            Ok(Some(snapshot)) => {
                let _ = deadline
                    .run(page.publish_snapshot(&snapshot, self.state()?.host.as_ref()))
                    .await;
                payload["snapshot"] = serde_json::json!(snapshot);
                return Ok(snapshot.output("Browser action", payload));
            }
            Ok(None) => {}
            Err(error) => {
                let message = error.failure.user.fallback;
                let summary = format!("Browser {action} completed. {message}");
                payload["observation"] = serde_json::json!({
                    "status": "failed", "kind": error.kind, "message": message,
                });
                return Ok(browser_output("Browser action", summary, payload));
            }
        }
        Ok(browser_output(
            "Browser action",
            format!("Completed browser {action}"),
            payload,
        ))
    }
}

impl BrowserSessions {
    fn observe(
        self: &Arc<Self>,
        page: &Arc<BrowserPage>,
        mut events: mpsc::Receiver<CdpEvent>,
        host: Arc<dyn HostClient>,
    ) {
        let state = Arc::downgrade(self);
        let page = Arc::downgrade(page);
        tokio::spawn(async move {
            while let Some(event) = events.recv().await {
                let Some(page) = page.upgrade() else { return };
                page.record_navigation(event, host.as_ref()).await;
            }
            if let (Some(page), Some(state)) = (page.upgrade(), state.upgrade())
                && let Ok(_gate) = state.lock_page(&page).await
            {
                state
                    .finish_closed_page(
                        &page,
                        BackgroundActivityStatus::Failed,
                        "The browser page disconnected.",
                        host.as_ref(),
                    )
                    .await;
            }
        });
    }
}

pub(super) fn navigation_command(url: &url::Url, timeout: u64) -> serde_json::Value {
    serde_json::json!({"action": "navigate", "url": url.as_str(), "waitUntil": "domcontentloaded", "timeout": timeout})
}
