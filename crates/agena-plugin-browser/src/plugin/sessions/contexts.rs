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
    fn scope(&self) -> BrowserContextScope {
        match self {
            Self::Session(_) => BrowserContextScope::Session,
            Self::Workspace(_) => BrowserContextScope::Workspace,
            Self::Bot(_) => BrowserContextScope::Bot,
            Self::Global => BrowserContextScope::Global,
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
    pub(crate) endpoint: String,
    pub(super) root: BrowserDriver,
    pub(super) owner: ContextOwner,
    name: Option<String>,
    // A human takeover holds the write guard for its duration. Page calls
    // hold a read guard so retiring a context cannot race an active action.
    gate: Arc<RwLock<()>>,
    pub(super) popup_gate: Arc<RwLock<()>>,
    pub(super) retiring: tokio_util::sync::CancellationToken,
    last_used: std::sync::Mutex<tokio::time::Instant>,
    keep_alive: Option<ChromeLease>,
}

impl BrowserContext {
    fn active(&self) -> bool {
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

    fn idle(&self) -> bool {
        self.name.is_none()
            && self.keep_alive.is_none()
            && self
                .last_used
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .elapsed()
                >= EMPTY_CONTEXT_IDLE
    }

    fn summary(&self) -> Value {
        json!({
            "context_id": self.id,
            "scope": self.owner.scope(),
            "name": self.name,
            "default": self.name.is_none(),
            "keep_alive": self.keep_alive.is_some(),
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
    async fn live_root_generation(&self) -> Option<u64> {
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
        let context =
            root.as_ref()?.contexts.values().find(|context| {
                context.active() && &context.owner == owner && &context.name == name
            })?;
        context.touch();
        Some(context.clone())
    }

    async fn live_contexts(&self) -> Vec<Arc<BrowserContext>> {
        self.root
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
            .unwrap_or_default()
    }

    async fn live_context(&self, id: &str) -> SdkResult<Arc<BrowserContext>> {
        self.root
            .lock()
            .await
            .as_ref()
            .filter(|root| !root.driver.is_closed())
            .and_then(|root| root.contexts.get(id))
            .filter(|context| context.active())
            .cloned()
            .ok_or_else(missing_context)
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
        let disposed = context.root.dispose_context(&context.id).await;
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
        if let Some(root) = self.root.lock().await.as_mut() {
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
        let context = self.browser_state.live_context(id).await?;
        if !self.can_access_context(caller, &context).await? {
            return Err(missing_context());
        }
        Ok(context)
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
        let endpoint = state
            .local
            .endpoint(self.config()?.chrome_options())
            .await?;
        let driver = BrowserDriver::connect_root(&endpoint, None).await?;
        let host = state.activity_host(&self.state()?.host);
        popups::watch(state, &driver, host).await?;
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
        let context = Arc::new(BrowserContext {
            id: created.id.take().expect("Chrome returned a context ID"),
            endpoint,
            root: driver,
            owner,
            name,
            gate: Arc::default(),
            popup_gate: Arc::default(),
            retiring: Default::default(),
            last_used: std::sync::Mutex::new(tokio::time::Instant::now()),
            keep_alive,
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
        let contexts: Vec<_> = self
            .visible_contexts(&caller, None)
            .await?
            .iter()
            .map(|context| context.summary())
            .collect();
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
                    format!("- {name} · {scope} · {id}")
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
        let _control = handoff::agent_access(self.browser_state.control(call.session_id)).await?;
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
        let _control = handoff::agent_access(self.browser_state.control(call.session_id)).await?;
        let context = self.accessible_context(&browser_owner(call)?, id).await?;
        let _lease = self.browser_state.lease()?;
        let host = self.browser_state.activity_host(&self.state()?.host);
        let closed = self
            .browser_state
            .close_context(context, host, "Browser context closed.")
            .await?;
        Ok(browser_output(
            "Close browser context",
            "Browser context closed".into(),
            json!({"context_id": id, "closed_sessions": closed}),
        ))
    }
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
    async fn lagged_interception_closes_the_target_before_detach_even_during_takeover() {
        // Force bounded-buffer lag before setup returns, then interrupt root
        // acknowledgements to observe the order of disposal and page detach.
        for close_succeeds in [true, false] {
            timeout(Duration::from_secs(8), async {
                let (root_peer, root_endpoint) = listen().await;
                let (page_peer, endpoint) = listen().await;
                let (root_commands, mut commands) = mpsc::channel(1);
                let (detached, mut page_detached) = oneshot::channel();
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
                    while let Some(Ok(Message::Text(text))) = socket.next().await {
                        let command: Value = serde_json::from_str(&text).unwrap();
                        if command["method"] == "Runtime.enable" {
                            let event = Message::Text(r#"{"method":"Page.frameStoppedLoading","sessionId":"page","params":{"frameId":"target"}}"#.into());
                            for _ in 0..4200 {
                                socket.send(event.clone()).await.unwrap();
                            }
                        }
                        let result = if command["method"] == "Target.attachToTarget" {
                            json!({"sessionId":"page"})
                        } else {
                            json!({})
                        };
                        let reply = json!({"id": command["id"], "result": result});
                        socket.send(Message::Text(reply.to_string().into())).await.unwrap();
                    }
                    detached.send(()).unwrap();
                });

                let root = BrowserDriver::connect_root(&root_endpoint, None).await.unwrap();
                let context = Arc::new(BrowserContext {
                    id: "context".into(),
                    endpoint,
                    root,
                    owner: ContextOwner::Global,
                    name: None,
                    gate: Arc::default(),
                    popup_gate: Arc::default(),
                    retiring: Default::default(),
                    last_used: std::sync::Mutex::new(tokio::time::Instant::now()),
                    keep_alive: None,
                });
                let _takeover = context.take_control(Duration::from_secs(1)).await.unwrap();
                let operator_authority = context.retiring.child_token();
                let state = Arc::new(BrowserSessions::default());
                let (sender, _events) = mpsc::channel(1);
                let page = context.root.connect_page(
                    &context.endpoint, "target", &context.id,
                    PageEvents::Activity {
                        sender,
                        capture_console: false,
                        allow_popups: false,
                        context_failure: state.page_context_failure(
                            &context, Arc::new(agena_plugin_sdk::host_api::NoopHostClient),
                        ),
                    },
                ).await.unwrap();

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
