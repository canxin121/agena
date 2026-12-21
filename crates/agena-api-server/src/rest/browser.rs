use agena_plugin_host::sdk::browser::{
    BrowserControlCommand, BrowserStreamClientMessage, BrowserStreamHandle,
    BrowserStreamServerEvent,
};
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::http::header::CACHE_CONTROL;
use axum::response::Response;
use futures_util::{SinkExt, StreamExt};

use super::{AppState, IntoResponse, Json, Path, ServerError, State};

/// HTTP handler listing managed browser tabs owned by a session.
pub async fn list_browser_tabs(
    State(state): State<AppState>,
    Path(session_id): Path<i64>,
) -> Result<Response, ServerError> {
    browser_command(&state, session_id, BrowserControlCommand::List).await
}

/// HTTP handler executing a control action on a session's managed browser.
pub async fn control_browser(
    State(state): State<AppState>,
    Path(session_id): Path<i64>,
    Json(command): Json<BrowserControlCommand>,
) -> Result<Response, ServerError> {
    browser_command(&state, session_id, command).await
}

/// HTTP handler listing all managed browser tabs across sessions.
pub async fn list_all_browsers(State(state): State<AppState>) -> Result<Response, ServerError> {
    global_browser_command(&state, BrowserControlCommand::ListAll).await
}

/// HTTP handler executing a control action on the global managed browser.
pub async fn control_global_browser(
    State(state): State<AppState>,
    Json(command): Json<BrowserControlCommand>,
) -> Result<Response, ServerError> {
    global_browser_command(&state, command).await
}

/// HTTP handler opening an SSE stream of global browser state updates.
pub async fn stream_global_browser(
    ws: WebSocketUpgrade,
    State(state): State<AppState>,
) -> Result<Response, ServerError> {
    let handle = state
        .runtime_control()
        .global_browser_stream()
        .await
        .map_err(|error| ServerError::from_failure(*error.failure))?;
    Ok(ws
        .protocols(["agena-browser-v1"])
        .on_upgrade(move |socket| run_browser_stream(socket, handle)))
}

/// HTTP handler opening an SSE stream of session-scoped browser state updates.
pub async fn stream_session_browser(
    ws: WebSocketUpgrade,
    State(state): State<AppState>,
    Path(session_id): Path<i64>,
) -> Result<Response, ServerError> {
    if session_id <= 0 {
        return Err(ServerError::bad_request(
            "A conversation session is required",
        ));
    }
    let handle = state
        .runtime_control()
        .browser_stream(session_id)
        .await
        .map_err(|error| ServerError::from_failure(*error.failure))?;
    Ok(ws
        .protocols(["agena-browser-v1"])
        .on_upgrade(move |socket| run_browser_stream(socket, handle)))
}

async fn run_browser_stream(socket: WebSocket, handle: BrowserStreamHandle) {
    let (mut sink, mut stream) = socket.split();
    let BrowserStreamHandle { tx, mut rx } = handle;
    let (writer_done_tx, mut writer_done_rx) = tokio::sync::oneshot::channel::<()>();

    let writer = tokio::spawn(async move {
        let mut ping = tokio::time::interval(std::time::Duration::from_secs(25));
        ping.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        ping.tick().await;
        loop {
            let msg = tokio::select! {
                _ = ping.tick() => Message::Ping(Vec::new().into()),
                event = rx.recv() => {
                    let Some(event) = event else {
                        break;
                    };
                    match event {
                        BrowserStreamServerEvent::Frame {
                            seq,
                            width,
                            height,
                            jpeg_bytes,
                        } => {
                            // Compact binary frame: 4B magic "AGFR" + 2B width + 2B height + 4B seq + raw JPEG bytes.
                            let mut buf = Vec::with_capacity(12 + jpeg_bytes.len());
                            buf.extend_from_slice(b"AGFR");
                            buf.extend_from_slice(&(width.min(u16::MAX as u32) as u16).to_be_bytes());
                            buf.extend_from_slice(&(height.min(u16::MAX as u32) as u16).to_be_bytes());
                            buf.extend_from_slice(&seq.to_be_bytes());
                            buf.extend_from_slice(&jpeg_bytes);
                            Message::Binary(buf.into())
                        }
                        BrowserStreamServerEvent::Meta {
                            page_id,
                            origin,
                            width,
                            height,
                            dialog,
                        } => {
                            let payload = serde_json::json!({
                                "kind": "meta",
                                "page_id": page_id,
                                "origin": origin,
                                "width": width,
                                "height": height,
                                "dialog": dialog,
                            });
                            Message::Text(payload.to_string().into())
                        }
                        BrowserStreamServerEvent::TabOpened {
                            page_id,
                            opener_page_id,
                            context_id,
                        } => {
                            let payload = serde_json::json!({
                                "kind": "tab_opened",
                                "page_id": page_id,
                                "opener_page_id": opener_page_id,
                                "context_id": context_id,
                            });
                            Message::Text(payload.to_string().into())
                        }
                        BrowserStreamServerEvent::Error { message } => {
                            let payload = serde_json::json!({
                                "kind": "error",
                                "message": message,
                            });
                            Message::Text(payload.to_string().into())
                        }
                        BrowserStreamServerEvent::Pong => {
                            Message::Text("{\"kind\":\"pong\"}".into())
                        }
                    }
                }
            };
            if sink.send(msg).await.is_err() {
                break;
            }
        }
        let _ = writer_done_tx.send(());
    });

    loop {
        tokio::select! {
            _ = &mut writer_done_rx => break,
            incoming = stream.next() => {
                let Some(Ok(message)) = incoming else {
                    break;
                };
                match message {
                    Message::Text(text) => {
                        if let Ok(cmd) = serde_json::from_str::<BrowserStreamClientMessage>(&text)
                            && tx.send(cmd).await.is_err()
                        {
                            break;
                        }
                    }
                    Message::Close(_) => break,
                    _ => {}
                }
            }
        }
    }

    drop(tx);
    writer.abort();
}

async fn global_browser_command(
    state: &AppState,
    command: BrowserControlCommand,
) -> Result<Response, ServerError> {
    let result = state
        .runtime_control()
        .global_browser_control(command)
        .await
        .map_err(|error| ServerError::from_failure(*error.failure))?;
    Ok(([(CACHE_CONTROL, "no-store")], Json(result)).into_response())
}

async fn browser_command(
    state: &AppState,
    session_id: i64,
    command: BrowserControlCommand,
) -> Result<Response, ServerError> {
    if session_id <= 0 {
        return Err(ServerError::bad_request(
            "A conversation session is required",
        ));
    }
    let result = state
        .runtime_control()
        .browser_control(session_id, command)
        .await
        .map_err(|error| ServerError::from_failure(*error.failure))?;
    Ok(([(CACHE_CONTROL, "no-store")], Json(result)).into_response())
}
