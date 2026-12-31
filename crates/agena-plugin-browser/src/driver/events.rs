use super::*;
use tokio::{sync::Semaphore, task::JoinSet};

const MAX_PENDING_REQUESTS: usize = 512;

/// Control-plane CDP events that must never be dropped by high-volume
/// diagnostic or screencast traffic on the lossy broadcast channel.
pub(super) const CRITICAL_PAGE_EVENTS: &[&str] = &[
    "Fetch.requestPaused",
    "Target.attachedToTarget",
    "Target.detachedFromTarget",
    "Runtime.executionContextCreated",
    "Runtime.executionContextDestroyed",
    "Runtime.executionContextsCleared",
    "Page.windowOpen",
    "Page.javascriptDialogOpening",
    "Page.javascriptDialogClosed",
    "Page.frameNavigated",
    "Page.navigatedWithinDocument",
];

fn is_transient_interception_error(error: &str) -> bool {
    is_session_detached_error(error)
        || error.contains("Invalid InterceptionId")
        || error.contains("Invalid parameters")
        || error.contains("Request is not paused")
        || error.contains("Not paused")
        || error.contains("Cannot find request")
        || error.contains("Request not found")
        || error.contains("No such request")
        || error.contains("No resource with given identifier")
        || error.contains("Fetch domain is not enabled")
        || error.contains("Target closed")
        || error.contains("No target with given id")
        || error.contains("Inspected target navigated or closed")
}

fn is_unsupported_cdp_method_error(error: &str) -> bool {
    error.contains("wasn't found") || error.contains("Method not found")
}

/// Disposable text-extraction renders (`agena.web`) do not need binary media
/// assets. Failing them locally avoids wasted bandwidth, byte-budget pressure,
/// and stalled network-idle waits without affecting interactive browser tabs.
fn skip_disposable_subresource(
    disposable: bool,
    main_document: bool,
    resource_type: Option<&str>,
) -> bool {
    disposable && !main_document && matches!(resource_type, Some("Image" | "Media" | "Font"))
}

pub(super) async fn prepare_page(
    client: &CdpClient,
    session: &str,
    diagnostics: bool,
    disposable: bool,
) -> Result<(), String> {
    install_page_policy(client, session, disposable).await?;
    enable_page_domains(client, session, diagnostics, disposable).await
}

pub(super) async fn enable_page_domains(
    client: &CdpClient,
    session: &str,
    diagnostics: bool,
    disposable: bool,
) -> Result<(), String> {
    let (total_bytes, resource_bytes) = if diagnostics {
        (4 * MAX_BODY_BYTES, MAX_BODY_BYTES)
    } else {
        (65_536, 16_384)
    };
    let mut commands = vec![
        (
            "Network.enable",
            json!({
                "maxTotalBufferSize": total_bytes, "maxResourceBufferSize": resource_bytes, "maxPostDataSize": 0,
            }),
            false,
        ),
        ("Page.enable", json!({}), false),
        ("Runtime.enable", json!({}), false),
    ];
    if disposable {
        commands.push((
            "Network.setBypassServiceWorker",
            json!({"bypass": true}),
            true,
        ));
        commands.push((
            "Network.setCacheDisabled",
            json!({"cacheDisabled": true}),
            true,
        ));
    }
    for (method, params, optional) in commands {
        if let Err(error) = client
            .send_command(method, Some(params), Some(session))
            .await
        {
            if optional && is_unsupported_cdp_method_error(&error) {
                tracing::debug!(session, method, %error, "ignoring unsupported optional CDP domain method");
                continue;
            }
            return Err(error);
        }
    }
    if diagnostics && let Err(error) = client.send_command("Log.enable", None, Some(session)).await
    {
        if !is_unsupported_cdp_method_error(&error) {
            return Err(error);
        }
        tracing::debug!(session, %error, "ignoring unsupported Log.enable on frame");
    }
    apply_clean_user_agent(client, session).await;
    if !disposable {
        let _ = client
            .send_command(
                "Browser.setPermission",
                Some(json!({
                    "permission": {"name": "notifications"},
                    "setting": "prompt",
                })),
                None,
            )
            .await;
    }
    Ok(())
}

fn build_clean_user_agent_override(raw_ua: &str) -> Option<Value> {
    if !raw_ua.contains("HeadlessChrome/") {
        return None;
    }
    let clean_ua = raw_ua.replace("HeadlessChrome/", "Chrome/");
    let full_version = clean_ua
        .split("Chrome/")
        .nth(1)
        .and_then(|rest| rest.split_whitespace().next())
        .filter(|v| !v.is_empty())?;
    let major = full_version.split('.').next().filter(|v| !v.is_empty())?;
    let (platform, platform_version) = if cfg!(target_os = "macos") {
        ("macOS", "15.0.0")
    } else if cfg!(target_os = "windows") {
        ("Windows", "10.0.0")
    } else {
        ("Linux", "6.8.0")
    };
    let architecture = if cfg!(target_arch = "aarch64") {
        "arm"
    } else {
        "x86"
    };
    Some(json!({
        "userAgent": clean_ua,
        "userAgentMetadata": {
            "brands": [
                {"brand": "Not(A:Brand", "version": "99"},
                {"brand": "Google Chrome", "version": major},
                {"brand": "Chromium", "version": major}
            ],
            "fullVersionList": [
                {"brand": "Not(A:Brand", "version": "99.0.0.0"},
                {"brand": "Google Chrome", "version": full_version},
                {"brand": "Chromium", "version": full_version}
            ],
            "fullVersion": full_version,
            "platform": platform,
            "platformVersion": platform_version,
            "architecture": architecture,
            "model": "",
            "mobile": false,
            "bitness": "64",
            "wow64": false
        }
    }))
}

async fn apply_clean_user_agent(client: &CdpClient, session: &str) {
    let Ok(version) = client.send_command("Browser.getVersion", None, None).await else {
        return;
    };
    let Some(raw_ua) = version["userAgent"].as_str() else {
        return;
    };
    let Some(params) = build_clean_user_agent_override(raw_ua) else {
        return;
    };
    if let Err(error) = client
        .send_command("Emulation.setUserAgentOverride", Some(params), Some(session))
        .await
        && !is_unsupported_cdp_method_error(&error)
    {
        tracing::debug!(session, %error, "failed applying clean user agent override");
    }
}

pub(super) async fn install_page_policy(
    client: &CdpClient,
    session: &str,
    disposable: bool,
) -> Result<(), String> {
    let filter = if disposable {
        json!([{"type": "iframe"}, {"type": "worker"}, {"type": "shared_worker"}, {"type": "service_worker"}, {"exclude": true}])
    } else {
        json!([{"type": "iframe"}, {"type": "worker"}, {"type": "shared_worker"}, {"exclude": true}])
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
        // Fetch does not cover all browser networking; block these APIs before
        // author scripts run inside disposable text-extraction contexts.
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
    mut control_events: mpsc::UnboundedReceiver<CdpEvent>,
    mut diag_events: broadcast::Receiver<CdpEvent>,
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
                if let Some(result) = result {
                    match result {
                        Ok(Ok(())) => {}
                        Ok(Err(error)) => {
                            if disposable || !client.is_connected() {
                                return Err(error);
                            }
                            tracing::warn!(%error, "browser request interception task failed; keeping tab alive");
                        }
                        Err(error) => {
                            if disposable || !client.is_connected() {
                                return Err(error.to_string());
                            }
                            tracing::warn!(%error, "browser request interception task panicked; keeping tab alive");
                        }
                    }
                }
            }
            diag = diag_events.recv() => {
                let event = match diag {
                    Ok(event) => event,
                    Err(broadcast::error::RecvError::Closed) => return Ok(()),
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        if disposable {
                            return Err("Browser CDP event buffer overflow".into());
                        }
                        tracing::debug!(skipped, "browser diagnostic CDP event buffer lagged; dropping diagnostics");
                        continue;
                    }
                };
                if CRITICAL_PAGE_EVENTS.contains(&event.method.as_str()) {
                    continue;
                }
                let main = event.session_id.as_deref() == Some(session);
                if !main && !event.session_id.as_ref().is_some_and(|sid| attached.contains(sid)) {
                    continue;
                }
                if let PageEvents::Activity { capture_console, .. } = observer {
                    let mut diagnostics = state.diagnostics();
                    if !state.private.load(Ordering::Acquire) && state.retain_diagnostics.load(Ordering::Acquire) {
                        diagnostics.record(&event, main, *capture_console);
                    }
                }
                observer.forward(event, main, state.private.load(Ordering::Acquire))?;
            }
            event = control_events.recv() => {
                let Some(event) = event else { return Ok(()); };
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
                        if skip_disposable_subresource(
                            disposable,
                            main_document,
                            event.params["resourceType"].as_str(),
                        ) {
                            decide_request(client, &event, false).await?;
                            continue;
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
                        if attached.len() >= 128 {
                            if disposable {
                                return Err("Browser attached frame budget exceeded".into());
                            }
                            tracing::warn!(session = sid, frame, "browser attached frame budget exceeded; resuming child iframe without attaching");
                            let _ = client.send_command_no_wait("Runtime.runIfWaitingForDebugger", None, Some(sid)).await;
                            continue;
                        }
                        match tokio::time::timeout(
                            Duration::from_secs(5),
                            prepare_page(client, sid, observer.retains_diagnostics(), disposable),
                        )
                        .await
                        {
                            Ok(Ok(())) => {}
                            Ok(Err(error)) if is_transient_interception_error(&error) => continue,
                            Ok(Err(error)) => {
                                if disposable || !client.is_connected() {
                                    return Err(error);
                                }
                                tracing::warn!(session = sid, frame, %error, "failed preparing child iframe; resuming child without killing tab");
                                let _ = client.send_command_no_wait("Runtime.runIfWaitingForDebugger", None, Some(sid)).await;
                                continue;
                            }
                            Err(_) => {
                                tracing::warn!(session = sid, frame, "timed out preparing child iframe; resuming child");
                                let _ = client.send_command_no_wait("Runtime.runIfWaitingForDebugger", None, Some(sid)).await;
                                continue;
                            }
                        }
                        attached.insert(sid.to_owned());
                        state.frame_sessions.write().await.insert(frame.to_owned(), sid.to_owned());
                        if let Err(error) = client.send_command_no_wait("Runtime.runIfWaitingForDebugger", None, Some(sid)).await {
                            if is_transient_interception_error(&error) || (!disposable && client.is_connected()) {
                                if !is_transient_interception_error(&error) {
                                    tracing::warn!(session = sid, frame, %error, "failed resuming child iframe; keeping tab alive");
                                }
                                attached.remove(sid);
                                state.frame_sessions.write().await.remove(frame);
                                continue;
                            }
                            return Err(error);
                        }
                    }
                    "Target.attachedToTarget" if disposable => {
                        // Worker targets stay paused for the lifetime of the context.
                        if event.params["waitingForDebugger"] != true {
                            return Err("A rendered worker started before policy installation".into());
                        }
                    }
                    "Target.attachedToTarget"
                        if matches!(
                            event.params["targetInfo"]["type"].as_str(),
                            Some("worker" | "shared_worker")
                        ) =>
                    {
                        let Some(sid) = event.params["sessionId"].as_str() else {
                            continue;
                        };
                        if attached.len() >= 128 {
                            tracing::warn!(session = sid, "browser attached worker budget exceeded; resuming worker without attaching");
                            let _ = client
                                .send_command_no_wait("Runtime.runIfWaitingForDebugger", None, Some(sid))
                                .await;
                            continue;
                        }
                        match tokio::time::timeout(
                            Duration::from_secs(5),
                            client.send_command(
                                "Fetch.enable",
                                Some(json!({"patterns": [{"urlPattern": "*", "requestStage": "Request"}]})),
                                Some(sid),
                            ),
                        )
                        .await
                        {
                            Ok(Ok(_)) => {}
                            Ok(Err(error)) if is_transient_interception_error(&error) => continue,
                            Ok(Err(error)) if is_unsupported_cdp_method_error(&error) => {
                                // Dedicated Web Workers in Chrome do not expose the Fetch domain;
                                // their requests are already governed by parent frame interception
                                // and MXC network policy. Resume the worker instead of killing the tab.
                                tracing::debug!(
                                    session = sid,
                                    %error,
                                    "worker target does not support Fetch.enable; resuming worker"
                                );
                            }
                            Ok(Err(error)) => {
                                if !client.is_connected() {
                                    return Err(error);
                                }
                                tracing::warn!(
                                    session = sid,
                                    %error,
                                    "failed enabling Fetch on worker; resuming worker without killing tab"
                                );
                            }
                            Err(_) => {
                                tracing::warn!(session = sid, "timed out enabling Fetch on worker; resuming worker");
                                let _ = client
                                    .send_command_no_wait("Runtime.runIfWaitingForDebugger", None, Some(sid))
                                    .await;
                                continue;
                            }
                        }
                        attached.insert(sid.to_owned());
                        if let Err(error) = client
                            .send_command_no_wait("Runtime.runIfWaitingForDebugger", None, Some(sid))
                            .await
                        {
                            if is_transient_interception_error(&error)
                                || is_unsupported_cdp_method_error(&error)
                                || client.is_connected()
                            {
                                if !is_transient_interception_error(&error)
                                    && !is_unsupported_cdp_method_error(&error)
                                {
                                    tracing::warn!(session = sid, %error, "failed resuming worker; keeping tab alive");
                                }
                                attached.remove(sid);
                                continue;
                            }
                            return Err(error);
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
                            if contexts.len() >= 256
                                && !contexts.contains_key(frame)
                                && let Some(evict_key) = contexts
                                    .keys()
                                    .find(|key| key.as_str() != state.main_frame.as_str())
                                    .cloned()
                            {
                                contexts.remove(&evict_key);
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
                            && let Some(scope) = state.active_scope()
                            && (event.params["userGesture"] == true
                                || matches!(scope.authority, RequestAuthority::Human(_)))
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
        // Chrome can cancel a request, navigate, or detach its frame during a host approval,
        // replying with protocol errors like "Invalid InterceptionId", "Invalid state for
        // continueInterceptedRequest", or "Session ... detached". As long as the CDP socket
        // is still connected, a protocol rejection on a single stale Fetch request must never
        // tear down the entire tab.
        Err(error)
            if is_transient_interception_error(&error)
                || (client.is_connected() && error.starts_with("CDP error (Fetch.")) =>
        {
            tracing::debug!(method, %error, "ignoring stale Fetch interception decision error");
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

    async fn mock_cdp() -> (
        String,
        mpsc::Sender<Value>,
        mpsc::Receiver<String>,
        tokio::task::JoinHandle<()>,
    ) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!(
            "ws://{}/devtools/browser/test",
            listener.local_addr().unwrap()
        );
        let (emit, mut pending_events) = mpsc::channel::<Value>(1024);
        let (observe, decisions) = mpsc::channel(16);
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let mut socket = accept_async(socket).await.unwrap();
            loop {
                tokio::select! {
                    event = pending_events.recv() => {
                        let Some(event) = event else { break };
                        let _ = socket.send(Message::Text(event.to_string().into())).await;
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
                            let _ = socket.send(Message::Text(attached.to_string().into())).await;
                            json!({"sessionId": "page"})
                        } else {
                            json!({})
                        };
                        let reply = json!({"id": command["id"], "result": result});
                        let _ = socket.send(Message::Text(reply.to_string().into())).await;
                        if matches!(method, "Fetch.continueRequest" | "Fetch.failRequest") {
                            let _ = observe.send(method.to_owned()).await;
                        }
                    }
                }
            }
        });
        (endpoint, emit, decisions, server)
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
                Some("context"),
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

    #[test]
    fn worker_unsupported_fetch_and_transient_errors_are_classified() {
        assert!(is_unsupported_cdp_method_error(
            "CDP error (Fetch.enable): 'Fetch.enable' wasn't found"
        ));
        assert!(is_unsupported_cdp_method_error(
            "CDP error (Fetch.enable): Method not found"
        ));
        assert!(!is_unsupported_cdp_method_error(
            "CDP error (Fetch.enable): internal error"
        ));
        assert!(is_transient_interception_error(
            "CDP error (Fetch.continueRequest): Invalid InterceptionId."
        ));
        assert!(is_transient_interception_error(
            "CDP error (Fetch.continueRequest): Request is not paused"
        ));
        assert!(is_transient_interception_error(
            "CDP error (Runtime.runIfWaitingForDebugger): Target closed"
        ));
        assert!(!is_transient_interception_error(
            "Browser CDP event buffer overflow"
        ));
    }

    #[test]
    fn disposable_renders_block_only_non_text_media_subresources() {
        assert!(skip_disposable_subresource(true, false, Some("Image")));
        assert!(skip_disposable_subresource(true, false, Some("Media")));
        assert!(skip_disposable_subresource(true, false, Some("Font")));
        assert!(!skip_disposable_subresource(true, false, Some("Script")));
        assert!(!skip_disposable_subresource(true, false, Some("XHR")));
        assert!(!skip_disposable_subresource(true, false, Some("Fetch")));
        assert!(!skip_disposable_subresource(true, true, Some("Document")));
        assert!(!skip_disposable_subresource(false, false, Some("Image")));
    }

    #[tokio::test]
    async fn diagnostic_broadcast_lag_does_not_close_activity_tab_or_drop_control_events() {
        let (endpoint, emit, mut decisions, server) = mock_cdp().await;
        let (root_endpoint, _root_emit, _root_decisions, root_server) = mock_cdp().await;
        let policy: BrowserRequestPolicy = Arc::new(|_, _| Box::pin(async { Ok(()) }));
        let (events, _receiver) = mpsc::channel(1);
        let root = BrowserDriver::connect_root(&root_endpoint, None)
            .await
            .unwrap();
        let page = root
            .connect_page(
                &endpoint,
                "target",
                Some("context"),
                PageEvents::Activity {
                    sender: events,
                    capture_console: false,
                    allow_popups: true,
                    context_failure: PageContextFailure {
                        revoke: CancellationToken::new(),
                        on_disposed: Box::new(|| {}),
                    },
                },
            )
            .await
            .unwrap();
        let _auth = page.authorize_human(policy).unwrap();

        // Flood more than the lossy broadcast channel capacity (512) with screencast frames.
        for i in 0..700 {
            emit.send(json!({
                "method": "Page.screencastFrame",
                "sessionId": "page",
                "params": { "sessionId": i, "data": "" }
            }))
            .await
            .unwrap();
        }
        emit.send(json!({
            "method": "Fetch.requestPaused",
            "sessionId": "page",
            "params": {
                "requestId": "after-flood",
                "frameId": "target",
                "resourceType": "Document",
                "request": { "url": "https://example.test/ok" }
            }
        }))
        .await
        .unwrap();

        assert_eq!(
            next_decision(&mut decisions).await.as_deref(),
            Some("Fetch.continueRequest")
        );
        assert!(!page.is_closed());
        page.command("Page.getNavigationHistory", json!({}))
            .await
            .unwrap();

        drop(page);
        server.abort();
        root_server.abort();
    }

    #[tokio::test]
    async fn human_control_accepts_window_open_without_user_gesture() {
        let (endpoint, emit, _decisions, server) = mock_cdp().await;
        let (root_endpoint, _root_emit, _root_decisions, root_server) = mock_cdp().await;
        let policy: BrowserRequestPolicy = Arc::new(|_, _| Box::pin(async { Ok(()) }));
        let (events, _receiver) = mpsc::channel(1);
        let root = BrowserDriver::connect_root(&root_endpoint, None)
            .await
            .unwrap();
        let page = root
            .connect_page(
                &endpoint,
                "target",
                Some("context"),
                PageEvents::Activity {
                    sender: events,
                    capture_console: false,
                    allow_popups: true,
                    context_failure: PageContextFailure {
                        revoke: CancellationToken::new(),
                        on_disposed: Box::new(|| {}),
                    },
                },
            )
            .await
            .unwrap();
        let _auth = page.authorize_human(policy).unwrap();
        emit.send(json!({
            "method": "Page.windowOpen",
            "sessionId": "page",
            "params": {
                "url": "https://example.test/popup",
                "windowName": "_blank",
                "windowFeatures": [],
                "userGesture": false
            }
        }))
        .await
        .unwrap();

        tokio::time::timeout(Duration::from_secs(2), async {
            while !page.has_popup_announcement() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("human-controlled page should accept windowOpen without userGesture");

        drop(page);
        server.abort();
        root_server.abort();
    }

    #[tokio::test]
    async fn command_and_settle_keeps_human_authorization_alive_until_requests_settle() {
        // Invariant: a preview-mode navigation command (e.g. Page.navigateToHistoryEntry)
        // whose CDP reply arrives before Chrome emits Fetch.requestPaused must keep
        // BrowserAuthorization alive through settle_after_action so the document request
        // is continued rather than rejected with BlockedByClient.
        let (endpoint, emit, mut decisions, server) = mock_cdp().await;
        let (root_endpoint, _root_emit, _root_decisions, root_server) = mock_cdp().await;
        let policy: BrowserRequestPolicy = Arc::new(|_, _| Box::pin(async { Ok(()) }));
        let (events, _receiver) = mpsc::channel(16);
        let root = BrowserDriver::connect_root(&root_endpoint, None)
            .await
            .unwrap();
        let page = root
            .connect_page(
                &endpoint,
                "target",
                Some("context"),
                PageEvents::Activity {
                    sender: events,
                    capture_console: false,
                    allow_popups: true,
                    context_failure: PageContextFailure {
                        revoke: CancellationToken::new(),
                        on_disposed: Box::new(|| {}),
                    },
                },
            )
            .await
            .unwrap();

        let emit_delayed = emit.clone();
        let nav_events = tokio::spawn(async move {
            // Simulate Chrome emitting navigation requests slightly after the CDP command returns.
            tokio::time::sleep(Duration::from_millis(80)).await;
            emit_delayed
                .send(json!({
                    "method": "Network.requestWillBeSent",
                    "sessionId": "page",
                    "params": {
                        "requestId": "hist-doc",
                        "frameId": "target",
                        "type": "Document"
                    }
                }))
                .await
                .unwrap();
            emit_delayed
                .send(json!({
                    "method": "Fetch.requestPaused",
                    "sessionId": "page",
                    "params": {
                        "requestId": "hist-doc",
                        "frameId": "target",
                        "resourceType": "Document",
                        "request": { "url": "https://example.test/history-entry" }
                    }
                }))
                .await
                .unwrap();
            tokio::time::sleep(Duration::from_millis(80)).await;
            emit_delayed
                .send(json!({
                    "method": "Network.loadingFinished",
                    "sessionId": "page",
                    "params": { "requestId": "hist-doc" }
                }))
                .await
                .unwrap();
        });

        {
            let _auth = page.authorize_human(policy).unwrap();
            page.command_and_settle(
                "Page.navigateToHistoryEntry",
                json!({ "entryId": 1 }),
                Duration::from_secs(5),
            )
            .await
            .unwrap();
        }
        nav_events.await.unwrap();

        assert_eq!(
            next_decision(&mut decisions).await.as_deref(),
            Some("Fetch.continueRequest")
        );

        drop(page);
        server.abort();
        root_server.abort();
    }

    #[test]
    fn clean_user_agent_override_strips_headless_chrome() {
        let raw = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) HeadlessChrome/144.0.7559.132 Safari/537.36";
        let params = build_clean_user_agent_override(raw).expect("should build override");
        let ua = params["userAgent"].as_str().unwrap();
        assert!(!ua.contains("HeadlessChrome"));
        assert!(ua.contains("Chrome/144.0.7559.132"));
        assert_eq!(params["userAgentMetadata"]["fullVersion"], "144.0.7559.132");
        let brands = params["userAgentMetadata"]["brands"].as_array().unwrap();
        assert!(brands.iter().any(|b| b["brand"] == "Google Chrome" && b["version"] == "144"));
        assert!(!brands.iter().any(|b| b["brand"] == "HeadlessChrome"));
        assert!(build_clean_user_agent_override(ua).is_none());
    }

}
