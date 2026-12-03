use std::{
    collections::{BTreeMap, HashSet, VecDeque},
    sync::{Arc, Mutex, Weak},
};

use agena_plugin_sdk::{
    PluginError, Result,
    host_api::{
        HostClient, HostStorageGetRequest, HostStorageScope, HostStorageSetRequest,
        HostStorageVisibility, current_host_callback_context,
        run_in_isolated_host_callback_context,
    },
    integration::{AdapterBatch, AdapterPollRequest, ExternalEvent},
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};

use super::{ChatPlatform, config::Connection};

const NAMESPACE: &str = "channel-inbox";
pub(super) const RETENTION_MS: i64 = 48 * 60 * 60 * 1000;
pub(super) const MAX_RECORDS: usize = 4096;
const MAX_RECENT_IDS: usize = 16_384;
const MAX_INBOX_BYTES: usize = 16 * 1024 * 1024;
const MAX_BATCH: u32 = 32;

#[derive(Default, Deserialize, Serialize)]
#[serde(default)]
struct Inbox {
    next_sequence: u64,
    events: Vec<StoredEvent>,
    floor: u64,
    floor_ms: i64,
    recent_ids: VecDeque<SeenId>,
    blocked: Option<Capacity>,
}

#[derive(Deserialize, Serialize)]
struct StoredEvent {
    sequence: u64,
    received_ms: i64,
    event: ExternalEvent,
}

#[derive(Deserialize, Serialize)]
struct SeenId {
    id: String,
    received_ms: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Capacity {
    Records,
    Bytes,
}

impl Capacity {
    fn message(self) -> &'static str {
        match self {
            Self::Records => {
                "Chat inbox reached its event capacity. New events can be accepted as retained history expires."
            }
            Self::Bytes => {
                "Chat inbox reached its byte capacity. New events can be accepted as retained history expires."
            }
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Cursor {
    after: u64,
    #[serde(default)]
    retention_floor: u64,
    #[serde(default)]
    capacity: Option<Capacity>,
}

impl Inbox {
    fn restore_legacy_floor(&mut self) {
        if self.floor == 0 {
            self.floor = self
                .events
                .first()
                .map_or(self.next_sequence, |row| row.sequence.saturating_sub(1));
            if self.floor > 0 {
                // Old inboxes dropped history without a timestamp for the lost
                // prefix. Allow a new binding only past its latest possible date.
                self.floor_ms = self
                    .events
                    .first()
                    .map_or(0, |row| row.received_ms.saturating_add(60_000));
            }
        }
    }

    fn prune(&mut self, now: i64) -> bool {
        let cutoff = now.saturating_sub(RETENTION_MS);
        // A poll supplies one durable binding cursor. Another binding on the
        // same account may still need any event inside the retention window.
        let discarded = self
            .events
            .iter()
            .take_while(|row| row.received_ms < cutoff)
            .count();
        for row in self.events.drain(..discarded) {
            self.floor = row.sequence;
            self.floor_ms = self
                .floor_ms
                .max(row.received_ms)
                .max(row.event.occurred_at_ms);
        }
        // Preserve replay protection for IDs already reclaimed by older versions.
        let ids = self.recent_ids.len();
        self.recent_ids.retain(|id| id.received_ms >= cutoff);
        self.recent_ids
            .drain(..self.recent_ids.len().saturating_sub(MAX_RECENT_IDS));
        let ids_expired = self.recent_ids.len() < ids;
        if discarded > 0 || ids_expired {
            self.blocked = None;
        }
        discarded > 0 || ids_expired
    }

    fn capacity(&self) -> Option<Capacity> {
        self.blocked
            .or((self.events.len() >= MAX_RECORDS).then_some(Capacity::Records))
    }

    fn encode(&self) -> Result<String> {
        serde_json::to_string(self).map_err(|error| PluginError::internal_error(&error))
    }
}

fn inbox_key(tenant: &str, account: &str) -> String {
    hex::encode(Sha256::digest(format!("{tenant}/{account}").as_bytes()))
}

type AccountLocks = BTreeMap<(&'static str, String), Weak<AsyncMutex<()>>>;

fn account_lock(platform: ChatPlatform, key: &str) -> Arc<AsyncMutex<()>> {
    // Keep the same account lock across overlapping plugin generations.
    static LOCKS: Mutex<AccountLocks> = Mutex::new(BTreeMap::new());
    let mut locks = LOCKS.lock().unwrap_or_else(|error| error.into_inner());
    let key = (platform.plugin_id(), key.to_owned());
    if let Some(lock) = locks.get(&key).and_then(Weak::upgrade) {
        return lock;
    }
    locks.retain(|_, lock| lock.strong_count() != 0);
    let lock = Arc::new(AsyncMutex::new(()));
    locks.insert(key, Arc::downgrade(&lock));
    lock
}

async fn read(host: &dyn HostClient, key: &str) -> Result<Inbox> {
    let response = host
        .storage_get(HostStorageGetRequest {
            scope: HostStorageScope::Global,
            visibility: HostStorageVisibility::Private,
            namespace: NAMESPACE.into(),
            key: key.into(),
        })
        .await?;
    let Some(value) = response.value else {
        return Ok(Inbox::default());
    };
    let mut inbox: Inbox = serde_json::from_str(&value)
        .map_err(|_| PluginError::internal("chat inbox state is unreadable"))?;
    inbox.restore_legacy_floor();
    Ok(inbox)
}

async fn write(
    host: Arc<dyn HostClient>,
    key: String,
    value: String,
    guard: OwnedMutexGuard<()>,
) -> Result<()> {
    let callback = current_host_callback_context().unwrap_or_default();
    // A storage callback can finish after its HTTP caller goes away. Keep
    // this account locked until the commit finishes.
    tokio::spawn(run_in_isolated_host_callback_context(
        callback,
        async move {
            let _guard = guard;
            host.storage_set(HostStorageSetRequest {
                scope: HostStorageScope::Global,
                visibility: HostStorageVisibility::Private,
                namespace: NAMESPACE.into(),
                key,
                value,
            })
            .await
        },
    ))
    .await
    .map_err(PluginError::internal)?
}

pub(super) async fn append(
    host: Arc<dyn HostClient>,
    platform: ChatPlatform,
    messages: Vec<ExternalEvent>,
) -> Result<()> {
    let mut accounts = BTreeMap::<String, Vec<_>>::new();
    for event in messages {
        let identity = &event
            .channel
            .as_ref()
            .ok_or_else(|| PluginError::internal("verified event has no channel identity"))?
            .identity;
        accounts
            .entry(inbox_key(&identity.tenant, &identity.account))
            .or_default()
            .push(event);
    }
    let outcomes = futures_util::future::join_all(
        accounts
            .into_iter()
            .map(|(key, events)| append_account(host.clone(), platform, key, events)),
    )
    .await;
    outcomes.into_iter().collect()
}

async fn append_account(
    host: Arc<dyn HostClient>,
    platform: ChatPlatform,
    key: String,
    messages: Vec<ExternalEvent>,
) -> Result<()> {
    let guard = account_lock(platform, &key).lock_owned().await;
    let mut inbox = read(&*host, &key).await?;
    let now = chrono::Utc::now().timestamp_millis();
    let pruned = inbox.prune(now);
    let mut ids: HashSet<&str> = inbox
        .events
        .iter()
        .map(|row| row.event.id.as_str())
        .chain(inbox.recent_ids.iter().map(|entry| entry.id.as_str()))
        .collect();
    let pending: Vec<_> = messages
        .iter()
        .map(|event| ids.insert(event.id.as_str()))
        .collect();
    let messages = messages
        .into_iter()
        .zip(pending)
        .filter_map(|(event, pending)| pending.then_some(event))
        .collect::<Vec<_>>();

    let previous_capacity = inbox.blocked;
    let full = if messages.is_empty() {
        None
    } else if messages.len() > MAX_RECORDS.saturating_sub(inbox.events.len()) {
        Some(Capacity::Records)
    } else {
        let tail = inbox.next_sequence;
        let length = inbox.events.len();
        inbox.next_sequence = tail
            .checked_add(messages.len() as u64)
            .ok_or_else(|| PluginError::internal("chat inbox sequence exhausted"))?;
        inbox
            .events
            .extend(
                (tail + 1..=inbox.next_sequence)
                    .zip(messages)
                    .map(|(sequence, event)| StoredEvent {
                        sequence,
                        received_ms: now,
                        event,
                    }),
            );
        inbox.blocked = None;
        let value = inbox.encode()?;
        if value.len() <= MAX_INBOX_BYTES {
            return write(host, key, value, guard).await;
        }
        inbox.events.truncate(length);
        inbox.next_sequence = tail;
        Some(Capacity::Bytes)
    };

    if let Some(capacity) = full {
        inbox.blocked = Some(capacity);
    }
    if pruned || inbox.blocked != previous_capacity {
        write(host, key, inbox.encode()?, guard).await?;
    }
    match full {
        None => Ok(()),
        Some(capacity) => {
            let message = capacity.message();
            Err(PluginError::from_kind_with_public_detail(
                agena_plugin_sdk::PluginErrorKind::Internal,
                message,
                message,
            ))
        }
    }
}

pub(super) async fn poll(
    host: Arc<dyn HostClient>,
    platform: ChatPlatform,
    connection: &Connection,
    request: &AdapterPollRequest,
) -> Result<AdapterBatch> {
    let cursor = if request.cursor.is_null() {
        None
    } else {
        Some(
            Cursor::deserialize(&request.cursor)
                .map_err(|_| PluginError::invalid_params("invalid chat inbox cursor"))?,
        )
    };
    let (tenant, account) = connection.identity_parts();
    let key = inbox_key(tenant, account);
    let guard = account_lock(platform, &key).lock_owned().await;
    let mut inbox = read(&*host, &key).await?;
    let now = chrono::Utc::now().timestamp_millis();
    let pruned = inbox.prune(now);
    let after = cursor.as_ref().map_or(inbox.floor, |cursor| cursor.after);
    if after < inbox.floor
        || (cursor.is_none() && inbox.floor > 0 && request.not_before_ms <= inbox.floor_ms)
    {
        let message = format!(
            "Chat inbox history through sequence {} has been reclaimed. Recreate this lagging binding to resume.",
            inbox.floor
        );
        let mut error = PluginError::invalid_params_with_public_detail(message.as_str(), &message);
        error.diagnostic.data = Some(json!({
            "after": cursor.as_ref().map(|cursor| cursor.after),
            "retention_floor": inbox.floor,
            "capacity": inbox.capacity(),
        }));
        if pruned {
            write(host, key, inbox.encode()?, guard).await?;
        }
        return Err(error);
    }
    if after > inbox.next_sequence {
        return Err(PluginError::invalid_params(
            "chat inbox cursor is ahead of the stored account history",
        ));
    }

    if pruned {
        write(host, key, inbox.encode()?, guard).await?;
    }
    let mut cursor = Cursor {
        after,
        retention_floor: inbox.floor,
        capacity: inbox.capacity(),
    };
    let mut events = Vec::new();
    let limit = request.limit.clamp(1, MAX_BATCH) as usize;
    for item in inbox
        .events
        .into_iter()
        .filter(|item| item.sequence > after)
    {
        cursor.after = item.sequence;
        let event = item.event;
        if event.occurred_at_ms < request.not_before_ms
            || event.channel.as_ref().is_none_or(|channel| {
                !request.channel_kinds.is_empty() && !request.channel_kinds.contains(&channel.kind)
            })
        {
            continue;
        }
        events.push(event);
        if events.len() == limit {
            break;
        }
    }
    Ok(AdapterBatch {
        events,
        cursor: super::encode(cursor)?,
        retry_after_seconds: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dedupe_history_is_bounded_by_age_and_count_independently_of_events() {
        let now = RETENTION_MS + 10;
        let mut inbox = Inbox {
            recent_ids: (0..=MAX_RECENT_IDS)
                .map(|id| SeenId {
                    id: id.to_string(),
                    received_ms: now,
                })
                .collect(),
            ..Inbox::default()
        };
        inbox.recent_ids.push_back(SeenId {
            id: "expired".into(),
            received_ms: now - RETENTION_MS - 1,
        });
        assert!(inbox.prune(now));
        assert!(inbox.events.is_empty());
        assert_eq!(inbox.floor, 0);
        assert_eq!(inbox.recent_ids.len(), MAX_RECENT_IDS);
        assert_eq!(inbox.recent_ids.front().unwrap().id, "1");
        assert_eq!(
            inbox.recent_ids.back().unwrap().id,
            MAX_RECENT_IDS.to_string()
        );
    }
}
