//! Agena's request authorization and event consumers for the native CDP engine.

mod diagnostics;
mod evaluation;
mod events;
mod frames;
mod navigation;

use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::{
    Arc, Mutex as SyncMutex, Weak,
    atomic::{AtomicU64, Ordering},
};
use std::time::Duration;

pub use agena_agent_browser::agena::CdpEvent;
use agena_agent_browser::agena::{CdpClient, PageEngine, connect_cdp, is_session_detached_error};
use agena_plugin_host::sdk::{Result as SdkResult, host_api, permission_wait};
use agena_plugin_host::{PluginError, sdk::PluginErrorKind};
use serde_json::{Value, json};
use tokio::sync::{Mutex, Notify, OwnedMutexGuard, RwLock, broadcast, mpsc};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

pub(crate) use capture::{CAPTURE_SLOTS, capture_dimensions, valid_pixels};
use diagnostics::Diagnostics;
use events::{enable_page_domains, install_page_policy, prepare_page, run_page_events};
pub(crate) use frames::Document;
mod capture;
pub use diagnostics::{MAX_BODY_BYTES, ResponseBody};

pub enum DomFormat {
    Text,
    Html,
}

const COMMAND_TIMEOUT: Duration = Duration::from_secs(30);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
pub const CHROME_ERROR_DOCUMENT: &str = "chrome-error://chromewebdata/";

pub type BrowserRequestPolicy =
    Arc<dyn Fn(String, bool) -> Pin<Box<dyn Future<Output = SdkResult<()>> + Send>> + Send + Sync>;
pub struct PageContextFailure {
    pub(crate) revoke: CancellationToken,
    pub(crate) on_disposed: Box<dyn FnOnce() + Send + Sync>,
}

pub enum PageEvents {
    Activity {
        sender: mpsc::Sender<CdpEvent>,
        capture_console: bool,
        allow_popups: bool,
        context_failure: PageContextFailure,
    },
    Network(mpsc::Sender<CdpEvent>),
}

impl PageEvents {
    fn retains_diagnostics(&self) -> bool {
        matches!(self, Self::Activity { .. })
    }

    fn forward(&self, event: CdpEvent, main: bool, private: bool) -> Result<(), String> {
        let network_event = event.method.starts_with("Network.");
        match self {
            Self::Activity { sender, .. }
                if main
                    && !private
                    && event.method == "Page.frameNavigated"
                    && event.params.pointer("/frame/parentId").is_none() =>
            {
                let _ = sender.try_send(event);
            }
            Self::Network(sender) if network_event => {
                if let Err(mpsc::error::TrySendError::Full(_)) = sender.try_send(event) {
                    return Err("Browser network event buffer overflow".into());
                }
            }
            _ => {}
        }
        Ok(())
    }
}

#[derive(Clone)]
#[allow(clippy::large_enum_variant)]
enum RequestAuthority {
    Agent {
        context: host_api::HostCallbackContext,
        policy: BrowserRequestPolicy,
    },
    Human(BrowserRequestPolicy),
}

struct RequestScope {
    authority: RequestAuthority,
    denied_document: SyncMutex<Option<PluginError>>,
    finished: CancellationToken,
    expires: Option<Instant>,
    popups: SyncMutex<Popups>,
    popup_changed: Notify,
}

#[derive(Default)]
struct Popups {
    announced: usize,
    started: usize,
    pending: usize,
    opened: Vec<String>,
}

impl RequestScope {
    fn is_active(&self) -> bool {
        !self.finished.is_cancelled() && self.expires.is_none_or(|expires| Instant::now() < expires)
    }

    async fn expired(&self) {
        if let Some(expires) = self.expires {
            tokio::select! {
                _ = self.finished.cancelled() => {}
                _ = tokio::time::sleep_until(expires) => {}
            }
        } else {
            self.finished.cancelled().await;
        }
    }

    fn popups(&self) -> std::sync::MutexGuard<'_, Popups> {
        self.popups
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }
}

pub struct PopupScope(Arc<RequestScope>);

impl PopupScope {
    pub fn is_active(&self) -> bool {
        self.0.is_active()
    }

    pub fn is_human(&self) -> bool {
        matches!(self.0.authority, RequestAuthority::Human(_))
    }

    pub fn opened(&self, id: String) {
        self.0.popups().opened.push(id);
    }

    pub fn callback_context(&self) -> host_api::HostCallbackContext {
        match &self.0.authority {
            RequestAuthority::Agent { context, .. } => context.clone(),
            RequestAuthority::Human(_) => host_api::HostCallbackContext::default(),
        }
    }
}

impl Drop for PopupScope {
    fn drop(&mut self) {
        self.0.popups().pending -= 1;
        self.0.popup_changed.notify_one();
    }
}

struct PageEventsState {
    main_frame: String,
    frame_sessions: RwLock<HashMap<String, String>>,
    frame_contexts: RwLock<HashMap<String, FrameContext>>,
    document_revision: AtomicU64,
    authority: SyncMutex<Option<Arc<RequestScope>>>,
    inherited_authority: Option<Arc<RequestScope>>,
    diagnostics: SyncMutex<Diagnostics>,
    private: std::sync::atomic::AtomicBool,
    retain_diagnostics: std::sync::atomic::AtomicBool,
    popup_announcements: SyncMutex<VecDeque<Arc<RequestScope>>>,
    saw_document: std::sync::atomic::AtomicBool,
    dialog: SyncMutex<Option<agena_plugin_sdk::browser::BrowserDialog>>,
}

#[derive(Clone)]
struct FrameContext {
    session: String,
    unique_id: String,
    id: i64,
}

impl PageEventsState {
    fn new(target: &str, popup: Option<&PopupScope>) -> Self {
        Self {
            main_frame: target.to_owned(),
            frame_sessions: RwLock::default(),
            frame_contexts: RwLock::default(),
            document_revision: AtomicU64::new(0),
            authority: SyncMutex::new(None),
            inherited_authority: popup.map(|popup| {
                Arc::new(RequestScope {
                    authority: popup.0.authority.clone(),
                    denied_document: SyncMutex::new(None),
                    finished: popup.0.finished.child_token(),
                    expires: popup.0.expires,
                    popups: SyncMutex::default(),
                    popup_changed: Notify::new(),
                })
            }),
            diagnostics: SyncMutex::new(Diagnostics::new(target)),
            private: std::sync::atomic::AtomicBool::new(
                popup.is_some_and(|popup| matches!(popup.0.authority, RequestAuthority::Human(_))),
            ),
            retain_diagnostics: true.into(),
            popup_announcements: SyncMutex::default(),
            saw_document: std::sync::atomic::AtomicBool::new(false),
            dialog: SyncMutex::default(),
        }
    }

    fn diagnostics(&self) -> std::sync::MutexGuard<'_, Diagnostics> {
        self.diagnostics
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    fn active_scope(&self) -> Option<Arc<RequestScope>> {
        self.authority
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
            .or_else(|| self.inherited_authority.clone())
            .filter(|scope| scope.is_active())
    }
}

/// A page transaction (e.g. navigate and take the resulting snapshot) shares
/// one callback identity. Requests arriving between tool invocations have no
/// authority, and queued requests keep the identity that first observed them.
pub struct BrowserAuthorization {
    events: Arc<PageEventsState>,
    scope: Arc<RequestScope>,
}

impl Drop for BrowserAuthorization {
    fn drop(&mut self) {
        self.cancel_requests();
        self.events
            .authority
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take();
    }
}

impl BrowserAuthorization {
    pub fn cancel_requests(&self) {
        self.scope.finished.cancel();
    }
}

struct Page {
    target: String,
    session: String,
    engine: Mutex<PageEngine>,
    events: Arc<PageEventsState>,
    capture: Arc<Mutex<()>>,
}

struct Connection {
    client: Arc<CdpClient>,
    closed: CancellationToken,
    page: Option<Page>,
    explicit_targets: SyncMutex<HashSet<String>>,
    target_created: Notify,
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.closed.cancel();
        if self.page.is_some() {
            // The event task owns the page socket until the root closes its target.
            return;
        }
        let client = self.client.clone();
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move { client.close().await });
        }
    }
}

#[derive(Clone)]
pub struct BrowserDriver(Arc<Connection>);

pub struct BrowserTargetWatcher {
    root: Weak<Connection>,
    closed: CancellationToken,
    events: mpsc::UnboundedReceiver<CdpEvent>,
}

impl BrowserTargetWatcher {
    pub async fn next(&mut self) -> Option<(BrowserDriver, CdpEvent)> {
        loop {
            let event = tokio::select! {
                _ = self.closed.cancelled() => return None,
                event = self.events.recv() => event,
            };
            match event {
                Some(event) if event.method == "Target.attachedToTarget" => {
                    return Some((BrowserDriver(self.root.upgrade()?), event));
                }
                Some(_) => {}
                None => {
                    self.closed.cancel();
                    if let Some(root) = self.root.upgrade() {
                        root.client.close().await;
                    }
                    return None;
                }
            }
        }
    }
}

impl BrowserDriver {
    pub async fn create_context(&self) -> SdkResult<String> {
        let context = self
            .command(
                "Target.createBrowserContext",
                json!({
                    "disposeOnDetach": true,
                }),
            )
            .await?;
        let id = context["browserContextId"]
            .as_str()
            .ok_or_else(|| PluginError::internal("Chrome returned no browser context ID"))?;
        if let Err(error) = self
            .command(
                "Browser.setDownloadBehavior",
                json!({
                    "behavior": "deny", "browserContextId": id,
                }),
            )
            .await
        {
            if self
                .command_with_timeout(
                    "Target.disposeBrowserContext",
                    json!({"browserContextId":id}),
                    Duration::from_secs(2),
                )
                .await
                .is_err()
            {
                self.disconnect();
            }
            return Err(error);
        }
        Ok(id.to_owned())
    }

    pub(crate) async fn close_target(&self, id: &str) -> SdkResult<()> {
        let missing = |error: &PluginError| {
            error
                .diagnostic_message()
                .contains("No target with given id")
        };
        let mut failure = None;
        for _ in 0..2 {
            if self.is_closed() {
                self.0.client.close().await;
                return Ok(());
            }
            let result = self
                .command_with_timeout(
                    "Target.closeTarget",
                    serde_json::json!({"targetId":id}),
                    Duration::from_secs(2),
                )
                .await;
            match result {
                Ok(value) if value["success"] == true => return Ok(()),
                Err(error) if missing(&error) => return Ok(()),
                Err(error) => failure = Some(error),
                Ok(_) => {}
            }
            if self
                .command_with_timeout(
                    "Target.getTargetInfo",
                    serde_json::json!({"targetId":id}),
                    Duration::from_secs(1),
                )
                .await
                .is_err_and(|error| missing(&error))
            {
                return Ok(());
            }
        }
        if self.is_closed() {
            self.0.client.close().await;
            return Ok(());
        }
        Err(failure.unwrap_or_else(|| {
            PluginError::internal("Chrome did not acknowledge closing the page")
        }))
    }

    pub async fn dispose_context(&self, id: &str) -> SdkResult<()> {
        for attempt in 0..3 {
            if self.is_closed() {
                self.0.client.close().await;
                return Ok(());
            }
            match self
                .command_with_timeout(
                    "Target.disposeBrowserContext",
                    json!({"browserContextId": id}),
                    Duration::from_secs(2),
                )
                .await
            {
                Ok(_) => return Ok(()),
                Err(error)
                    if error
                        .diagnostic_message()
                        .contains("Failed to find context") =>
                {
                    return Ok(());
                }
                Err(error) if attempt == 2 => {
                    // This root owns disposeOnDetach contexts.
                    self.0.closed.cancel();
                    self.0.client.close().await;
                    return Err(error);
                }
                Err(_) => tokio::time::sleep(Duration::from_millis(100 << attempt)).await,
            }
        }
        unreachable!()
    }

    pub async fn deny_default_downloads(&self) -> SdkResult<()> {
        self.command(
            "Browser.setDownloadBehavior",
            json!({
                "behavior": "deny",
            }),
        )
        .await
        .map(|_| ())
    }

    pub async fn close_browser(&self) {
        let _ = self
            .command_with_timeout("Browser.close", json!({}), Duration::from_secs(2))
            .await;
    }

    pub async fn create_blank_target(&self, context: Option<&str>) -> SdkResult<String> {
        let mut params = json!({ "url": "about:blank" });
        if let Some(context) = context {
            params["browserContextId"] = json!(context);
        }
        let target = self.command("Target.createTarget", params).await?;
        let id = target["targetId"]
            .as_str()
            .ok_or_else(|| PluginError::internal("Chrome returned no page ID"))?;
        self.0
            .explicit_targets
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(id.to_owned());
        self.0.target_created.notify_waiters();
        Ok(id.to_owned())
    }

    pub async fn connect_root(
        endpoint: &str,
        download_events: Option<mpsc::Sender<CdpEvent>>,
    ) -> SdkResult<Self> {
        let client = connect(endpoint).await?;
        let closed = CancellationToken::new();
        if let Some(sender) = download_events {
            let mut events = client.subscribe_methods(&[
                "Browser.downloadWillBegin",
                "Browser.downloadProgress",
            ]);
            let client = client.clone();
            let stop = closed.clone();
            tokio::spawn(async move {
                let mut heartbeat = tokio::time::interval(Duration::from_secs(1));
                loop {
                    tokio::select! {
                        _ = stop.cancelled() => break,
                        _ = heartbeat.tick() => {
                            if !client.is_connected() { break; }
                        }
                        event = events.recv() => {
                            let Some(event) = event else { break };
                            if sender.try_send(event).is_err() {
                                break;
                            }
                        }
                    }
                }
                stop.cancel();
                client.close().await;
            });
        }
        Ok(Self(Arc::new(Connection {
            client,
            closed,
            page: None,
            explicit_targets: SyncMutex::default(),
            target_created: Notify::new(),
        })))
    }

    pub async fn connect_page(
        &self,
        endpoint: &str,
        target: &str,
        context: Option<&str>,
        observer: PageEvents,
    ) -> SdkResult<Self> {
        self.connect_page_with_popup(endpoint, target, context, observer, None)
            .await
    }

    pub(crate) async fn connect_page_with_popup(
        &self,
        endpoint: &str,
        target: &str,
        context: Option<&str>,
        observer: PageEvents,
        popup: Option<&PopupScope>,
    ) -> SdkResult<Self> {
        let client = connect(endpoint).await?;
        let control_events = client.subscribe_methods(events::CRITICAL_PAGE_EVENTS);
        let diag_events = client.subscribe();
        let mut connection = Connection {
            client: client.clone(),
            closed: CancellationToken::new(),
            page: None,
            explicit_targets: SyncMutex::default(),
            target_created: Notify::new(),
        };
        let attached = async {
            let attached = client
                .send_command(
                    "Target.attachToTarget",
                    Some(json!({"targetId": target, "flatten": true})),
                    None,
                )
                .await?;
            let session = attached["sessionId"]
                .as_str()
                .ok_or("Chrome returned no page session")?;
            if popup.is_some() {
                // A new noopener tab has no initialized renderer while Chrome
                // holds it at the debugger barrier. Fetch and Target run in
                // the browser process and can protect its initial navigation.
                install_page_policy(&client, session, false).await?;
            } else {
                prepare_page(
                    &client,
                    session,
                    observer.retains_diagnostics(),
                    matches!(observer, PageEvents::Network(_)),
                )
                .await?;
            }
            Ok::<_, String>(session.to_owned())
        };
        let session = command_result(permission_wait::timeout(CONNECT_TIMEOUT, attached).await)?;
        let engine = PageEngine::new(
            client.clone(),
            endpoint.to_owned(),
            target.to_owned(),
            session.clone(),
        );
        let state = Arc::new(PageEventsState::new(target, popup));
        let event_state = state.clone();
        let event_session = session.clone();
        let closed = connection.closed.clone();
        let root = self.clone();
        let event_target = target.to_owned();
        let context = context.map(str::to_owned);
        tokio::spawn(async move {
            if let Err(error) = run_page_events(
                &client,
                control_events,
                diag_events,
                &event_session,
                &observer,
                event_state,
                &closed,
            )
            .await
            {
                tracing::warn!(target = %event_target, %error, "browser page CDP event handler stopped; closing target");
            }
            closed.cancel();
            // Losing the event consumer means interception can no longer be
            // serviced. Keep the page session attached until its target is gone.
            if let Err(error) = root.close_target(&event_target).await {
                tracing::warn!(diagnostic = %error.diagnostic_message(), "failed to close unintercepted browser target");
                if let PageEvents::Activity {
                    context_failure, ..
                } = &observer
                {
                    context_failure.revoke.cancel();
                }
                if let Some(context) = context.as_deref() {
                    if let Err(error) = root.dispose_context(context).await {
                        tracing::warn!(diagnostic = %error.diagnostic_message(), "failed to dispose unintercepted browser context");
                    }
                } else {
                    root.disconnect();
                }
                if let PageEvents::Activity {
                    context_failure, ..
                } = observer
                {
                    (context_failure.on_disposed)();
                }
            }
            client.close().await;
        });
        connection.page = Some(Page {
            target: target.to_owned(),
            session,
            engine: Mutex::new(engine),
            events: state,
            capture: Arc::default(),
        });
        Ok(Self(Arc::new(connection)))
    }

    pub async fn watch_new_pages(&self) -> SdkResult<BrowserTargetWatcher> {
        let events = self.0.client.subscribe_methods(&["Target.attachedToTarget"]);
        self.command(
            "Target.setAutoAttach",
            json!({
                "autoAttach": true, "waitForDebuggerOnStart": true, "flatten": true,
                "filter": [{"type": "page"}, {"exclude": true}],
            }),
        )
        .await?;
        Ok(BrowserTargetWatcher {
            root: Arc::downgrade(&self.0),
            closed: self.0.closed.clone(),
            events,
        })
    }

    pub(crate) fn try_claim_blank_target(&self, id: &str) -> bool {
        self.0
            .explicit_targets
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(id)
    }

    pub(crate) async fn claim_blank_target(&self, id: &str) -> bool {
        tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                let created = self.0.target_created.notified();
                tokio::pin!(created);
                created.as_mut().enable();
                if self
                    .0
                    .explicit_targets
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .remove(id)
                {
                    break;
                }
                created.await;
            }
        })
        .await
        .is_ok()
    }

    pub async fn resume_new_page(&self, session: &str) -> SdkResult<()> {
        self.command_in_session(
            Some(session),
            "Runtime.runIfWaitingForDebugger",
            json!({}),
            Duration::from_secs(5),
        )
        .await
        .map(|_| ())
    }

    pub async fn enable_popup_page(&self) -> SdkResult<()> {
        let page = self.page()?;
        command_result(
            permission_wait::timeout(
                CONNECT_TIMEOUT,
                enable_page_domains(&self.0.client, &page.session, true, false),
            )
            .await,
        )
    }

    pub fn popup_scope(&self) -> Option<PopupScope> {
        let state = &self.0.page.as_ref()?.events;
        // A target can be reported on a different CDP socket before windowOpen.
        // Wait for that announcement and use its captured scope, never a later call.
        let scope = state
            .popup_announcements
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .pop_front()?;
        {
            let mut popups = scope.popups();
            if popups.started >= 8 || !scope.is_active() {
                return None;
            }
            popups.started += 1;
            popups.pending += 1;
        }
        scope.popup_changed.notify_one();
        Some(PopupScope(scope))
    }

    pub(crate) fn has_popup_announcement(&self) -> bool {
        self.0.page.as_ref().is_some_and(|page| {
            !page
                .events
                .popup_announcements
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .is_empty()
        })
    }

    pub async fn settle_popups(&self) -> Vec<String> {
        let Some(scope) = self
            .0
            .page
            .as_ref()
            .and_then(|page| page.events.active_scope())
        else {
            return Vec::new();
        };
        let _ = permission_wait::timeout(Duration::from_secs(6), async {
            loop {
                let changed = scope.popup_changed.notified();
                let pending = {
                    let popups = scope.popups();
                    if popups.pending == 0 && popups.started >= popups.announced.min(8) {
                        break;
                    }
                    popups.pending > 0
                };
                if pending {
                    changed.await;
                } else if tokio::time::timeout(Duration::from_millis(350), changed)
                    .await
                    .is_err()
                {
                    break;
                }
            }
        })
        .await;
        scope.popups().opened.clone()
    }

    pub(crate) fn is_private(&self) -> bool {
        self.0
            .page
            .as_ref()
            .is_some_and(|page| page.events.private.load(Ordering::Acquire))
    }

    pub(crate) fn invalidate_refs(&self) -> SdkResult<()> {
        self.page()?
            .events
            .document_revision
            .fetch_add(1, Ordering::Release);
        Ok(())
    }

    pub(crate) fn stop_retaining_diagnostics(&self) -> SdkResult<()> {
        let page = self.page()?;
        let mut diagnostics = page.events.diagnostics();
        page.events
            .retain_diagnostics
            .store(false, Ordering::Release);
        *diagnostics = Diagnostics::new(&page.target);
        Ok(())
    }

    pub fn saw_document_request(&self) -> SdkResult<bool> {
        Ok(self.page()?.events.saw_document.load(Ordering::Acquire))
    }

    /// Keep observation of a page that has accepted human input out of the
    /// activity and diagnostic history, including events delivered late by CDP.
    pub fn make_private(&self) -> SdkResult<()> {
        let page = self.page()?;
        let mut diagnostics = page.events.diagnostics();
        page.events.private.store(true, Ordering::Release);
        *diagnostics = Diagnostics::new(&page.target);
        page.events
            .document_revision
            .fetch_add(1, Ordering::Release);
        Ok(())
    }

    pub fn dialog(&self) -> SdkResult<Option<agena_plugin_sdk::browser::BrowserDialog>> {
        Ok(self
            .page()?
            .events
            .dialog
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone())
    }

    pub async fn lock_capture(&self) -> SdkResult<OwnedMutexGuard<()>> {
        self.ensure_connected()?;
        // Chrome temporarily resizes the surface for full-page screenshots.
        // Capture preview pixels and measure the viewport after it is restored.
        tokio::time::timeout(
            Duration::from_secs(3),
            self.page()?.capture.clone().lock_owned(),
        )
        .await
        .map_err(|_| {
            PluginError::from_kind(
                PluginErrorKind::HostUnavailable,
                "The browser is capturing another screenshot",
            )
        })
    }

    /// An operator observation must not consume a document rejection recorded
    /// for an in-flight agent call.
    pub async fn viewport_command(&self, method: &str, params: Value) -> SdkResult<Value> {
        self.ensure_connected()?;
        let page = self.page()?;
        command_result(
            tokio::time::timeout(
                Duration::from_secs(3),
                self.0
                    .client
                    .send_command(method, Some(params), Some(&page.session)),
            )
            .await,
        )
    }

    pub fn is_closed(&self) -> bool {
        self.0.closed.is_cancelled() || !self.0.client.is_connected()
    }

    pub fn subscribe_cdp(&self) -> broadcast::Receiver<CdpEvent> {
        self.0.client.subscribe()
    }

    pub fn cdp_session_id(&self) -> Option<String> {
        self.0.page.as_ref().map(|page| page.session.clone())
    }

    pub fn disconnect(&self) {
        if !self.0.closed.is_cancelled() {
            self.0.closed.cancel();
            if self.0.page.is_none() {
                let client = self.0.client.clone();
                tokio::spawn(async move { client.close().await });
            }
        }
    }

    pub fn authorize(&self, policy: BrowserRequestPolicy) -> SdkResult<BrowserAuthorization> {
        let context = host_api::current_host_callback_context().ok_or_else(|| {
            PluginError::from_kind(
                PluginErrorKind::PolicyDenied,
                "Browser action needs an active tool call",
            )
        })?;
        self.authorize_requests(
            RequestAuthority::Agent { context, policy },
            None,
            CancellationToken::new(),
        )
    }

    pub fn authorize_human(&self, policy: BrowserRequestPolicy) -> SdkResult<BrowserAuthorization> {
        self.authorize_requests(
            RequestAuthority::Human(policy),
            None,
            CancellationToken::new(),
        )
    }

    pub(crate) fn authorize_operator(
        &self,
        policy: BrowserRequestPolicy,
        expires: Instant,
        revoked: &CancellationToken,
    ) -> SdkResult<BrowserAuthorization> {
        self.authorize_requests(
            RequestAuthority::Human(policy),
            Some(expires),
            revoked.child_token(),
        )
    }

    fn authorize_requests(
        &self,
        request_authority: RequestAuthority,
        expires: Option<Instant>,
        finished: CancellationToken,
    ) -> SdkResult<BrowserAuthorization> {
        let page = self.page()?;
        self.ensure_connected()?;
        let mut authority = page
            .events
            .authority
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if authority.is_some() {
            return Err(PluginError::internal(
                "The browser page already has an active tool call",
            ));
        }
        let scope = Arc::new(RequestScope {
            authority: request_authority,
            denied_document: SyncMutex::new(None),
            finished,
            expires,
            popups: SyncMutex::default(),
            popup_changed: Notify::new(),
        });
        *authority = Some(scope.clone());
        Ok(BrowserAuthorization {
            events: page.events.clone(),
            scope,
        })
    }

    pub async fn command(&self, method: &str, params: Value) -> SdkResult<Value> {
        self.command_with_timeout(method, params, COMMAND_TIMEOUT)
            .await
    }

    pub async fn command_with_timeout(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> SdkResult<Value> {
        self.command_in_session(
            self.0.page.as_ref().map(|page| page.session.as_str()),
            method,
            params,
            timeout,
        )
        .await
    }

    async fn command_in_session(
        &self,
        session: Option<&str>,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> SdkResult<Value> {
        self.call(
            timeout,
            self.0.client.send_command(method, Some(params), session),
        )
        .await
    }

    pub async fn evaluate(&self, expression: &str) -> SdkResult<Value> {
        let value = self
            .command(
                "Runtime.evaluate",
                json!({
                    "expression": expression, "returnByValue": true, "awaitPromise": true,
                }),
            )
            .await?;
        if let Some(exception) = value.get("exceptionDetails") {
            return Err(PluginError::internal(format!(
                "Browser evaluation failed: {exception}"
            )));
        }
        Ok(value
            .pointer("/result/value")
            .cloned()
            .unwrap_or(Value::Null))
    }

    pub fn document_revision(&self) -> SdkResult<u64> {
        Ok(self
            .page()?
            .events
            .document_revision
            .load(Ordering::Acquire))
    }

    pub async fn context_id(&self, frame: Option<&str>) -> SdkResult<Option<String>> {
        let page = self.page()?;
        let contexts = page.events.frame_contexts.read().await;
        Ok(contexts
            .get(frame.unwrap_or(&page.target))
            .map(|context| context.unique_id.clone()))
    }

    pub async fn child_frame_ids(&self) -> SdkResult<Vec<String>> {
        let page = self.page()?;
        Ok(page
            .events
            .frame_contexts
            .read()
            .await
            .keys()
            .filter(|frame| *frame != &page.target)
            .cloned()
            .collect())
    }

    async fn frame_context(&self, frame_id: Option<&str>) -> SdkResult<Option<FrameContext>> {
        let Some(frame_id) = frame_id else {
            return Ok(None);
        };
        let page = self.page()?;
        let contexts = page.events.frame_contexts.read().await;
        contexts.get(frame_id).cloned().map(Some).ok_or_else(|| {
            PluginError::invalid_params(
                "Frame is unavailable in this browser page. Refresh the list with browser.frames.",
            )
        })
    }

    pub async fn document_response(
        &self,
    ) -> SdkResult<Result<(String, ResponseBody), &'static str>> {
        Ok(self
            .document_response_shared()
            .await?
            .map(|(url, body)| (url, Arc::unwrap_or_clone(body))))
    }

    pub(crate) async fn document_response_shared(
        &self,
    ) -> SdkResult<Result<(String, Arc<ResponseBody>), &'static str>> {
        let page = self.page()?;
        let frame = self.main_frame().await?;
        let loader = frame["loaderId"].as_str().unwrap_or_default();
        let Some(source) = page.events.diagnostics().document(loader) else {
            return Ok(Err("not_captured"));
        };
        if !source.is_html() && source.entry_state() == "finished" {
            return Ok(Err("non_html"));
        }
        let result = source.read(&self.0.client).await;
        let mut diagnostics = page.events.diagnostics();
        if !page.events.private.load(Ordering::Acquire)
            && page.events.retain_diagnostics.load(Ordering::Acquire)
        {
            diagnostics.save_body(&source.key, result.clone());
        }
        Ok(result.map(|body| (source.url().to_owned(), body)))
    }

    pub async fn main_frame(&self) -> SdkResult<Value> {
        let mut tree = self.command("Page.getFrameTree", json!({})).await?;
        let frame = tree["frameTree"]["frame"].take();
        if frame["url"].is_string() {
            Ok(frame)
        } else {
            Err(PluginError::internal(
                "Chrome did not report the main document",
            ))
        }
    }

    pub fn navigation_error(&self, frame: &Value) -> PluginError {
        let reason = self.0.page.as_ref().and_then(|page| {
            let url = frame["unreachableUrl"].as_str()?;
            page.events
                .diagnostics()
                .document_failure(url)
                .map(str::to_owned)
        });
        let message = match reason {
            Some(reason) => format!("Chrome could not load the page ({reason})."),
            None => "Chrome displayed a page load error.".into(),
        };
        PluginError::internal(format!(
            "{message} Use browser.diagnostics for network details or browser.action to navigate again."
        ))
    }

    pub fn network_requests(
        &self,
        since: u64,
        limit: usize,
        filter: Option<&str>,
    ) -> SdkResult<Value> {
        Ok(self
            .page()?
            .events
            .diagnostics()
            .requests(since, limit, filter))
    }

    pub fn diagnostics_logs(&self, since: u64, limit: usize) -> SdkResult<Value> {
        Ok(self.page()?.events.diagnostics().logs(since, limit))
    }

    pub async fn network_request(
        &self,
        id: u64,
        include_body: bool,
        max_chars: usize,
    ) -> SdkResult<Value> {
        let request = self.page()?.events.diagnostics().request(id);
        let Some(request) = request else {
            return Ok(json!({"request_id": id, "status": "not_retained"}));
        };
        let mut result = json!({"request": request.entry});
        if include_body {
            match request.read(&self.0.client).await {
                Ok(body) => {
                    let prefix = agena_domain::text::truncate_scalars_prefix(&body.text, max_chars);
                    result["body"] = json!({
                        "status": "captured", "truncated": body.truncated || prefix.truncated,
                        "text": prefix.text,
                    });
                }
                Err(status) => result["body"] = json!({"status": status}),
            }
        }
        Ok(result)
    }

    pub async fn capture_dom(
        &self,
        format: DomFormat,
        selector: Option<&str>,
        frame_id: Option<&str>,
        byte_limit: usize,
        timeout: Duration,
    ) -> SdkResult<(String, ResponseBody)> {
        let format = match format {
            DomFormat::Text => "text",
            DomFormat::Html => "dom_html",
        };
        let captured = self
            .action(
                json!({
                    "action": "content", "format": format, "selector": selector,
                    "frameId": frame_id, "limit": byte_limit,
                }),
                timeout,
            )
            .await?;
        let url = captured["url"]
            .as_str()
            .ok_or_else(|| PluginError::internal("Chrome returned no DOM URL"))?;
        let content = captured["content"]
            .as_str()
            .ok_or_else(|| PluginError::internal("Chrome returned no DOM content"))?;
        let text = agena_domain::text::truncate_utf8_prefix(content, byte_limit).text;
        Ok((
            url.to_owned(),
            ResponseBody {
                text: text.to_owned(),
                truncated: text.len() < content.len() || captured["truncated"] == true,
            },
        ))
    }

    pub async fn action(&self, mut command: Value, timeout: Duration) -> SdkResult<Value> {
        let page = self.page()?;
        let frame = command["frameId"].as_str();
        if let Some(context) = self.frame_context(frame).await? {
            if frame == Some(page.target.as_str()) {
                command
                    .as_object_mut()
                    .expect("browser command is an object")
                    .remove("frameId");
            }
            command["uniqueContextId"] = json!(context.unique_id);
            command["executionSession"] = json!(context.session);
        }
        self.call(timeout, async {
            let mut engine = page.engine.lock().await;
            let frames = page.events.frame_sessions.read().await.clone();
            let revision = page.events.document_revision.load(Ordering::Acquire);
            Box::pin(engine.action(&command, frames, revision)).await
        })
        .await
    }

    pub async fn action_and_settle(&self, command: Value, timeout: Duration) -> SdkResult<Value> {
        if !matches!(
            command["action"].as_str(),
            Some(
                "navigate"
                    | "click"
                    | "double_click"
                    | "fill"
                    | "press"
                    | "select"
                    | "check"
                    | "uncheck"
                    | "dialog"
                    | "back"
                    | "forward"
                    | "reload"
            )
        ) {
            return self.action(command, timeout).await;
        }
        let page = self.page()?;
        let events = self.0.client.subscribe();
        let deadline = permission_wait::Deadline::new(timeout);
        let result = self.action(command, deadline.remaining()).await?;
        if result["dialogOpened"] != true && self.dialog()?.is_none() {
            let budget = deadline.remaining().min(navigation::SETTLE_LIMIT);
            let _ = permission_wait::timeout(
                budget,
                navigation::settle_after_action(events, &page.session, &page.target),
            )
            .await;
            self.check_document_failure()?;
            self.ensure_connected()?;
        }
        Ok(result)
    }

    pub async fn command_and_settle(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> SdkResult<Value> {
        let page = self.page()?;
        let events = self.0.client.subscribe();
        let deadline = permission_wait::Deadline::new(timeout);
        let result = self
            .command_with_timeout(method, params, deadline.remaining())
            .await?;
        if self.dialog()?.is_none() {
            let budget = deadline.remaining().min(navigation::SETTLE_LIMIT);
            let _ = permission_wait::timeout(
                budget,
                navigation::settle_after_action(events, &page.session, &page.target),
            )
            .await;
            self.check_document_failure()?;
            self.ensure_connected()?;
        }
        Ok(result)
    }

    fn page(&self) -> SdkResult<&Page> {
        self.0
            .page
            .as_ref()
            .ok_or_else(|| PluginError::internal("Browser action needs an attached page"))
    }

    fn ensure_connected(&self) -> SdkResult<()> {
        if self.is_closed() {
            Err(disconnected())
        } else {
            Ok(())
        }
    }

    async fn call<T>(
        &self,
        timeout: Duration,
        future: impl Future<Output = Result<T, String>>,
    ) -> SdkResult<T> {
        self.check_document_failure()?;
        self.ensure_connected()?;
        let result = tokio::select! {
            _ = self.0.closed.cancelled() => Err(disconnected()),
            result = permission_wait::timeout(timeout, future) => command_result(result),
        };
        self.check_document_failure()?;
        result
    }

    fn check_document_failure(&self) -> SdkResult<()> {
        let scope = self
            .0
            .page
            .as_ref()
            .and_then(|page| page.events.active_scope());
        if let Some(scope) = scope
            && let Some(error) = scope
                .denied_document
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .take()
        {
            return Err(error);
        }
        Ok(())
    }
}

async fn connect(endpoint: &str) -> SdkResult<Arc<CdpClient>> {
    command_result(permission_wait::timeout(CONNECT_TIMEOUT, connect_cdp(endpoint)).await)
        .map(Arc::new)
}

fn disconnected() -> PluginError {
    PluginError::from_kind(
        PluginErrorKind::Disconnected,
        "The browser page is no longer connected. Open a new page with browser.open.",
    )
}

fn command_result<T, E>(result: Result<Result<T, String>, E>) -> SdkResult<T> {
    result
        .map_err(|_| PluginError::from_kind(PluginErrorKind::Timeout, "Browser command timed out"))?
        .map_err(|error| {
            if error.contains("timed out") {
                PluginError::from_kind(PluginErrorKind::Timeout, error)
            } else {
                PluginError::internal(error)
            }
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn operator_request_authority_expires_while_its_scope_is_retained() {
        let scope = RequestScope {
            authority: RequestAuthority::Human(Arc::new(|_, _| Box::pin(async { Ok(()) }))),
            denied_document: SyncMutex::new(None),
            finished: CancellationToken::new(),
            expires: Some(Instant::now()),
            popups: SyncMutex::default(),
            popup_changed: Notify::new(),
        };
        assert!(!scope.finished.is_cancelled());
        assert!(!scope.is_active());
        tokio::time::timeout(Duration::from_millis(100), scope.expired())
            .await
            .unwrap();
    }
}
