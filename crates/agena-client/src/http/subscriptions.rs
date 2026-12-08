//! Live SSE subscriptions, session attachment handles, and bounded read-cache state.

use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, atomic::Ordering},
    time::Instant,
};

use agena_api::{notifications::Notification, resource::SessionExecutionResource};
use futures_util::{StreamExt, TryStreamExt as _};
use portable_atomic::{AtomicBool, AtomicU64};
use tokio::{sync::mpsc, task::JoinHandle};
use tokio_sse_codec::{Frame as SseFrame, SseDecoder};
use tokio_util::{codec::FramedRead, io::StreamReader};

use super::{
    AgenaClient, MAX_ERROR_RESPONSE_BYTES, MAX_SSE_EVENT_BYTES, read_response_text_bounded,
};
use crate::error::ClientError;
use crate::ws::SubscriptionEvent;

/// Handle to an active HTTP notification subscription.
pub struct NotificationSubscription {
    rx: mpsc::Receiver<Result<SubscriptionEvent, ClientError>>,
    task: Option<JoinHandle<()>>,
    revision_lease: Arc<GlobalRevisionLease>,
}

/// Active SSE subscription streaming coalesced `BtwAnswer` snapshots for a side question.
pub struct BtwSubscription {
    rx: mpsc::Receiver<Result<agena_api::resource::BtwAnswer, ClientError>>,
    task: JoinHandle<()>,
}

impl BtwSubscription {
    /// Receives the next `BtwAnswer` snapshot or terminal stream error.
    pub async fn recv(&mut self) -> Option<Result<agena_api::resource::BtwAnswer, ClientError>> {
        self.rx.recv().await
    }
}

impl Drop for BtwSubscription {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Snapshot-plus-live attachment to one server-owned session.
///
/// The live subscription is established before the snapshot is read. Changes
/// committed during that read are therefore queued and the caller can safely
/// converge by applying them (or re-reading after a lag notification).
pub struct SessionConnection {
    pub snapshot: SessionExecutionResource,
    pub subscription: NotificationSubscription,
}

impl NotificationSubscription {
    /// Receives the next `SubscriptionEvent` or terminal stream error.
    pub async fn recv(&mut self) -> Option<Result<SubscriptionEvent, ClientError>> {
        self.rx.recv().await
    }

    /// Cancels the background SSE task and closes this subscription immediately.
    pub fn close(&mut self) {
        self.revision_lease.release();
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

impl Drop for NotificationSubscription {
    fn drop(&mut self) {
        self.close();
    }
}

#[derive(Clone)]
pub(super) struct CachedRead {
    pub(super) resource: String,
    pub(super) token: String,
    pub(super) etag: String,
    pub(super) value: serde_json::Value,
    pub(super) bytes: usize,
    pub(super) used: u64,
    pub(super) generation: u64,
}

#[derive(Default)]
pub(super) struct ResourceReads {
    pub(super) versions: HashMap<String, String>,
    pub(super) bodies: HashMap<String, CachedRead>,
    pub(super) locks: HashMap<String, std::sync::Weak<ResourceReadGate>>,
    pub(super) checked_at: Option<Instant>,
    pub(super) epoch: Option<String>,
    pub(super) retired_epochs: VecDeque<String>,
    pub(super) bytes: usize,
    pub(super) sequence: u64,
    pub(super) read_sequence: u64,
    pub(super) global_live_users: Arc<AtomicU64>,
}

pub(super) struct ResourceReadGate {
    pub(super) lock: tokio::sync::Mutex<()>,
    pub(super) requested: AtomicU64,
}

pub(super) struct GlobalRevisionLease {
    pub(super) users: Option<Arc<AtomicU64>>,
    pub(super) active: AtomicBool,
}

impl GlobalRevisionLease {
    pub(super) fn release(&self) {
        if self.active.swap(false, Ordering::AcqRel)
            && let Some(users) = &self.users
        {
            users.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

impl Drop for GlobalRevisionLease {
    fn drop(&mut self) {
        self.release();
    }
}

pub(super) struct RevisionStreamGuard(pub(super) Arc<GlobalRevisionLease>);

impl Drop for RevisionStreamGuard {
    fn drop(&mut self) {
        self.0.release();
    }
}

impl ResourceReads {
    pub(super) fn observe(&mut self, key: &str, token: &str, expected: Option<&str>) -> bool {
        let Some((epoch, time)) = token.rsplit_once(':') else {
            return false;
        };
        let Ok(time) = time.parse::<i64>() else {
            return false;
        };
        if self.retired_epochs.iter().any(|retired| retired == epoch) {
            return false;
        }
        if self
            .epoch
            .as_deref()
            .is_some_and(|current| current != epoch)
        {
            if expected.is_some_and(|expected| {
                self.versions
                    .get(key)
                    .is_some_and(|current| expected != current)
            }) {
                return false;
            }
            if let Some(previous) = self.epoch.take() {
                self.retired_epochs.push_back(previous);
                if self.retired_epochs.len() > 16 {
                    self.retired_epochs.pop_front();
                }
            }
            self.versions.clear();
            self.checked_at = None;
        }
        self.epoch = Some(epoch.to_owned());
        if let Some(previous) = self.versions.get(key)
            && let Some((old_epoch, old_time)) = previous.rsplit_once(':')
            && old_epoch == epoch
            && old_time.parse::<i64>().unwrap_or(0) > time
        {
            return false;
        }
        if self.versions.len() >= 512 && !self.versions.contains_key(key) {
            self.versions.clear();
        }
        self.versions.insert(key.to_owned(), token.to_owned());
        true
    }

    pub(super) fn touch(&mut self, path: &str) {
        self.sequence = self.sequence.saturating_add(1);
        if let Some(body) = self.bodies.get_mut(path) {
            body.used = self.sequence;
        }
    }

    pub(super) fn forget(&mut self, path: &str) {
        if let Some(body) = self.bodies.remove(path) {
            self.bytes -= body.bytes;
        }
    }

    pub(super) fn remember(&mut self, path: String, mut body: CachedRead) {
        self.forget(&path);
        self.sequence = self.sequence.saturating_add(1);
        body.used = self.sequence;
        if body.bytes > 2 * 1024 * 1024 {
            return;
        }
        self.bytes += body.bytes;
        self.bodies.insert(path, body);
        while self.bodies.len() > 64 || self.bytes > 4 * 1024 * 1024 {
            let Some(key) = self
                .bodies
                .iter()
                .min_by_key(|(_, body)| body.used)
                .map(|(key, _)| key.clone())
            else {
                break;
            };
            if let Some(body) = self.bodies.remove(&key) {
                self.bytes -= body.bytes;
            }
        }
    }
}

impl AgenaClient {
    /// Opens a server-sent events stream for live part patches and runtime signals.
    pub async fn stream_changes(
        &self,
        scope: agena_api::Scope,
    ) -> Result<NotificationSubscription, ClientError> {
        let url = self.changes_stream_url(&scope);
        let response = tokio::time::timeout(
            std::time::Duration::from_secs(15),
            self.send_request(reqwest::Method::GET, url, None, Some("text/event-stream")),
        )
        .await
        .map_err(|_| ClientError::Transport("live subscription handshake timed out".into()))??;
        let status = response.status();
        if !status.is_success() {
            let body = read_response_text_bounded(
                response,
                MAX_ERROR_RESPONSE_BYTES,
                "notification stream error response",
            )
            .await?;
            if let Ok(api) = serde_json::from_str::<agena_api::error::ApiError>(&body) {
                return Err(ClientError::Api(api));
            }
            return Err(ClientError::Transport(format!(
                "notification stream request failed ({status}): {}",
                body.trim()
            )));
        }

        let (tx, rx) = mpsc::channel(256);
        let reader = StreamReader::new(response.bytes_stream().map_err(std::io::Error::other));
        let mut frames = FramedRead::new(
            reader,
            SseDecoder::<String>::with_max_size(MAX_SSE_EVENT_BYTES),
        );
        let reads = self.reads.clone();
        reads.lock().await.checked_at = None;
        let lease = if matches!(scope, agena_api::Scope::Global) {
            let users = reads.lock().await.global_live_users.clone();
            users.fetch_add(1, Ordering::AcqRel);
            GlobalRevisionLease {
                users: Some(users),
                active: AtomicBool::new(true),
            }
        } else {
            GlobalRevisionLease {
                users: None,
                active: AtomicBool::new(false),
            }
        };
        let lease = Arc::new(lease);
        let stream_lease = RevisionStreamGuard(lease.clone());
        let task = tokio::spawn(async move {
            let _lease = stream_lease;
            while let Some(frame) = tokio::select! {
                _ = tx.closed() => None,
                frame = tokio::time::timeout(std::time::Duration::from_secs(60), frames.next()) => {
                    match frame {
                        Ok(frame) => frame,
                        Err(_) => {
                            let _ = tx.send(Err(ClientError::Transport("notification stream stalled".into()))).await;
                            None
                        }
                    }
                },
            } {
                let event = match frame {
                    Ok(SseFrame::Event(event)) => event,
                    Ok(SseFrame::Comment(_) | SseFrame::Retry(_)) => continue,
                    Err(error) => {
                        let _ = tx
                            .send(Err(ClientError::Protocol(format!(
                                "invalid or oversized notification event: {error}"
                            ))))
                            .await;
                        return;
                    }
                };
                if event.name != "notification" || event.data.trim().is_empty() {
                    continue;
                }
                let notification = match serde_json::from_str::<Notification>(&event.data) {
                    Ok(notification) => notification,
                    Err(error) => {
                        if let Err(send_error) = tx.send(Err(ClientError::Decode(error))).await {
                            tracing::debug!(
                                diagnostic = %send_error,
                                "notification decode failure receiver was dropped"
                            );
                        }
                        return;
                    }
                };
                if !Self::send_notification_frame(&tx, &reads, notification).await {
                    return;
                }
            }
        });

        Ok(NotificationSubscription {
            rx,
            task: Some(task),
            revision_lease: lease,
        })
    }

    /// Submits a lightweight side ("by-the-way") question and streams its answer snapshots.
    pub async fn ask_btw(
        &self,
        session_id: i64,
        request: agena_api::resource::BtwRequest,
    ) -> Result<BtwSubscription, ClientError> {
        let body = serde_json::to_value(request)?;
        let response = self
            .send_request(
                reqwest::Method::POST,
                self.endpoint(&format!("/api/v1/sessions/{session_id}/btw")),
                Some(&body),
                Some("text/event-stream"),
            )
            .await?;
        if !response.status().is_success() {
            return self
                .parse_json::<agena_api::resource::BtwAnswer>(response)
                .await
                .and_then(|_| Err(ClientError::Protocol("Expected a BTW stream".into())));
        }
        let (tx, rx) = mpsc::channel(2);
        let task = tokio::spawn(async move {
            let reader = StreamReader::new(response.bytes_stream().map_err(std::io::Error::other));
            let mut frames = FramedRead::new(
                reader,
                SseDecoder::<String>::with_max_size(MAX_SSE_EVENT_BYTES),
            );
            loop {
                let frame = tokio::select! {
                    _ = tx.closed() => return,
                    frame = tokio::time::timeout(std::time::Duration::from_secs(60), frames.next()) => frame,
                };
                let result = match frame {
                    Ok(Some(Ok(SseFrame::Event(event)))) if event.name == "btw" => {
                        serde_json::from_str::<agena_api::resource::BtwAnswer>(&event.data)
                            .map_err(ClientError::Decode)
                    }
                    Ok(Some(Ok(SseFrame::Comment(_) | SseFrame::Retry(_)))) => continue,
                    Ok(Some(Ok(SseFrame::Event(_)))) => {
                        Err(ClientError::Protocol("Unexpected BTW event".into()))
                    }
                    Ok(Some(Err(error))) => Err(ClientError::Protocol(format!(
                        "Invalid BTW stream: {error}"
                    ))),
                    Ok(None) => Err(ClientError::Protocol(
                        "BTW stream ended before completion".into(),
                    )),
                    Err(_) => Err(ClientError::Transport("BTW stream stalled".into())),
                };
                let done = result.as_ref().map_or(true, |answer| answer.done);
                if tx.send(result).await.is_err() || done {
                    return;
                }
            }
        });
        Ok(BtwSubscription { rx, task })
    }
}
