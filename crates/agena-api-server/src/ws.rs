//! WebSocket transport implementing the `agena_api::ws` duplex protocol.
//!
//! One connection = one writer task + one reader task. Subscriptions are
//! managed by a `SubscriptionRegistry`: each subscribe spawns a forwarder
//! task that pulls from the bus and pushes serialized notifications onto a
//! shared `mpsc` channel feeding the writer.

use std::collections::HashMap;
use std::sync::Arc;

use agena_api::{
    PROTOCOL_VERSION,
    error::ApiError,
    notifications::Notification,
    subscribe::SubscriptionId,
    ws::{ClientMessage, ServerMessage},
};
use axum::{
    extract::{State, WebSocketUpgrade, ws::Message, ws::WebSocket},
    response::Response,
};
use futures_util::{SinkExt, StreamExt};
use tokio::sync::{Mutex, mpsc};

use crate::dispatch;
use crate::{
    error::ServerError,
    live::{self, LiveItem},
    state::AppState,
};

/// Axum handler upgrading `GET /api/v1/ws` connections into the duplex WebSocket protocol.
pub async fn handler(ws: WebSocketUpgrade, State(state): State<AppState>) -> Response {
    ws.on_upgrade(move |socket| run(socket, state))
}

async fn queue_server_message(
    tx: &mpsc::Sender<ServerMessage>,
    message: ServerMessage,
    context: &'static str,
) -> bool {
    match tx.send(message).await {
        Ok(()) => true,
        Err(error) => {
            tracing::debug!(
                operation = context,
                diagnostic = %error,
                "WebSocket server message could not be queued because the connection closed"
            );
            false
        }
    }
}

async fn run(socket: WebSocket, state: AppState) {
    let (sink, mut stream) = socket.split();
    let (tx, mut rx) = mpsc::channel::<ServerMessage>(256);

    // Greet the client with the protocol version.
    if tx
        .send(ServerMessage::Hello {
            protocol_version: PROTOCOL_VERSION,
        })
        .await
        .is_err()
    {
        tracing::debug!("WebSocket closed before the protocol greeting could be queued");
        return;
    }

    let mut writer = tokio::spawn(async move {
        let mut sink = sink;
        while let Some(msg) = rx.recv().await {
            let payload = match crate::json_codec::encode(msg).await {
                Ok(p) => p,
                Err(err) => {
                    tracing::error!(
                        diagnostic = %agena_failure::diagnostic::format_error_chain(&err),
                        "failed to serialize a WebSocket server message"
                    );
                    continue;
                }
            };
            if let Err(error) = sink.send(Message::Text(payload.into())).await {
                tracing::debug!(
                    diagnostic = %agena_failure::diagnostic::format_error_chain(&error),
                    "WebSocket writer stopped after the peer disconnected"
                );
                return;
            }
        }
    });
    let _writer_owner = agena_async::AbortOnDrop::new(&writer);

    let registry = SubscriptionRegistry::default();
    let registry = Arc::new(Mutex::new(registry));

    while let Some(message) = stream.next().await {
        tokio::task::consume_budget().await;
        let Ok(message) = message else { break };
        match message {
            Message::Text(text) => {
                let parsed = crate::json_codec::decode::<ClientMessage>(text).await;
                match parsed {
                    Ok(client_msg) => {
                        handle_client_message(
                            client_msg,
                            state.clone(),
                            tx.clone(),
                            Arc::clone(&registry),
                        )
                        .await;
                    }
                    Err(err) => {
                        let error = ApiError::protocol(format!("invalid frame: {err}"));
                        tracing::warn!(failure_id = %error.problem.id, diagnostic = %err, "invalid WebSocket protocol frame");
                        queue_server_message(
                            &tx,
                            ServerMessage::Error { id: None, error },
                            "deliver an invalid-frame protocol error",
                        )
                        .await;
                    }
                }
            }
            Message::Binary(_) => {
                queue_server_message(
                    &tx,
                    ServerMessage::Error {
                        id: None,
                        error: ApiError::protocol("binary frames are not supported"),
                    },
                    "deliver a binary-frame protocol error",
                )
                .await;
            }
            Message::Ping(_) | Message::Pong(_) => {}
            Message::Close(_) => break,
        }
    }

    // Drain subscriptions on close.
    let mut guard = registry.lock().await;
    for (_, handle) in guard.0.drain() {
        handle.abort();
    }
    drop(guard);
    drop(tx);
    match tokio::time::timeout(std::time::Duration::from_secs(1), &mut writer).await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => tracing::error!(
            diagnostic = %agena_failure::diagnostic::format_error_chain(&error),
            "WebSocket writer task failed"
        ),
        Err(timeout_error) => {
            tracing::warn!(
                diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                    "WebSocket writer did not stop within the 1-second shutdown window",
                    &timeout_error,
                ),
                "aborting WebSocket writer after shutdown timeout"
            );
            writer.abort();
            if let Err(error) = writer.await
                && !error.is_cancelled()
            {
                tracing::error!(
                    diagnostic = %agena_failure::diagnostic::format_error_chain(&error),
                    "WebSocket writer task failed while being aborted after its shutdown timeout"
                );
            }
        }
    }
}

#[derive(Default)]
struct SubscriptionRegistry(HashMap<SubscriptionId, tokio::task::JoinHandle<()>>);

impl Drop for SubscriptionRegistry {
    fn drop(&mut self) {
        for task in self.0.values() {
            task.abort();
        }
    }
}

async fn handle_client_message(
    msg: ClientMessage,
    state: AppState,
    tx: mpsc::Sender<ServerMessage>,
    registry: Arc<Mutex<SubscriptionRegistry>>,
) {
    match msg {
        ClientMessage::Command { id, command } => {
            match dispatch::dispatch_command(&state, command).await {
                Ok(result) => {
                    queue_server_message(
                        &tx,
                        ServerMessage::CommandResult { id, result },
                        "deliver a command result",
                    )
                    .await;
                }
                Err(err) => {
                    queue_server_message(
                        &tx,
                        ServerMessage::Error {
                            id: Some(id),
                            error: ServerError::from(err).into_api(),
                        },
                        "deliver a command failure",
                    )
                    .await;
                }
            }
        }
        ClientMessage::Query { id, query } => match dispatch::dispatch_query(&state, query).await {
            Ok(result) => {
                queue_server_message(
                    &tx,
                    ServerMessage::QueryResult { id, result },
                    "deliver a query result",
                )
                .await;
            }
            Err(err) => {
                queue_server_message(
                    &tx,
                    ServerMessage::Error {
                        id: Some(id),
                        error: ServerError::from(err).into_api(),
                    },
                    "deliver a query failure",
                )
                .await;
            }
        },
        ClientMessage::Subscribe { id, request } => {
            let subscription = match live::subscribe(&state, request.scope.clone()) {
                Ok(subscription) => subscription,
                Err(err) => {
                    queue_server_message(
                        &tx,
                        ServerMessage::Error {
                            id: Some(id),
                            error: err.into_api(),
                        },
                        "deliver a subscription setup failure",
                    )
                    .await;
                    return;
                }
            };
            spawn_subscription(id, subscription, tx, registry).await;
        }
        ClientMessage::WatchContent { id, request } => {
            match live::spawn_content_delivery(&state, id.clone(), request, tx.clone()).await {
                Ok(handle) => {
                    if let Some(previous) = registry.lock().await.0.insert(id, handle) {
                        previous.abort();
                    }
                }
                Err(error) => {
                    queue_server_message(
                        &tx,
                        ServerMessage::Error {
                            id: Some(id),
                            error: error.into_api(),
                        },
                        "deliver a content subscription failure",
                    )
                    .await;
                }
            }
        }
        ClientMessage::Unsubscribe { id } => {
            let mut guard = registry.lock().await;
            if let Some(handle) = guard.0.remove(&id) {
                handle.abort();
            }
            drop(guard);
            queue_server_message(
                &tx,
                ServerMessage::Unsubscribed { id },
                "deliver an unsubscribe acknowledgement",
            )
            .await;
        }
        ClientMessage::Ping { nonce } => {
            queue_server_message(
                &tx,
                ServerMessage::Pong { nonce },
                "deliver a WebSocket pong",
            )
            .await;
        }
    }
}

async fn spawn_subscription(
    id: SubscriptionId,
    mut subscription: live::LiveSubscription,
    tx: mpsc::Sender<ServerMessage>,
    registry: Arc<Mutex<SubscriptionRegistry>>,
) {
    let id_for_task = id.clone();
    let tx_clone = tx.clone();
    let handle = tokio::spawn(async move {
        while let Some(item) = tokio::select! {
            _ = tx_clone.closed() => None,
            item = subscription.recv() => item,
        } {
            let revisions = subscription.revisions_for(&item);
            let notification = match item {
                LiveItem::SessionChanged(change) => Notification::SessionChanged {
                    subscription: id_for_task.clone(),
                    change: Box::new(change),
                    revisions,
                },
                LiveItem::RuntimeSignal(signal) => Notification::RuntimeSignal {
                    subscription: id_for_task.clone(),
                    signal: Box::new(signal),
                    revisions,
                },
                LiveItem::Lagged(skipped) => Notification::Lagged {
                    subscription: id_for_task.clone(),
                    skipped,
                },
            };
            if let Err(error) = tx_clone
                .send(ServerMessage::Notification(notification))
                .await
            {
                tracing::debug!(
                    subscription_id = %id_for_task,
                    diagnostic = %error,
                    "WebSocket subscription notification delivery stopped because the connection closed"
                );
                break;
            }
        }
    });

    let mut guard = registry.lock().await;
    if let Some(prev) = guard.0.insert(id.clone(), handle) {
        prev.abort();
    }
    drop(guard);
    queue_server_message(
        &tx,
        ServerMessage::Subscribed { id },
        "deliver a subscription acknowledgement",
    )
    .await;
}
