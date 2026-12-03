use super::*;
use tokio::{sync::Semaphore, task::JoinSet};

const MAX_PENDING_REQUESTS: usize = 512;

pub(super) async fn prepare_page(
    client: &CdpClient,
    session: &str,
    diagnostics: bool,
    disposable: bool,
) -> Result<(), String> {
    install_page_policy(client, session, disposable).await?;
    enable_page_domains(client, session, diagnostics).await
}

pub(super) async fn enable_page_domains(
    client: &CdpClient,
    session: &str,
    diagnostics: bool,
) -> Result<(), String> {
    let (total_bytes, resource_bytes) = if diagnostics {
        (4 * MAX_BODY_BYTES, MAX_BODY_BYTES)
    } else {
        (65_536, 16_384)
    };
    for (method, params) in [
        (
            "Network.enable",
            json!({
                "maxTotalBufferSize": total_bytes, "maxResourceBufferSize": resource_bytes, "maxPostDataSize": 0,
            }),
        ),
        ("Page.enable", json!({})),
        ("Runtime.enable", json!({})),
        ("Network.setBypassServiceWorker", json!({"bypass": true})),
        ("Network.setCacheDisabled", json!({"cacheDisabled": true})),
    ] {
        client
            .send_command(method, Some(params), Some(session))
            .await?;
    }
    if diagnostics {
        client
            .send_command("Log.enable", None, Some(session))
            .await?;
    }
    Ok(())
}

pub(super) async fn install_page_policy(
    client: &CdpClient,
    session: &str,
    disposable: bool,
) -> Result<(), String> {
    let filter = if disposable {
        json!([{"type": "iframe"}, {"type": "worker"}, {"type": "shared_worker"}, {"type": "service_worker"}, {"exclude": true}])
    } else {
        json!([{"type": "iframe"}, {"exclude": true}])
    };
    for (method, params) in [
        (
            "Fetch.enable",
            json!({"patterns": [{"urlPattern": "*", "requestStage": "Request"}]}),
        ),
        (
            "Target.setAutoAttach",
            json!({
                "autoAttach": true, "waitForDebuggerOnStart": true, "flatten": true,
                "filter": filter,
            }),
        ),
    ] {
        client
            .send_command(method, Some(params), Some(session))
            .await?;
    }
    if disposable {
        // Fetch does not cover all browser networking. The disposable renderer is
        // direct-mode only and blocks these APIs before author scripts run.
        client
            .send_command(
                "Network.setBlockedURLs",
                Some(json!({
                    "urls": ["ws://*", "wss://*"],
                })),
                Some(session),
            )
            .await?;
        client
            .send_command(
                "Page.addScriptToEvaluateOnNewDocument",
                Some(json!({
                    "source": r#"for (const name of ['WebSocket', 'WebSocketStream', 'WebTransport',
                'RTCPeerConnection', 'webkitRTCPeerConnection']) {
                Object.defineProperty(globalThis, name, {value: undefined, configurable: false});
            }"#,
                })),
                Some(session),
            )
            .await?;
    }
    Ok(())
}

pub(super) async fn run_page_events(
    client: &Arc<CdpClient>,
    mut events: broadcast::Receiver<CdpEvent>,
    session: &str,
    observer: &PageEvents,
    state: Arc<PageEventsState>,
    closed: &CancellationToken,
) -> Result<(), String> {
    let mut requests = JoinSet::new();
    let mut attached = HashSet::new();
    let disposable = matches!(observer, PageEvents::Network(_));
    let slots = Arc::new(Semaphore::new(16));
    let mut heartbeat = tokio::time::interval(Duration::from_secs(1));
    loop {
        tokio::select! {
            _ = closed.cancelled() => return Ok(()),
            _ = heartbeat.tick() => {
                if !client.is_connected() { return Ok(()); }
            }
            result = requests.join_next(), if !requests.is_empty() => {
                if let Some(result) = result { result.map_err(|error| error.to_string())??; }
            }
            event = events.recv() => {
                let event = match event {
                    Ok(event) => event,
                    Err(broadcast::error::RecvError::Closed) => return Ok(()),
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        return Err("Browser CDP event buffer overflow".into());
                    }
                };
                let main = event.session_id.as_deref() == Some(session);
                if !main && !event.session_id.as_ref().is_some_and(|sid| attached.contains(sid))
                    && !(event.method == "Target.detachedFromTarget" && event.params["sessionId"].as_str()
                        .is_some_and(|sid| sid == session || attached.contains(sid)))
                {
                    continue;
                }
                if let PageEvents::Activity { capture_console, .. } = observer {
                    let mut diagnostics = state.diagnostics();
                    if !state.private.load(Ordering::Acquire) && state.retain_diagnostics.load(Ordering::Acquire) {
                        diagnostics.record(&event, main, *capture_console);
                    }
                }
                match event.method.as_str() {
                    "Fetch.requestPaused" => {
                        let main_document = main
                            && event.params["resourceType"] == "Document"
                            && event.params["frameId"].as_str() == Some(state.main_frame.as_str());
                        if main_document {
                            state.saw_document.store(true, Ordering::Release);
                        }
                        let scope = state.active_scope();
                        if requests.len() >= MAX_PENDING_REQUESTS {
                            deny_document(scope.as_deref(), main_document, PluginError::internal("Too many pending browser requests"));
                            decide_request(client, &event, false).await?;
                            continue;
                        }
                        let client = client.clone();
                        let slots = slots.clone();
                        requests.spawn(async move {
                            let _slot = slots.acquire_owned().await.map_err(|error| error.to_string())?;
                            authorize_request(&client, &event, scope, main_document).await
                        });
                    }
                    "Target.attachedToTarget" if event.params["targetInfo"]["type"] == "iframe" => {
                        let Some(sid) = event.params["sessionId"].as_str() else { continue; };
                        let Some(frame) = event.params["targetInfo"]["targetId"].as_str() else { continue; };
                        if attached.len() >= 128 { return Err("Browser attached frame budget exceeded".into()); }
                        if let Err(error) = prepare_page(client, sid, observer.retains_diagnostics(), disposable).await {
                            if is_session_detached_error(&error) { continue; }
                            return Err(error);
                        }
                        attached.insert(sid.to_owned());
                        state.frame_sessions.write().await.insert(frame.to_owned(), sid.to_owned());
                        client.send_command_no_wait("Runtime.runIfWaitingForDebugger", None, Some(sid)).await?;
                    }
                    "Target.attachedToTarget" if disposable => {
                        // Worker targets stay paused for the lifetime of the context.
                        if event.params["waitingForDebugger"] != true {
                            return Err("A rendered worker started before policy installation".into());
                        }
                    }
                    "Target.detachedFromTarget" => {
                        let detached = event.params["sessionId"].as_str();
                        if detached == Some(session) { return Ok(()); }
                        if let Some(detached) = detached { attached.remove(detached); }
                        state.frame_sessions.write().await.retain(|_, sid| Some(sid.as_str()) != detached);
                        state.frame_contexts.write().await.retain(|_, frame| Some(frame.session.as_str()) != detached);
                    }
                    "Runtime.executionContextCreated" => {
                        let context = &event.params["context"];
                        if context.pointer("/auxData/isDefault") == Some(&Value::Bool(true))
                            && let (Some(frame), Some(session), Some(unique), Some(id)) = (
                                context.pointer("/auxData/frameId").and_then(Value::as_str),
                                event.session_id.as_deref(), context["uniqueId"].as_str(), context["id"].as_i64(),
                            )
                        {
                            let mut contexts = state.frame_contexts.write().await;
                            if contexts.len() >= 256 && !contexts.contains_key(frame) {
                                return Err("Browser frame context budget exceeded".into());
                            }
                            contexts.insert(frame.to_owned(), FrameContext {
                                session: session.to_owned(), unique_id: unique.to_owned(), id,
                            });
                        }
                    }
                    "Runtime.executionContextDestroyed" => {
                        let id = event.params["executionContextId"].as_i64();
                        let unique = event.params["executionContextUniqueId"].as_str();
                        state.frame_contexts.write().await.retain(|_, frame| {
                            Some(frame.session.as_str()) != event.session_id.as_deref()
                                || unique.map_or(Some(frame.id) != id, |unique| frame.unique_id != unique)
                        });
                    }
                    "Runtime.executionContextsCleared" => {
                        state.frame_contexts.write().await.retain(|_, frame| {
                            Some(frame.session.as_str()) != event.session_id.as_deref()
                        });
                    }
                    "Page.windowOpen" => {
                        if matches!(observer, PageEvents::Activity { allow_popups: true, .. })
                            && event.params["userGesture"] == true
                            && let Some(scope) = state.active_scope()
                        {
                            let mut announcements = state.popup_announcements.lock().unwrap_or_else(|error| error.into_inner());
                            let mut popups = scope.popups();
                            if popups.announced < 8 {
                                if announcements.len() == 16 { announcements.pop_front(); }
                                announcements.push_back(scope.clone());
                                popups.announced += 1;
                                scope.popup_changed.notify_one();
                            }
                        }
                    }
                    "Page.javascriptDialogOpening" if main => {
                        let dialog = agena_plugin_sdk::browser::BrowserDialog {
                            kind: event.params["type"].as_str().unwrap_or_default().to_owned(),
                            message: agena_domain::text::truncate_utf8_prefix(event.params["message"].as_str().unwrap_or_default(), 1024).text.to_owned(),
                        };
                        *state.dialog.lock().unwrap_or_else(|error| error.into_inner()) = Some(dialog);
                    }
                    "Page.javascriptDialogClosed" if main => {
                        state.dialog.lock().unwrap_or_else(|error| error.into_inner()).take();
                    }
                    _ => {
                        if main && ((event.method == "Page.frameNavigated" && event.params.pointer("/frame/parentId").is_none())
                            || event.method == "Page.navigatedWithinDocument"
                        ) {
                            state.document_revision.fetch_add(1, Ordering::Release);
                        }
                        observer.forward(event, main, state.private.load(Ordering::Acquire))?;
                    }
                }
            }
        }
    }
}

async fn authorize_request(
    client: &CdpClient,
    event: &CdpEvent,
    scope: Option<Arc<RequestScope>>,
    main_document: bool,
) -> Result<(), String> {
    let Some(scope) = scope else {
        return decide_request(client, event, false).await;
    };
    let url = event
        .params
        .pointer("/request/url")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let document = event.params["resourceType"] == "Document";
    let check = async {
        match &scope.authority {
            RequestAuthority::Agent { context, policy } => {
                host_api::run_in_isolated_host_callback_context(
                    context.clone(),
                    permission_wait::timeout(COMMAND_TIMEOUT, policy(url, document)),
                )
                .await
            }
            RequestAuthority::Human(policy) => {
                permission_wait::timeout(COMMAND_TIMEOUT, policy(url, document)).await
            }
        }
    };
    let result = tokio::select! {
        biased;
        _ = scope.expired() => return decide_request(client, event, false).await,
        result = check => result.unwrap_or_else(|_| Err(PluginError::from_kind(PluginErrorKind::Timeout, "Browser request authorization timed out"))),
    };
    if let Err(error) = result {
        deny_document(Some(&scope), main_document, error);
        return decide_request(client, event, false).await;
    }
    if !scope.is_active() {
        return decide_request(client, event, false).await;
    }
    // Keep expiry in the send path as well. The CDP connection may be
    // waiting for its write lock after the permission check has completed.
    tokio::select! {
        biased;
        _ = scope.expired() => decide_request(client, event, false).await,
        result = decide_request(client, event, true) => result,
    }
}

fn deny_document(scope: Option<&RequestScope>, main_document: bool, error: PluginError) {
    if let Some(scope) = scope.filter(|_| main_document) {
        scope
            .denied_document
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get_or_insert(error);
    }
}

async fn decide_request(client: &CdpClient, event: &CdpEvent, allowed: bool) -> Result<(), String> {
    let id = event.params["requestId"]
        .as_str()
        .ok_or("Browser request has no identity")?;
    let (method, params) = if allowed {
        ("Fetch.continueRequest", json!({"requestId": id}))
    } else {
        (
            "Fetch.failRequest",
            json!({"requestId": id, "errorReason": "BlockedByClient"}),
        )
    };
    match client
        .send_command(method, Some(params), event.session_id.as_deref())
        .await
    {
        Ok(_) => Ok(()),
        // Chrome can cancel a request or detach its frame during a host approval.
        Err(error)
            if is_session_detached_error(&error) || error.contains("Invalid InterceptionId") =>
        {
            Ok(())
        }
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::{accept_async, tungstenite::Message};

    async fn next_decision(decisions: &mut mpsc::Receiver<String>) -> Option<String> {
        tokio::time::timeout(Duration::from_secs(5), decisions.recv())
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn browser_requests_use_only_the_active_tool_authority() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!(
            "ws://{}/devtools/browser/test",
            listener.local_addr().unwrap()
        );
        let (emit, mut pending_events) = mpsc::channel::<Value>(1);
        let (observe, mut decisions) = mpsc::channel(1);
        let root_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let root_endpoint = format!(
            "ws://{}/devtools/browser/test",
            root_listener.local_addr().unwrap()
        );
        let root_server = tokio::spawn(async move {
            let (socket, _) = root_listener.accept().await.unwrap();
            let _socket = accept_async(socket).await.unwrap();
            std::future::pending::<()>().await;
        });
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let mut socket = accept_async(socket).await.unwrap();
            loop {
                tokio::select! {
                    event = pending_events.recv() => {
                        let Some(event) = event else { break };
                        socket.send(Message::Text(event.to_string().into())).await.unwrap();
                    }
                    incoming = socket.next() => {
                        let Some(Ok(Message::Text(message))) = incoming else { break };
                        let command: Value = serde_json::from_str(&message).unwrap();
                        let method = command["method"].as_str().unwrap();
                        let result = if method == "Target.attachToTarget" {
                            let attached = json!({
                                "method": "Target.attachedToTarget",
                                "params": {"sessionId": "page", "targetInfo": {"type": "page", "targetId": "target"}},
                            });
                            socket.send(Message::Text(attached.to_string().into())).await.unwrap();
                            json!({"sessionId": "page"})
                        } else {
                            json!({})
                        };
                        let reply = json!({"id": command["id"], "result": result});
                        socket.send(Message::Text(reply.to_string().into())).await.unwrap();
                        if matches!(method, "Fetch.continueRequest" | "Fetch.failRequest") {
                            observe.send(method.to_owned()).await.unwrap();
                        }
                    }
                }
            }
        });
        let calls = Arc::new(SyncMutex::new(Vec::new()));
        let policy: BrowserRequestPolicy = Arc::new({
            let calls = calls.clone();
            move |url, _| {
                let calls = calls.clone();
                Box::pin(async move {
                    let current = host_api::current_host_callback_context().unwrap();
                    calls.lock().unwrap().push(current.call_id.unwrap());
                    if url.ends_with("/deny") {
                        return Err(PluginError::from_kind(
                            PluginErrorKind::UserDeclined,
                            "test decline",
                        ));
                    }
                    Ok(())
                })
            }
        });
        let (events, _receiver) = mpsc::channel(1);
        let root = BrowserDriver::connect_root(&root_endpoint, None)
            .await
            .unwrap();
        let page = root
            .connect_page(
                &endpoint,
                "target",
                "context",
                PageEvents::Activity {
                    sender: events,
                    capture_console: false,
                    allow_popups: false,
                    context_failure: PageContextFailure {
                        revoke: CancellationToken::new(),
                        on_disposed: Box::new(|| {}),
                    },
                },
            )
            .await
            .unwrap();
        let pause = |suffix: &str, frame: &str| {
            json!({
                "method": "Fetch.requestPaused", "sessionId": "page",
                "params": {"requestId": suffix, "frameId": frame, "resourceType": "Document", "request": {"url": format!("https://example.test/{suffix}")}},
            })
        };
        emit.send(pause("between-calls", "target")).await.unwrap();
        assert_eq!(
            next_decision(&mut decisions).await.as_deref(),
            Some("Fetch.failRequest")
        );
        assert!(calls.lock().unwrap().is_empty());
        for (id, suffix, frame, expected) in [
            (41, "deny", "target", "Fetch.failRequest"),
            (42, "deny", "child", "Fetch.failRequest"),
            (43, "allow", "target", "Fetch.continueRequest"),
        ] {
            host_api::run_in_isolated_host_callback_context(
                host_api::HostCallbackContext {
                    session_id: Some(31),
                    call_id: Some(id),
                    ..Default::default()
                },
                async {
                    let _authorization = page.authorize(policy.clone()).unwrap();
                    emit.send(pause(suffix, frame)).await.unwrap();
                    assert_eq!(
                        next_decision(&mut decisions).await.as_deref(),
                        Some(expected)
                    );
                    let reply = page.command("Page.getNavigationHistory", json!({})).await;
                    if suffix == "deny" && frame == "target" {
                        assert_eq!(reply.unwrap_err().kind, PluginErrorKind::UserDeclined);
                    } else {
                        reply.unwrap();
                    }
                },
            )
            .await;
        }
        assert_eq!(*calls.lock().unwrap(), [41, 42, 43]);
        drop(page);
        server.abort();
        root_server.abort();
    }
}
