use super::*;
use serde_json::{Value, json};
use tokio::sync::{OwnedRwLockReadGuard, OwnedRwLockWriteGuard, RwLock};
use uuid::Uuid;

const MAX_CONTEXTS: usize = 64;
const EMPTY_CONTEXT_IDLE: Duration = Duration::from_secs(120);

pub(super) enum ContextAccess {
    Read {
        _guard: OwnedRwLockReadGuard<()>,
    },
    Download {
        _guard: OwnedRwLockWriteGuard<()>,
        _popups: OwnedRwLockWriteGuard<()>,
    },
}

#[derive(PartialEq, Eq)]
pub(super) enum ContextOwner {
    Session(BrowserOwner),
    Workspace(PathBuf),
    Bot(Uuid),
    Global,
}

impl ContextOwner {
    pub(super) fn scope(&self) -> BrowserContextScope {
        match self {
            Self::Session(_) => BrowserContextScope::Session,
            Self::Workspace(_) => BrowserContextScope::Workspace,
            Self::Bot(_) => BrowserContextScope::Bot,
            Self::Global => BrowserContextScope::Global,
        }
    }

    pub(super) fn scope_str(&self) -> &'static str {
        match self {
            Self::Session(_) => "session",
            Self::Workspace(_) => "workspace",
            Self::Bot(_) => "bot",
            Self::Global => "global",
        }
    }

    pub(super) fn owner_session_id(&self) -> Option<i64> {
        match self {
            Self::Session(owner) => owner.session_id,
            _ => None,
        }
    }

    pub(super) fn visible(&self, caller: &BrowserOwner, bot: Option<Uuid>) -> bool {
        match self {
            Self::Session(owner) => owner == caller,
            Self::Workspace(workspace) => workspace == &caller.workspace,
            Self::Bot(owner) => Some(*owner) == bot,
            Self::Global => true,
        }
    }
}

pub(in crate::plugin) struct BrowserContext {
    pub(crate) id: String,
    cdp_context_id: Option<String>,
    persistent: bool,
    chrome: ChromeRuntime,
    pub(crate) endpoint: String,
    pub(super) root: BrowserDriver,
    pub(super) owner: ContextOwner,
    name: std::sync::Mutex<Option<String>>,
    // A human takeover holds the write guard for its duration. Page calls
    // hold a read guard so retiring a context cannot race an active action.
    gate: Arc<RwLock<()>>,
    pub(super) popup_gate: Arc<RwLock<()>>,
    pub(super) retiring: tokio_util::sync::CancellationToken,
    last_used: std::sync::Mutex<tokio::time::Instant>,
    keep_alive: std::sync::Mutex<Option<ChromeLease>>,
}

impl BrowserContext {
    pub(super) fn active(&self) -> bool {
        !self.is_retiring() && !self.root.is_closed()
    }

    pub(in crate::plugin) fn quarantine(&self) {
        self.retiring.cancel();
    }

    fn touch(&self) {
        *self
            .last_used
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = tokio::time::Instant::now();
    }

    pub(super) fn access(&self) -> SdkResult<OwnedRwLockReadGuard<()>> {
        let guard = self.gate.clone().try_read_owned().map_err(|_| busy())?;
        if !self.active() {
            return Err(missing_context());
        }
        self.touch();
        Ok(guard)
    }

    pub(super) async fn download_access(&self) -> SdkResult<ContextAccess> {
        let guard = self.gate.clone().write_owned().await;
        let popups = self.popup_gate.clone().write_owned().await;
        if !self.active() {
            return Err(missing_context());
        }
        self.touch();
        Ok(ContextAccess::Download {
            _guard: guard,
            _popups: popups,
        })
    }

    fn try_exclusive(&self) -> SdkResult<OwnedRwLockWriteGuard<()>> {
        self.gate.clone().try_write_owned().map_err(|_| busy())
    }

    pub(super) async fn take_control(
        &self,
        timeout: Duration,
    ) -> SdkResult<OwnedRwLockWriteGuard<()>> {
        let guard = tokio::time::timeout(timeout, self.gate.clone().write_owned())
            .await
            .map_err(|_| busy())?;
        if !self.active() {
            return Err(missing_context());
        }
        self.touch();
        Ok(guard)
    }

    pub(super) fn is_retiring(&self) -> bool {
        self.retiring.is_cancelled()
    }

    pub(super) fn name(&self) -> Option<String> {
        self.name
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }

    pub(super) fn set_name(&self, name: Option<String>) {
        *self.name.lock().unwrap_or_else(|error| error.into_inner()) = name;
    }

    pub(in crate::plugin) fn cdp_context_id(&self) -> Option<&str> {
        self.cdp_context_id.as_deref()
    }

    pub(super) fn is_persistent(&self) -> bool {
        self.persistent
    }

    pub(super) fn lease(&self) -> SdkResult<ChromeLease> {
        self.chrome.lease()
    }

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
                *guard = Some(self.chrome.lease()?);
            }
        } else {
            *guard = None;
        }
        Ok(guard.is_some())
    }

    pub(super) fn is_exclusive_locked(&self) -> bool {
        self.gate.try_read().is_err()
    }

    fn idle(&self) -> bool {
        self.name().is_none()
            && !self.is_keep_alive()
            && self
                .last_used
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .elapsed()
                >= EMPTY_CONTEXT_IDLE
    }

    fn summary(&self) -> Value {
        let name = self.name();
        json!({
            "context_id": self.id,
            "scope": self.owner.scope(),
            "name": name,
            "default": name.is_none(),
            "persistent": self.persistent,
            "running": true,
            "keep_alive": self.is_keep_alive(),
        })
    }
}

fn busy() -> PluginError {
    PluginError::from_kind(
        PluginErrorKind::PolicyDenied,
        "The browser context is busy or under human control. Retry when it is available.",
    )
}

fn missing_context() -> PluginError {
    PluginError::invalid_params(
        "Browser context is unavailable. Use browser.contexts to find an accessible context.",
    )
}

/// Retire a CDP context if the caller was cancelled while Chrome created it.
struct CreatingContext {
    driver: BrowserDriver,
    id: Option<String>,
    creation: Option<OwnedMutexGuard<()>>,
}

impl Drop for CreatingContext {
    fn drop(&mut self) {
        if let Some(id) = self.id.take() {
            let driver = self.driver.clone();
            let creation = self.creation.take();
            tokio::spawn(async move {
                let _creation = creation;
                if let Err(error) = driver.dispose_context(&id).await
                    && !driver.is_closed()
                {
                    log_secondary_plugin_failure("retire incomplete browser context", &error);
                    driver.disconnect();
                }
            });
        }
    }
}

impl BrowserSessions {
    pub(super) async fn live_root_generation(&self) -> Option<u64> {
        self.root
            .lock()
            .await
            .as_ref()
            .filter(|root| !root.driver.is_closed())
            .map(|root| root.generation)
    }

    async fn existing_context(
        &self,
        owner: &ContextOwner,
        name: &Option<String>,
    ) -> Option<Arc<BrowserContext>> {
        let root = self.root.lock().await;
        let context = root.as_ref()?.contexts.values().find(|context| {
            context.active() && &context.owner == owner && &context.name() == name
        })?;
        context.touch();
        Some(context.clone())
    }

    pub(super) async fn set_context_keep_alive(
        &self,
        context_id: &str,
        keep_alive: bool,
    ) -> SdkResult<bool> {
        let mut found = false;
        if let Some(store) = &self.storage
            && store.get(context_id).is_some()
        {
            store.set_keep_alive(context_id, keep_alive)?;
            found = true;
        }
        if let Some(ctx) = self
            .live_contexts()
            .await
            .into_iter()
            .find(|ctx| ctx.id == context_id)
        {
            ctx.set_keep_alive(keep_alive)?;
            found = true;
        }
        if !found {
            return Err(missing_context());
        }
        Ok(keep_alive)
    }

    pub(super) async fn live_contexts(&self) -> Vec<Arc<BrowserContext>> {
        let mut contexts: Vec<Arc<BrowserContext>> = self
            .root
            .lock()
            .await
            .as_ref()
            .filter(|root| !root.driver.is_closed())
            .map(|root| {
                root.contexts
                    .values()
                    .filter(|context| context.active())
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        let persistent = self.persistent.lock().await;
        for entry in persistent.values() {
            if let Some(context) = entry.context.as_ref().filter(|ctx| ctx.active()) {
                contexts.push(context.clone());
            }
        }
        contexts
    }

    pub(super) async fn live_context(&self, id: &str) -> SdkResult<Arc<BrowserContext>> {
        if let Some(context) = self
            .root
            .lock()
            .await
            .as_ref()
            .filter(|root| !root.driver.is_closed())
            .and_then(|root| root.contexts.get(id))
            .filter(|context| context.active())
            .cloned()
        {
            return Ok(context);
        }
        self.persistent
            .lock()
            .await
            .get(id)
            .and_then(|entry| entry.context.as_ref())
            .filter(|context| context.active())
            .cloned()
            .ok_or_else(missing_context)
    }

    pub(super) fn persisted_records(&self) -> Vec<store::PersistedContextRecord> {
        self.storage
            .as_ref()
            .map(store::PersistentContextStore::list)
            .unwrap_or_default()
    }

    pub(super) fn persisted_record(&self, id: &str) -> Option<store::PersistedContextRecord> {
        self.storage.as_ref()?.get(id)
    }

    pub(super) fn create_persisted_context(
        &self,
        owner: &ContextOwner,
        name: String,
        keep_alive: bool,
    ) -> SdkResult<(store::PersistedContextRecord, bool)> {
        let store = self.storage.as_ref().ok_or_else(|| {
            PluginError::invalid_params("Persistent browser context storage is not configured.")
        })?;
        store.create_or_get(owner, name, keep_alive)
    }

    pub(super) async fn clear_closed_persistent_context(&self, id: &str) {
        let mut persistent = self.persistent.lock().await;
        if let Some(entry) = persistent.get_mut(id)
            && entry
                .context
                .as_ref()
                .is_some_and(|ctx| ctx.root.is_closed())
        {
            entry.context = None;
        }
    }

    pub(super) async fn any_browser_running(&self) -> bool {
        if self.live_root_generation().await.is_some() {
            return true;
        }
        let persistent = self.persistent.lock().await;
        persistent
            .values()
            .any(|entry| entry.context.as_ref().is_some_and(|ctx| ctx.active()))
    }

    pub(super) async fn rename_context_by_id(&self, id: &str, name: String) -> SdkResult<()> {
        let trimmed = name.trim();
        if trimmed.is_empty() || trimmed.chars().count() > 128 {
            return Err(PluginError::invalid_params(
                "Context name must be between 1 and 128 characters.",
            ));
        }
        let new_name = trimmed.to_owned();
        if let Some(store) = self.storage.as_ref()
            && store.get(id).is_some()
        {
            store.rename(id, new_name.clone())?;
            if let Ok(live) = self.live_context(id).await {
                live.set_name(Some(new_name));
            }
            return Ok(());
        }
        let live = self.live_context(id).await?;
        let existing = self.live_contexts().await;
        if existing.iter().any(|ctx| {
            ctx.id != live.id
                && ctx.owner == live.owner
                && ctx.name().as_deref() == Some(new_name.as_str())
        }) {
            return Err(PluginError::invalid_params(
                "A browser context with that name already exists in this scope.",
            ));
        }
        live.set_name(Some(new_name));
        Ok(())
    }

    pub(super) async fn ensure_persistent_context_live(
        self: &Arc<Self>,
        record: &store::PersistedContextRecord,
        host: Arc<dyn HostClient>,
        sandbox_network: Option<agena_process::sandbox::SandboxNetwork>,
    ) -> SdkResult<Arc<BrowserContext>> {
        let (chrome, start_lock) = {
            let mut persistent = self.persistent.lock().await;
            let entry =
                persistent
                    .entry(record.id.clone())
                    .or_insert_with(|| PersistentRuntimeEntry {
                        chrome: ChromeRuntime::default(),
                        start_lock: Arc::new(Mutex::new(())),
                        context: None,
                    });
            if let Some(context) = entry.context.as_ref().filter(|ctx| ctx.active()) {
                context.touch();
                return Ok(context.clone());
            }
            (entry.chrome.clone(), entry.start_lock.clone())
        };
        let _start = start_lock.lock().await;
        if let Some(context) = self
            .persistent
            .lock()
            .await
            .get(&record.id)
            .and_then(|entry| entry.context.as_ref())
            .filter(|ctx| ctx.active())
            .cloned()
        {
            context.touch();
            return Ok(context);
        }
        let store = self.storage.as_ref().ok_or_else(missing_context)?;
        let profile_dir = store.ensure_profile_dir(&record.id)?;
        let options = self
            .chrome_options()
            .with_profile(profile_dir)
            .with_sandbox_network(sandbox_network);
        let endpoint = chrome.endpoint(options).await?;
        let driver = BrowserDriver::connect_root(&endpoint, None).await?;
        if let Err(error) = driver.deny_default_downloads().await {
            driver.disconnect();
            return Err(error);
        }
        if let Err(error) = popups::watch(self, &driver, host, Some(record.id.clone())).await {
            driver.disconnect();
            return Err(error);
        }
        let keep_alive = record.keep_alive.then(|| chrome.lease()).transpose()?;
        let context = Arc::new(BrowserContext {
            id: record.id.clone(),
            cdp_context_id: None,
            persistent: true,
            chrome: chrome.clone(),
            endpoint,
            root: driver,
            owner: record.owner.to_context_owner(),
            name: std::sync::Mutex::new(Some(record.name.clone())),
            gate: Arc::default(),
            popup_gate: Arc::default(),
            retiring: Default::default(),
            last_used: std::sync::Mutex::new(tokio::time::Instant::now()),
            keep_alive: std::sync::Mutex::new(keep_alive),
        });
        let mut persistent = self.persistent.lock().await;
        if let Some(entry) = persistent.get_mut(&record.id) {
            entry.context = Some(context.clone());
        }
        Ok(context)
    }

    pub(super) async fn delete_context_by_id(
        self: &Arc<Self>,
        id: &str,
        host: Arc<dyn HostClient>,
        message: &'static str,
    ) -> SdkResult<Vec<String>> {
        self.delete_context_by_id_with_guard(id, None, host, message)
            .await
    }

    pub(super) async fn delete_context_by_id_with_guard(
        self: &Arc<Self>,
        id: &str,
        exclusive_guard: Option<(Arc<BrowserContext>, OwnedRwLockWriteGuard<()>)>,
        host: Arc<dyn HostClient>,
        message: &'static str,
    ) -> SdkResult<Vec<String>> {
        let closed_pages = if let Some((context, guard)) = exclusive_guard {
            self.retire_context(context, guard, host, message)
                .await
                .map_err(|error| PluginError::internal_error(&error))??
        } else if let Ok(context) = self.live_context(id).await {
            self.close_context(context, host, message).await?
        } else if self.persisted_record(id).is_some() {
            Vec::new()
        } else {
            return Err(missing_context());
        };
        if let Some(store) = self.storage.as_ref()
            && store.remove(id)?.is_some()
        {
            let entry = self.persistent.lock().await.remove(id);
            if let Some(entry) = entry {
                let _ = entry.chrome.shutdown().await;
            }
            let id_owned = id.to_owned();
            let dir = store.profile_dir(&id_owned).ok();
            if let Some(dir) = dir {
                let _ = tokio::task::spawn_blocking(move || {
                    for attempt in 0..3 {
                        if !dir.exists() {
                            break;
                        }
                        match std::fs::remove_dir_all(&dir) {
                            Ok(()) => break,
                            Err(_) if attempt < 2 => {
                                std::thread::sleep(Duration::from_millis(100));
                            }
                            Err(error) => {
                                tracing::warn!(
                                    path = %dir.display(),
                                    %error,
                                    "failed to remove persistent browser profile directory"
                                );
                            }
                        }
                    }
                })
                .await;
            }
        }
        Ok(closed_pages)
    }

    pub(super) async fn private_contexts(&self, owner: &BrowserOwner) -> Vec<Arc<BrowserContext>> {
        self.live_contexts().await.into_iter()
            .filter(|context| matches!(&context.owner, ContextOwner::Session(session) if session == owner))
            .collect()
    }

    pub(super) async fn close_context(
        self: &Arc<Self>,
        context: Arc<BrowserContext>,
        host: Arc<dyn HostClient>,
        message: &'static str,
    ) -> SdkResult<Vec<String>> {
        let guard = context.try_exclusive()?;
        self.retire_context(context, guard, host, message)
            .await
            .map_err(|error| PluginError::internal_error(&error))?
    }

    pub(in crate::plugin) fn retire_context(
        self: &Arc<Self>,
        context: Arc<BrowserContext>,
        guard: OwnedRwLockWriteGuard<()>,
        host: Arc<dyn HostClient>,
        message: &'static str,
    ) -> tokio::task::JoinHandle<SdkResult<Vec<String>>> {
        context.quarantine();
        let state = self.clone();
        tokio::spawn(async move {
            let _guard = guard;
            state
                .dispose_context(&context, host.as_ref(), message)
                .await
        })
    }

    async fn dispose_context(
        &self,
        context: &BrowserContext,
        host: &dyn HostClient,
        message: &str,
    ) -> SdkResult<Vec<String>> {
        let disposed = if let Some(cdp_id) = context.cdp_context_id() {
            context.root.dispose_context(cdp_id).await
        } else {
            context.root.close_browser().await;
            context.root.disconnect();
            context.chrome.shutdown().await
        };
        let pages = self.finish_disposed_context(context, host, message).await;
        disposed?;
        Ok(pages)
    }

    async fn finish_disposed_context(
        &self,
        context: &BrowserContext,
        host: &dyn HostClient,
        message: &str,
    ) -> Vec<String> {
        let popup_guard = context.popup_gate.clone().write_owned().await;
        let pages = self.remove_context_pages(&context.id).await;
        for page in &pages {
            page.driver.disconnect();
            self.content.lock().await.remove_page(&page.id);
        }
        drop(popup_guard);
        if context.is_persistent() {
            let mut persistent = self.persistent.lock().await;
            if let Some(entry) = persistent.get_mut(&context.id) {
                entry.context = None;
            }
        } else if let Some(root) = self.root.lock().await.as_mut() {
            root.contexts.remove(&context.id);
        }
        for page in &pages {
            page.publish(BackgroundActivityStatus::Stopped, Some(message), host)
                .await;
        }
        pages.iter().map(|page| page.id.clone()).collect()
    }

    pub(super) fn page_context_failure(
        self: &Arc<Self>,
        context: &Arc<BrowserContext>,
        host: Arc<dyn HostClient>,
    ) -> crate::driver::PageContextFailure {
        let state = Arc::downgrade(self);
        let context = context.clone();
        crate::driver::PageContextFailure {
            revoke: context.retiring.clone(),
            on_disposed: Box::new(move || {
                if let Some(state) = state.upgrade() {
                    tokio::spawn(async move {
                        state
                            .finish_disposed_context(
                                &context,
                                host.as_ref(),
                                "Browser context quarantined.",
                            )
                            .await;
                    });
                }
            }),
        }
    }

    pub(super) async fn reap_contexts(
        self: &Arc<Self>,
        host: Arc<dyn HostClient>,
    ) -> Vec<tokio::task::JoinHandle<SdkResult<Vec<String>>>> {
        let mut reaped = Vec::new();
        for context in self.live_contexts().await {
            if !context.idle() {
                continue;
            }
            let Ok(guard) = context.try_exclusive() else {
                continue;
            };
            if context.idle()
                && !self
                    .pages
                    .lock()
                    .await
                    .values()
                    .any(|page| Arc::ptr_eq(&page.context, &context))
            {
                // Retirement is independently owned once the exclusive gate is acquired.
                reaped.push(self.retire_context(
                    context,
                    guard,
                    host.clone(),
                    "Empty browser context expired.",
                ));
            }
        }
        reaped
    }

    pub(in crate::plugin) fn retire_quarantined(
        self: &Arc<Self>,
        context: Arc<BrowserContext>,
        host: Arc<dyn HostClient>,
    ) {
        context.quarantine();
        let state = self.clone();
        tokio::spawn(async move {
            let _guard = context.gate.clone().write_owned().await;
            if let Err(error) = state
                .dispose_context(&context, host.as_ref(), "Browser context quarantined.")
                .await
            {
                log_secondary_plugin_failure("retire quarantined browser context", &error);
            }
        });
    }

    async fn remove_context_pages(&self, id: &str) -> Vec<Arc<BrowserPage>> {
        let mut pages = self.pages.lock().await;
        let ids: Vec<_> = pages
            .values()
            .filter(|page| page.context.id == id)
            .map(|page| page.id.clone())
            .collect();
        ids.iter().filter_map(|id| pages.remove(id)).collect()
    }
}

impl BrowserPlugin {
    async fn bot_id(&self) -> SdkResult<Option<Uuid>> {
        let identity = self.state()?.host.bot_context().await?;
        match identity["enabled"].as_bool() {
            Some(false) => Ok(None),
            Some(true) => identity["bot_id"]
                .as_str()
                .and_then(|id| id.parse().ok())
                .map(Some)
                .ok_or_else(|| PluginError::internal("Invalid Bot identity from the host")),
            None => Err(PluginError::internal("Invalid Bot context from the host")),
        }
    }

    pub(super) async fn can_access_context(
        &self,
        caller: &BrowserOwner,
        context: &BrowserContext,
    ) -> SdkResult<bool> {
        let bot = if matches!(&context.owner, ContextOwner::Bot(_)) {
            self.bot_id().await?
        } else {
            None
        };
        Ok(context.owner.visible(caller, bot))
    }

    pub(super) async fn accessible_context(
        &self,
        caller: &BrowserOwner,
        id: &str,
    ) -> SdkResult<Arc<BrowserContext>> {
        if let Ok(context) = self.browser_state.live_context(id).await {
            if !self.can_access_context(caller, &context).await? {
                return Err(missing_context());
            }
            return Ok(context);
        }
        let Some(record) = self.browser_state.persisted_record(id) else {
            return Err(missing_context());
        };
        let owner = record.owner.to_context_owner();
        let bot = if matches!(&owner, ContextOwner::Bot(_)) {
            self.bot_id().await?
        } else {
            None
        };
        if !owner.visible(caller, bot) {
            return Err(missing_context());
        }
        let host = self.browser_state.activity_host(&self.state()?.host);
        let sandbox_network = if matches!(record.owner.to_context_owner(), ContextOwner::Global) {
            resolve_global_sandbox_network(
                self.browser_state.global_network_override(),
                &self.state()?.host,
            )
            .await
        } else {
            resolve_host_sandbox_network(&self.state()?.host).await
        };
        self.browser_state
            .ensure_persistent_context_live(&record, host, sandbox_network)
            .await
    }

    pub(super) async fn visible_contexts(
        &self,
        caller: &BrowserOwner,
        filter: Option<&str>,
    ) -> SdkResult<Vec<Arc<BrowserContext>>> {
        if let Some(id) = filter {
            return Ok(vec![self.accessible_context(caller, id).await?]);
        }
        let mut contexts = self.browser_state.live_contexts().await;
        let bot = if contexts
            .iter()
            .any(|context| matches!(&context.owner, ContextOwner::Bot(_)))
        {
            self.bot_id().await?
        } else {
            None
        };
        contexts.retain(|context| context.owner.visible(caller, bot));
        Ok(contexts)
    }

    async fn ensure_root(&self) -> SdkResult<u64> {
        let state = &self.browser_state;
        if let Some(generation) = state.live_root_generation().await {
            return Ok(generation);
        }
        let _start = state.root_start.lock().await;
        if let Some(generation) = state.live_root_generation().await {
            return Ok(generation);
        }
        let generation = state.root_generation.fetch_add(1, Ordering::AcqRel) + 1;
        let sandbox_network = resolve_host_sandbox_network(&self.state()?.host).await;
        let endpoint = state
            .local
            .endpoint(
                self.config()?
                    .chrome_options()
                    .with_sandbox_network(sandbox_network),
            )
            .await?;
        let driver = BrowserDriver::connect_root(&endpoint, None).await?;
        let host = state.activity_host(&self.state()?.host);
        popups::watch(state, &driver, host, None).await?;
        let mut root = state.root.lock().await;
        if generation != state.root_generation.load(Ordering::Acquire) {
            driver.disconnect();
            return Err(missing_context());
        }
        root.replace(BrowserRoot {
            generation,
            endpoint,
            driver,
            contexts: BTreeMap::new(),
        });
        Ok(generation)
    }

    async fn get_or_create_context(
        &self,
        owner: ContextOwner,
        name: Option<String>,
        keep_alive: Option<ChromeLease>,
    ) -> SdkResult<(Arc<BrowserContext>, bool)> {
        let state = &self.browser_state;
        if let Some(context) = state.existing_context(&owner, &name).await {
            return Ok((context, false));
        }
        let creating = state.context_creation.clone().lock_owned().await;
        if let Some(context) = state.existing_context(&owner, &name).await {
            return Ok((context, false));
        }
        let generation = self.ensure_root().await?;
        let host = state.activity_host(&self.state()?.host);
        let reaped = state.reap_contexts(host).await;
        if state
            .root
            .lock()
            .await
            .as_ref()
            .is_some_and(|root| root.contexts.len() >= MAX_CONTEXTS)
        {
            for retirement in reaped {
                if let Ok(Err(error)) = retirement.await {
                    log_secondary_plugin_failure("expire browser context", &error);
                }
            }
        }
        let (endpoint, driver) = {
            let root = state.root.lock().await;
            let root = root
                .as_ref()
                .filter(|root| root.generation == generation && !root.driver.is_closed())
                .ok_or_else(missing_context)?;
            if root.contexts.len() >= MAX_CONTEXTS {
                return Err(PluginError::invalid_params(
                    "Browser context quota reached. Use browser.close_context to free a context.",
                ));
            }
            (root.endpoint.clone(), root.driver.clone())
        };
        let worker_driver = driver.clone();
        let mut created = tokio::spawn(async move {
            let id = worker_driver.create_context().await?;
            Ok::<_, PluginError>(CreatingContext {
                driver: worker_driver,
                id: Some(id),
                creation: Some(creating),
            })
        })
        .await
        .map_err(|error| PluginError::internal_error(&error))??;
        let mut root = state.root.lock().await;
        let root = root
            .as_mut()
            .filter(|root| root.generation == generation && !root.driver.is_closed())
            .ok_or_else(missing_context)?;
        let cdp_id = created.id.take().expect("Chrome returned a context ID");
        let context = Arc::new(BrowserContext {
            id: cdp_id.clone(),
            cdp_context_id: Some(cdp_id),
            persistent: false,
            chrome: state.local.clone(),
            endpoint,
            root: driver,
            owner,
            name: std::sync::Mutex::new(name),
            gate: Arc::default(),
            popup_gate: Arc::default(),
            retiring: Default::default(),
            last_used: std::sync::Mutex::new(tokio::time::Instant::now()),
            keep_alive: std::sync::Mutex::new(keep_alive),
        });
        root.contexts.insert(context.id.clone(), context.clone());
        Ok((context, true))
    }

    pub(super) async fn default_context(
        &self,
        caller: BrowserOwner,
    ) -> SdkResult<Arc<BrowserContext>> {
        self.get_or_create_context(ContextOwner::Session(caller), None, None)
            .await
            .map(|(context, _)| context)
    }

    pub(in crate::plugin) async fn list_contexts(
        &self,
        call: &ToolInvokeContext<'_>,
    ) -> SdkResult<ToolInvokeOutput> {
        let caller = browser_owner(call)?;
        let live = self.visible_contexts(&caller, None).await?;
        let mut seen = std::collections::BTreeSet::new();
        let mut contexts: Vec<Value> = live
            .iter()
            .map(|context| {
                seen.insert(context.id.clone());
                context.summary()
            })
            .collect();
        let persisted = self.browser_state.persisted_records();
        let needs_bot = persisted
            .iter()
            .any(|record| matches!(&record.owner, store::PersistedOwner::Bot { .. }));
        let bot = if needs_bot {
            self.bot_id().await?
        } else {
            None
        };
        for record in persisted {
            if seen.contains(&record.id) {
                continue;
            }
            let owner = record.owner.to_context_owner();
            if !owner.visible(&caller, bot) {
                continue;
            }
            contexts.push(json!({
                "context_id": record.id,
                "scope": owner.scope(),
                "name": record.name,
                "default": false,
                "persistent": true,
                "running": false,
                "keep_alive": record.keep_alive,
            }));
        }
        let summary = format!("{} browser contexts", contexts.len());
        let text = if contexts.is_empty() {
            "No accessible browser contexts.".into()
        } else {
            contexts
                .iter()
                .map(|row| {
                    let name = row["name"].as_str().unwrap_or("Default");
                    let id = row["context_id"].as_str().unwrap_or_default();
                    let scope = row["scope"].as_str().unwrap_or_default();
                    let persistent = row["persistent"].as_bool().unwrap_or(false);
                    let running = row["running"].as_bool().unwrap_or(true);
                    let tag = match (persistent, running) {
                        (true, true) => " · persistent · running",
                        (true, false) => " · persistent · saved",
                        (false, _) => "",
                    };
                    format!("- {name} · {scope}{tag} · {id}")
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
        let data = json!({"contexts": contexts});
        Ok(ToolInvokeOutput::from_parts(
            "List browser contexts",
            summary,
            text,
            Some(data),
            Default::default(),
            Vec::new(),
        ))
    }

    pub(in crate::plugin) async fn create_browser_context(
        &self,
        call: &ToolInvokeContext<'_>,
        input: &BrowserContextCreateInput,
    ) -> SdkResult<ToolInvokeOutput> {
        let _control = self.browser_state.agent_access(call.session_id).await?;
        let caller = browser_owner(call)?;
        let owner = match input.scope {
            BrowserContextScope::Session => ContextOwner::Session(caller),
            BrowserContextScope::Workspace if !caller.workspace.as_os_str().is_empty() => {
                ContextOwner::Workspace(caller.workspace)
            }
            BrowserContextScope::Workspace => {
                return Err(PluginError::invalid_params(
                    "This conversation has no workspace",
                ));
            }
            BrowserContextScope::Bot => {
                ContextOwner::Bot(self.bot_id().await?.ok_or_else(|| {
                    PluginError::invalid_params("This conversation belongs to no AI Bot")
                })?)
            }
            BrowserContextScope::Global => ContextOwner::Global,
        };
        if input.persistent && self.browser_state.storage.is_some() {
            let (record, created) = self.browser_state.create_persisted_context(
                &owner,
                input.name.clone(),
                input.keep_alive,
            )?;
            let running = self.browser_state.live_context(&record.id).await.is_ok();
            let data = json!({
                "context_id": record.id,
                "scope": owner.scope(),
                "name": record.name,
                "default": false,
                "persistent": true,
                "running": running,
                "keep_alive": record.keep_alive,
                "created": created,
            });
            let summary = if created {
                "Persistent browser context created"
            } else {
                "Persistent browser context reused"
            };
            return Ok(ToolInvokeOutput::from_parts(
                "Create browser context",
                summary,
                format!("{} · persistent · {}", input.name, record.id),
                Some(data),
                Default::default(),
                Vec::new(),
            ));
        }
        let _lease = self.browser_state.lease()?;
        let keep_alive = input
            .keep_alive
            .then(|| self.browser_state.lease())
            .transpose()?;
        let (context, created) = self
            .get_or_create_context(owner, Some(input.name.clone()), keep_alive)
            .await?;
        let mut data = context.summary();
        data["created"] = json!(created);
        let summary = if created {
            "Browser context created"
        } else {
            "Browser context reused"
        };
        Ok(ToolInvokeOutput::from_parts(
            "Create browser context",
            summary,
            format!("{} · {}", input.name, context.id),
            Some(data),
            Default::default(),
            Vec::new(),
        ))
    }

    pub(in crate::plugin) async fn close_browser_context(
        &self,
        call: &ToolInvokeContext<'_>,
        id: &str,
    ) -> SdkResult<ToolInvokeOutput> {
        let _control = self.browser_state.agent_access(call.session_id).await?;
        let caller = browser_owner(call)?;
        if let Ok(context) = self.browser_state.live_context(id).await {
            if !self.can_access_context(&caller, &context).await? {
                return Err(missing_context());
            }
        } else if let Some(record) = self.browser_state.persisted_record(id) {
            let owner = record.owner.to_context_owner();
            let bot = if matches!(&owner, ContextOwner::Bot(_)) {
                self.bot_id().await?
            } else {
                None
            };
            if !owner.visible(&caller, bot) {
                return Err(missing_context());
            }
        } else {
            return Err(missing_context());
        }
        let host = self.browser_state.activity_host(&self.state()?.host);
        let closed = self
            .browser_state
            .delete_context_by_id(id, host, "Browser context closed.")
            .await?;
        Ok(browser_output(
            "Close browser context",
            "Browser context closed".into(),
            json!({"context_id": id, "closed_sessions": closed}),
        ))
    }
}

pub(super) async fn resolve_host_sandbox_network(
    host: &Arc<dyn HostClient>,
) -> Option<agena_process::sandbox::SandboxNetwork> {
    if !agena_process::sandbox_browser::is_supported() {
        return None;
    }
    let prepared = host
        .prepare_worker_sandbox(agena_plugin_host::sdk::host_api::HostProcessResources::default())
        .await
        .ok()?;
    let policy: agena_process::sandbox::SandboxPolicy =
        serde_json::from_value(prepared.policy).ok()?;
    if policy.disabled {
        return None;
    }
    Some(policy.network)
}

async fn resolve_global_sandbox_network(
    override_policy: Option<agena_domain::NetworkPermissionConfig>,
    host: &Arc<dyn HostClient>,
) -> Option<agena_process::sandbox::SandboxNetwork> {
    if !agena_process::sandbox_browser::is_supported() {
        return None;
    }
    if let Some(policy) = override_policy {
        return Some(agena_process::sandbox::SandboxNetwork::Native {
            policy: policy.resolved(),
        });
    }
    // Check whether global sandbox is enabled and read global permission.network
    // directly so a global context never inherits whichever session woke it up.
    if let Ok(val) = host.read_config(Some("sandbox".to_owned())).await
        && val.as_bool() == Some(false)
    {
        return None;
    }
    if let Ok(val) = host
        .read_config(Some("permission.network".to_owned()))
        .await
        && let Ok(policy) = serde_json::from_value::<agena_domain::NetworkPermissionConfig>(val)
    {
        return Some(agena_process::sandbox::SandboxNetwork::Native {
            policy: policy.resolved(),
        });
    }
    Some(agena_process::sandbox::SandboxNetwork::Native {
        policy: agena_domain::NetworkPermissionConfig::default().resolved(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::{SinkExt, StreamExt};
    use tokio::{net::TcpListener, sync::oneshot, time::timeout};
    use tokio_tungstenite::{accept_async, tungstenite::Message};

    async fn listen() -> (TcpListener, String) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!(
            "ws://{}/devtools/browser/test",
            listener.local_addr().unwrap()
        );
        (listener, endpoint)
    }

    #[tokio::test]
    async fn stopped_interception_closes_the_target_before_detach_even_during_takeover() {
        // Force the page event loop to stop via main session detach, then
        // interrupt root acknowledgements to observe disposal before page detach.
        for close_succeeds in [true, false] {
            timeout(Duration::from_secs(8), async {
                let (root_peer, root_endpoint) = listen().await;
                let (page_peer, endpoint) = listen().await;
                let (root_commands, mut commands) = mpsc::channel(1);
                let (detached, mut page_detached) = oneshot::channel();
                let (trigger_detach, mut detach_rx) = oneshot::channel::<()>();
                let root_task = tokio::spawn(async move {
                    let (socket, _) = root_peer.accept().await.unwrap();
                    let mut socket = accept_async(socket).await.unwrap();
                    while let Some(Ok(Message::Text(text))) = socket.next().await {
                        let command: Value = serde_json::from_str(&text).unwrap();
                        let (reply, response) = oneshot::channel::<Value>();
                        root_commands.send((command.clone(), reply)).await.unwrap();
                        let result = response.await.unwrap();
                        let response = json!({"id": command["id"], "result": result});
                        socket.send(Message::Text(response.to_string().into())).await.unwrap();
                    }
                });
                let page_task = tokio::spawn(async move {
                    let (socket, _) = page_peer.accept().await.unwrap();
                    let mut socket = accept_async(socket).await.unwrap();
                    let mut triggered = false;
                    loop {
                        tokio::select! {
                            res = &mut detach_rx, if !triggered => {
                                triggered = true;
                                if res.is_ok() {
                                    let event = Message::Text(r#"{"method":"Target.detachedFromTarget","params":{"sessionId":"page"}}"#.into());
                                    socket.send(event).await.unwrap();
                                }
                            }
                            msg = socket.next() => {
                                let Some(Ok(Message::Text(text))) = msg else { break };
                                let command: Value = serde_json::from_str(&text).unwrap();
                                let result = if command["method"] == "Target.attachToTarget" {
                                    json!({"sessionId":"page"})
                                } else {
                                    json!({})
                                };
                                let reply = json!({"id": command["id"], "result": result});
                                socket.send(Message::Text(reply.to_string().into())).await.unwrap();
                            }
                        }
                    }
                    detached.send(()).unwrap();
                });

                let root = BrowserDriver::connect_root(&root_endpoint, None).await.unwrap();
                let context = Arc::new(BrowserContext {
                    id: "context".into(),
                    cdp_context_id: Some("context".into()),
                    persistent: false,
                    chrome: ChromeRuntime::default(),
                    endpoint,
                    root,
                    owner: ContextOwner::Global,
                    name: std::sync::Mutex::new(None),
                    gate: Arc::default(),
                    popup_gate: Arc::default(),
                    retiring: Default::default(),
                    last_used: std::sync::Mutex::new(tokio::time::Instant::now()),
                    keep_alive: std::sync::Mutex::new(None),
                });
                let _takeover = context.take_control(Duration::from_secs(1)).await.unwrap();
                let operator_authority = context.retiring.child_token();
                let state = Arc::new(BrowserSessions::default());
                let (sender, _events) = mpsc::channel(1);
                let page = context.root.connect_page(
                    &context.endpoint, "target", context.cdp_context_id(),
                    PageEvents::Activity {
                        sender,
                        capture_console: false,
                        allow_popups: false,
                        context_failure: state.page_context_failure(
                            &context, Arc::new(agena_plugin_sdk::host_api::NoopHostClient),
                        ),
                    },
                ).await.unwrap();
                trigger_detach.send(()).unwrap();

                for _ in 0..if close_succeeds { 1 } else { 2 } {
                    let (command, reply) = commands.recv().await.unwrap();
                    assert_eq!(command["method"], "Target.closeTarget");
                    assert_eq!(command["params"]["targetId"], "target");
                    assert!(command.get("sessionId").is_none());
                    assert!(matches!(page_detached.try_recv(), Err(oneshot::error::TryRecvError::Empty)));
                    reply.send(json!({"success":close_succeeds})).unwrap();
                    if !close_succeeds {
                        let (command, reply) = commands.recv().await.unwrap();
                        assert_eq!(command["method"], "Target.getTargetInfo");
                        reply.send(json!({"targetInfo":{"targetId":"target"}})).unwrap();
                    }
                }
                if !close_succeeds {
                    let (command, reply) = commands.recv().await.unwrap();
                    assert_eq!(command["method"], "Target.disposeBrowserContext");
                    assert_eq!(command["params"]["browserContextId"], "context");
                    assert!(operator_authority.is_cancelled());
                    assert!(matches!(page_detached.try_recv(), Err(oneshot::error::TryRecvError::Empty)));
                    reply.send(json!({})).unwrap();
                }
                page_detached.await.unwrap();
                assert_eq!(context.is_retiring(), !close_succeeds);
                assert!(page.is_closed());
                page_task.await.unwrap();
                root_task.abort();
            }).await.expect("interception cleanup completes while the takeover guard is held");
        }
    }
}
