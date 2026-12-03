//! Operator-owned bot registry and durable, per-bot update fan-out.
//!
//! Telegram acknowledges updates at account level. Bindings must never each
//! advance the upstream offset: persist once, then replay independently using
//! host-committed local sequence cursors. No message is authorized by discovery.
use super::*;
use agena_plugin_sdk::host_api::{
    HostClient, HostSecretDeleteRequest, HostSecretGetRequest, HostSecretSetRequest,
    HostStorageGetRequest, HostStorageScope, HostStorageSetRequest, HostStorageVisibility,
};
use serde::de::DeserializeOwned;
use sha2::{Digest, Sha256};
use std::sync::Arc;
mod routing;
use routing::{ChatAccess, LocalAiBot};

const NAMESPACE: &str = "telegram-management-v1";
const MAX_BOTS: usize = 32;
const MAX_ROOMS: usize = 1000;
const MAX_UPDATES: usize = 2048;
const MAX_STREAM_BYTES: usize = 8 * 1024 * 1024;
const RETENTION_MS: i64 = 7 * 86_400_000;
const STREAM_FULL: &str =
    "Telegram inbox is full. Resume lagging bindings before fetching more updates.";
const DEFAULT_IDENTITY_CHANGED: &str =
    "The default Telegram bot already has another identity. Add a new bot for this identity.";

pub(super) struct SubmissionGuard {
    _lock: tokio::sync::OwnedMutexGuard<()>,
    gates: Arc<BotLocks>,
}

pub(super) struct SubmissionPolicy {
    enabled: bool,
    access: ChatAccess,
}

impl SubmissionGuard {
    pub(super) fn check(&self, request: &ChannelDelivery) -> std::result::Result<(), ApiFailure> {
        let pending = self
            .gates
            .pending_access
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if pending.as_ref().is_some_and(|policy| {
            !policy.enabled
                || !request
                    .kind
                    .is_some_and(|kind| policy.access.allows(&request.resource, kind))
        }) {
            return Err(ApiFailure::from_plugin(invalid(
                "Pending Telegram settings revoke this delivery",
            )));
        }
        Ok(())
    }
}

struct PendingAccess<'a>(&'a BotLocks);

impl Drop for PendingAccess<'_> {
    fn drop(&mut self) {
        self.0
            .pending_access
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take();
    }
}

#[derive(
    Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema, agena_macros::ToolInput,
)]
#[serde(default, deny_unknown_fields)]
pub(super) struct BotSelection {
    pub bot_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct BotConfiguration {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    pub connection: TelegramConfig,
    /// `environment` reads the named server variable. `vault` uses a write-only
    /// token stored separately through the host plugin secret store.
    pub credential_kind: String,
    #[serde(default)]
    #[schemars(with = "Option<String>")]
    pub ai_bot_id: Option<uuid::Uuid>,
    #[serde(default)]
    pub chat_access: ChatAccess,
    // Accept saved registries from before permissions moved to assignments.
    #[serde(default, rename = "administrator_user_ids", skip_serializing)]
    #[schemars(skip)]
    _legacy_administrator_user_ids: serde::de::IgnoredAny,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredBot {
    #[serde(flatten)]
    config: BotConfiguration,
    secret_name: Option<String>,
    updated_at_ms: i64,
    #[serde(default)]
    source_session_id: Option<i64>,
    #[serde(default)]
    ai_bot: Option<LocalAiBot>,
    #[serde(default)]
    access_since_ms: i64,
    #[serde(default)]
    chat_since_ms: BTreeMap<String, i64>,
}

impl StoredBot {
    fn resolved(&self) -> ResolvedBot {
        let mut connection = self.config.connection.clone();
        connection.credential_secret = self.secret_name.clone();
        ResolvedBot {
            id: self.config.id.clone(),
            enabled: self.config.enabled,
            connection,
            ai_bot_id: self.config.ai_bot_id,
            source_session_id: self.source_session_id,
            chat_access: self.config.chat_access.clone(),
            access_since_ms: self.access_since_ms,
            chat_since_ms: self.chat_since_ms.clone(),
        }
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Registry {
    revision: u64,
    bots: BTreeMap<String, StoredBot>,
    // A removed identity may not be reused by a different connection. Old
    // binding config must fail closed, never silently select a new bot.
    retired: std::collections::BTreeSet<String>,
}

impl Registry {
    fn advance_revision(&mut self) -> Result<()> {
        self.revision = self
            .revision
            .checked_add(1)
            .ok_or_else(|| PluginError::internal("Telegram registry revision overflow"))?;
        Ok(())
    }
}

#[derive(Default)]
pub(super) struct RegistrySnapshot {
    record: Option<String>,
    registry: Arc<Registry>,
}

#[derive(Debug, Clone)]
pub(super) struct ResolvedBot {
    pub id: String,
    pub enabled: bool,
    pub connection: TelegramConfig,
    pub ai_bot_id: Option<uuid::Uuid>,
    pub source_session_id: Option<i64>,
    pub chat_access: ChatAccess,
    pub access_since_ms: i64,
    pub chat_since_ms: BTreeMap<String, i64>,
}

impl ResolvedBot {
    fn admission_since_ms(&self, chat_id: &str) -> i64 {
        self.chat_since_ms
            .get(chat_id)
            .copied()
            .unwrap_or(self.access_since_ms)
    }

    fn access(&self) -> Option<&ChatAccess> {
        self.ai_bot_id.map(|_| &self.chat_access)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub(super) struct Room {
    pub chat_id: String,
    pub title: String,
    pub kind: String,
    pub first_seen_ms: i64,
    pub last_seen_ms: i64,
    #[serde(flatten, skip_serializing_if = "RoomDetails::is_empty")]
    details: RoomDetails,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(default)]
struct RoomDetails {
    username: Option<String>,
    messages_seen: u64,
    last_sender_id: Option<String>,
    last_sender_name: Option<String>,
    last_sender_is_bot: bool,
    last_text: String,
    topics: BTreeMap<String, String>,
    bot_membership: Option<Value>,
    description: Option<String>,
}

impl RoomDetails {
    fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct BufferedUpdate {
    sequence: u64,
    received_at_ms: i64,
    update_id: i64,
    value: Value,
}

impl BufferedUpdate {
    fn preview(&self) -> Value {
        let post = self.value.get("channel_post");
        let message = self.value.get("message").or(post);
        json!({
            "sequence": self.sequence,
            "received_at_ms": self.received_at_ms,
            "chat_id": message.and_then(|m| m.pointer("/chat/id")).and_then(Value::as_i64).map(|id| id.to_string()),
            "sender_id": message.and_then(|m| message_sender(m, post.is_some())).map(|(id, _, _)| id),
            "text": message.and_then(message_text).unwrap_or_default().chars().take(2000).collect::<String>(),
            "update_id": self.update_id,
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct Consumer {
    acknowledged: u64,
    seen_at_ms: i64,
}

#[derive(Debug, Serialize, Deserialize)]
struct Stream {
    id: String,
    next_sequence: u64,
    floor: u64,
    #[serde(default)]
    floor_received_ms: i64,
    offset: Option<i64>,
    last_poll_ms: i64,
    retry_at_ms: i64,
    last_error: Option<String>,
    verification: Option<Value>,
    updates: Vec<BufferedUpdate>,
    rooms: BTreeMap<String, Room>,
    consumers: BTreeMap<String, Consumer>,
    #[serde(default)]
    scrubbed_access: Option<ChatAccess>,
}
impl Default for Stream {
    fn default() -> Self {
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            next_sequence: 1,
            floor: 0,
            floor_received_ms: 0,
            offset: None,
            last_poll_ms: 0,
            retry_at_ms: 0,
            last_error: None,
            verification: None,
            updates: vec![],
            rooms: BTreeMap::new(),
            consumers: BTreeMap::new(),
            scrubbed_access: None,
        }
    }
}

impl Stream {
    fn enforce_access(&mut self, access: Option<&ChatAccess>) -> bool {
        let Some(access) = access else {
            return false;
        };
        if self.scrubbed_access.as_ref() == Some(access) {
            return false;
        }
        for room in self.rooms.values_mut() {
            if !routing::room_kind(room).is_some_and(|kind| access.allows(&room.chat_id, kind)) {
                room.details = RoomDetails::default();
            }
        }
        // Policy removal leaves sequence gaps. Keep the retention floor where
        // it is so earlier messages from other rooms remain replayable.
        self.updates.retain(|row| {
            update_chat(&row.value).is_some_and(|(_, _, id, kind)| {
                kind.is_some_and(|kind| access.allows(&id.to_string(), kind))
            })
        });
        self.scrubbed_access = Some(access.clone());
        true
    }

    fn discard_room_updates(&mut self, chat_id: i64) {
        self.updates
            .retain(|row| update_chat(&row.value).is_none_or(|(_, _, id, _)| id != chat_id));
    }

    fn prune(&mut self, now: i64) {
        self.consumers
            .retain(|_, consumer| now.saturating_sub(consumer.seen_at_ms) <= RETENTION_MS);
        let acknowledged = self
            .consumers
            .values()
            .map(|consumer| consumer.acknowledged)
            .min();
        let keep_tail = self.updates.len().saturating_sub(100);
        let mut count = 0;
        for (index, update) in self.updates.iter().enumerate() {
            if now.saturating_sub(update.received_at_ms) > RETENTION_MS
                || (index < keep_tail && acknowledged.is_some_and(|ack| update.sequence <= ack))
            {
                self.floor = update.sequence;
                self.floor_received_ms = update.received_at_ms;
                count += 1;
            } else {
                break;
            }
        }
        self.updates.drain(..count);
    }

    fn append(&mut self, updates: &[Value], now: i64, access: Option<&ChatAccess>) -> Result<()> {
        self.enforce_access(access);
        for update in updates {
            let Some(id) = update.get("update_id").and_then(Value::as_i64) else {
                return Err(PluginError::internal(
                    "Telegram returned an update without an identifier",
                ));
            };
            let next = id
                .checked_add(1)
                .ok_or_else(|| PluginError::internal("Telegram update identifier overflow"))?;
            if self.offset.is_some_and(|offset| id < offset) {
                continue;
            }
            let admitted = self.observe(update, now, access);
            self.offset = Some(next);
            if !admitted {
                continue;
            }
            if serde_json::to_vec(update)
                .map_err(|e| PluginError::internal_error(&e))?
                .len()
                > 128 * 1024
            {
                return Err(PluginError::internal(
                    "Telegram update exceeds the durable inbox limit; it has not been acknowledged",
                ));
            }
            self.updates.push(BufferedUpdate {
                sequence: self.next_sequence,
                received_at_ms: now,
                update_id: id,
                value: update.clone(),
            });
            self.next_sequence = self
                .next_sequence
                .checked_add(1)
                .ok_or_else(|| PluginError::internal("Telegram inbox sequence overflow"))?;
        }
        if self.updates.len() > MAX_UPDATES {
            return Err(PluginError::internal(STREAM_FULL));
        }
        Ok(())
    }

    fn observe(&mut self, update: &Value, now: i64, access: Option<&ChatAccess>) -> bool {
        let Some((message, chat, chat_id, kind)) = update_chat(update) else {
            return access.is_none();
        };
        let id = chat_id.to_string();
        let admitted =
            access.is_none_or(|access| kind.is_some_and(|kind| access.allows(&id, kind)));
        if !self.rooms.contains_key(&id) && self.rooms.len() >= MAX_ROOMS {
            return admitted;
        }
        let entry = self.rooms.entry(id.clone()).or_insert_with(|| Room {
            chat_id: id,
            first_seen_ms: now,
            ..Default::default()
        });
        let previous_kind = routing::room_kind(entry);
        entry.kind = kind
            .map(|kind| kind.as_str().to_string())
            .unwrap_or_else(|| "unknown".into());
        entry.title = chat
            .get("title")
            .and_then(Value::as_str)
            .map(bounded_text)
            .or_else(|| display_name(chat))
            .unwrap_or_else(|| entry.chat_id.clone());
        entry.last_seen_ms = now;
        if !admitted {
            entry.details = RoomDetails::default();
            if previous_kind.is_some_and(|kind| {
                access.is_some_and(|access| access.allows(&entry.chat_id, kind))
            }) {
                self.discard_room_updates(chat_id);
            }
            return false;
        }
        let details = &mut entry.details;
        details.username = chat
            .get("username")
            .and_then(Value::as_str)
            .map(bounded_text);
        if update.get("my_chat_member").is_some() {
            details.bot_membership = message.get("new_chat_member").cloned();
        }
        if message.get("message_id").is_some() {
            details.messages_seen = details.messages_seen.saturating_add(1);
            details.last_text = message_text(message)
                .unwrap_or_default()
                .chars()
                .take(500)
                .collect();
            if let Some((id, name, is_bot)) =
                message_sender(message, update.get("channel_post").is_some())
            {
                details.last_sender_id = Some(id);
                details.last_sender_name = name;
                details.last_sender_is_bot = is_bot;
            } else {
                details.last_sender_id = None;
                details.last_sender_name = None;
                details.last_sender_is_bot = false;
            }
            if let Some(thread) = message.get("message_thread_id").and_then(Value::as_i64)
                && (details.topics.len() < 100 || details.topics.contains_key(&thread.to_string()))
            {
                let key = thread.to_string();
                let name = message
                    .get("forum_topic_created")
                    .or_else(|| message.get("forum_topic_edited"))
                    .and_then(|v| v.get("name"))
                    .and_then(Value::as_str)
                    .map(bounded_text)
                    .or_else(|| details.topics.get(&key).cloned())
                    .unwrap_or_else(|| key.clone());
                details.topics.insert(key, name);
            }
        }
        true
    }
}

fn update_chat(update: &Value) -> Option<(&Value, &Value, i64, Option<ConversationKind>)> {
    let message = update
        .get("message")
        .or_else(|| update.get("channel_post"))
        .or_else(|| update.get("my_chat_member"))
        .or_else(|| update.get("chat_member"))?;
    let chat = message.get("chat")?;
    let id = chat.get("id").and_then(Value::as_i64)?;
    let kind = conversation_kind(chat.get("type").and_then(Value::as_str));
    Some((message, chat, id, kind))
}

fn stream_key(id: &str, connection: &TelegramConfig) -> String {
    // Names and credentials can rotate; bot identity and API origin cannot.
    format!(
        "inbox-{}",
        hex::encode(Sha256::digest(
            format!(
                "{}\0{}\0{}",
                id,
                connection.account.to_ascii_lowercase(),
                connection.api_base
            )
            .as_bytes()
        ))
    )
}
fn matches_identity(config: &TelegramConfig, identity: &ChannelIdentity) -> bool {
    identity.tenant == TENANT && config.account.eq_ignore_ascii_case(&identity.account)
}

fn decode_record<T: DeserializeOwned + Default>(value: Option<&str>) -> Result<T> {
    value.map_or_else(
        || Ok(T::default()),
        |value| {
            serde_json::from_str(value).map_err(|_| {
                PluginError::internal(
                    "Telegram state could not be decoded; existing records were preserved",
                )
            })
        },
    )
}
fn invalid(message: impl Into<String>) -> PluginError {
    PluginError::invalid_params(message.into())
}
fn result(summary: &str, output: Value) -> CommandResult {
    let mut result = CommandResult::succeeded(summary);
    result.output = Some(output);
    result
}

enum Collection {
    Skipped,
    Updates,
    Backoff(Option<PluginError>),
}

impl TelegramPlugin {
    pub(super) fn host(&self) -> Result<&Arc<dyn HostClient>> {
        self.host
            .get()
            .ok_or_else(|| PluginError::internal("Telegram host storage is not initialized"))
    }
    async fn read_record_value(&self, key: &str) -> Result<Option<String>> {
        Ok(self
            .host()?
            .storage_get(HostStorageGetRequest {
                scope: HostStorageScope::Global,
                visibility: HostStorageVisibility::Private,
                namespace: NAMESPACE.into(),
                key: key.into(),
            })
            .await?
            .value)
    }
    async fn read_record<T: DeserializeOwned + Default>(&self, key: &str) -> Result<T> {
        decode_record(self.read_record_value(key).await?.as_deref())
    }
    async fn write_record<T: Serialize>(&self, key: &str, value: &T) -> Result<()> {
        let value = serde_json::to_string(value).map_err(|e| PluginError::internal_error(&e))?;
        self.write_record_value(key, value).await
    }
    async fn write_record_value(&self, key: &str, value: String) -> Result<()> {
        self.host()?
            .storage_set(HostStorageSetRequest {
                scope: HostStorageScope::Global,
                visibility: HostStorageVisibility::Private,
                namespace: NAMESPACE.into(),
                key: key.into(),
                value,
            })
            .await
    }
    fn bot_locks(&self, id: &str) -> Arc<BotLocks> {
        let mut locks = self.account_locks.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(bot) = locks.get(id).and_then(Weak::upgrade) {
            return bot;
        }
        locks.retain(|_, lock| lock.strong_count() != 0);
        let bot = Arc::new(BotLocks::default());
        locks.insert(id.into(), Arc::downgrade(&bot));
        bot
    }
    async fn commit_poll(&self, key: &str, stream: &Stream, collected: Collection) -> Result<()> {
        let value = serde_json::to_string(stream).map_err(|e| PluginError::internal_error(&e))?;
        if matches!(collected, Collection::Updates) && value.len() > MAX_STREAM_BYTES {
            return Err(PluginError::internal(STREAM_FULL));
        }
        self.write_record_value(key, value).await?;
        if let Collection::Backoff(Some(error)) = collected {
            return Err(error);
        }
        Ok(())
    }
    async fn bot_registry(&self) -> Result<Arc<Registry>> {
        // Read the durable record so another plugin instance's changes are
        // visible. Reuse its decoded snapshot while the record is unchanged.
        let record = if self.host.get().is_some() {
            self.read_record_value("bots").await?
        } else {
            None
        };
        let mut snapshot = self
            .registry_snapshot
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if record != snapshot.record {
            snapshot.registry = Arc::new(decode_record(record.as_deref())?);
            snapshot.record = record;
        }
        Ok(snapshot.registry.clone())
    }
    fn legacy_bot(&self) -> Result<ResolvedBot> {
        Ok(ResolvedBot {
            id: "default".into(),
            enabled: true,
            ai_bot_id: None,
            source_session_id: None,
            chat_access: ChatAccess::default(),
            access_since_ms: 0,
            chat_since_ms: BTreeMap::new(),
            connection: self
                .settings
                .get()
                .cloned()
                .ok_or_else(|| PluginError::internal("Telegram plugin was not initialized"))?,
        })
    }
    async fn selected_bot_id(
        &self,
        selection: &BotSelection,
        identity: Option<&ChannelIdentity>,
    ) -> Result<String> {
        if let Some(id) = &selection.bot_id {
            return Ok(id.clone());
        }
        let Some(identity) = identity else {
            return Ok("default".into());
        };
        let registry = self.bot_registry().await?;
        let selected = registry
            .bots
            .values()
            .find(|bot| matches_identity(&bot.config.connection, identity));
        if let Some(bot) = selected {
            return Ok(bot.config.id.clone());
        }
        Ok("default".into())
    }

    async fn resolve_bot_by_id(
        &self,
        id: &str,
        identity: Option<&ChannelIdentity>,
    ) -> Result<ResolvedBot> {
        let registry = self.bot_registry().await?;
        let bot = if let Some(stored) = registry.bots.get(id) {
            stored.resolved()
        } else if id == "default" && !registry.retired.contains(id) {
            self.legacy_bot()?
        } else {
            return Err(invalid(
                "Telegram bot was removed or its account does not match this binding",
            ));
        };
        bot.connection.validate()?;
        if identity.is_some_and(|identity| !matches_identity(&bot.connection, identity)) {
            return Err(invalid(
                "Telegram binding identity does not match the selected bot",
            ));
        }
        Ok(bot)
    }

    pub(super) async fn prepare_delivery(
        &self,
        request: &ChannelDelivery,
    ) -> std::result::Result<(TelegramConfig, String, SubmissionGuard), ApiFailure> {
        let selection = BotSelection::deserialize(&request.config).map_err(|_| {
            ApiFailure::from_plugin(invalid("Telegram binding config may only select bot_id"))
        })?;
        let id = self
            .selected_bot_id(&selection, request.channel.as_ref())
            .await
            .map_err(ApiFailure::from_plugin)?;
        let gates = self.bot_locks(&id);
        let submission = SubmissionGuard {
            _lock: gates.submission.clone().lock_owned().await,
            gates,
        };
        submission.check(request)?;
        let bot = self
            .resolve_bot_by_id(&id, request.channel.as_ref())
            .await
            .map_err(ApiFailure::from_plugin)?;
        let rejected = || {
            ApiFailure::from_plugin(invalid(
                "Current Telegram binding policy does not allow this delivery",
            ))
        };
        if !bot.enabled
            || (self.host.get().is_some()
                && !request
                    .kind
                    .is_some_and(|kind| bot.chat_access.allows(&request.resource, kind)))
        {
            return Err(rejected());
        }
        let token = self
            .credential(&bot.connection)
            .await
            .map_err(ApiFailure::from_plugin)?;
        self.bot_identity_with_token(&bot.connection, &token, false)
            .await?;
        if let Some(binding) = self
            .owned_binding(&bot, &request.binding_id)
            .await
            .map_err(ApiFailure::from_plugin)?
            && !routing::binding_allows_delivery(
                &binding,
                request,
                chrono::Utc::now().timestamp_millis(),
            )
        {
            return Err(rejected());
        }
        // Hold the submission gate through delivery without waiting for inbox collection.
        Ok((bot.connection, token, submission))
    }
    pub(super) async fn credential(&self, config: &TelegramConfig) -> Result<String> {
        if let Some(name) = config.credential_secret.as_ref() {
            return self.host()?.secret_get(HostSecretGetRequest { name: name.clone() }).await?.value
                .filter(|value| !value.is_empty()).ok_or_else(|| invalid("The saved Telegram credential is unavailable; replace it in the bot settings"));
        }
        config.token()
    }
    pub(super) async fn bot_catalog(&self) -> Result<CommandResult> {
        let registry = self.bot_registry().await?;
        let mut bots = Vec::new();
        for bot in registry.bots.values() {
            let resolved = bot.resolved();
            let stream: Stream = self
                .read_record(&stream_key(&resolved.id, &resolved.connection))
                .await?;
            bots.push(json!({ "id": bot.config.id, "name": bot.config.name, "enabled": bot.config.enabled,
                "connection": bot.config.connection, "credential_kind": bot.config.credential_kind,
                "has_token": bot.secret_name.is_some() || bot.config.connection.token().is_ok(),
                "managed": true, "updated_at_ms": bot.updated_at_ms,
                "ai_bot_id": bot.config.ai_bot_id, "source_session_id": bot.source_session_id,
                "ai_bot": bot.ai_bot, "chat_access": bot.config.chat_access,
                "routing_error": self.routing_error(&bot.config.id).await?,
                "verification": stream.verification, "last_poll_ms": stream.last_poll_ms,
                "last_error": stream.last_error, "room_count": stream.rooms.len(), "buffered_updates": stream.updates.len() }));
        }
        let legacy = self.legacy_bot()?;
        if !registry.bots.contains_key("default")
            && !registry.retired.contains("default")
            && (!legacy.connection.account.is_empty() || registry.bots.is_empty())
        {
            let stream: Stream = self
                .read_record(&stream_key(&legacy.id, &legacy.connection))
                .await?;
            bots.insert(0, json!({ "id":"default", "name":"Default bot", "enabled":true,
                "connection":legacy.connection, "credential_kind":"environment", "has_token":legacy.connection.token().is_ok(),
                "managed":false, "updated_at_ms":0, "verification":stream.verification,
                "ai_bot_id":null,"source_session_id":null,"ai_bot":null,
                "chat_access":ChatAccess::default(),"routing_error":null,
                "last_poll_ms":stream.last_poll_ms, "last_error":stream.last_error,
                "room_count":stream.rooms.len(), "buffered_updates":stream.updates.len() }));
        }
        Ok(result(
            "Telegram bots loaded",
            json!({ "revision":registry.revision, "bots":bots, "max_bots":MAX_BOTS }),
        ))
    }
    pub(super) async fn save_managed_bot(
        &self,
        expected_revision: u64,
        mut bot: BotConfiguration,
        token: Option<String>,
    ) -> Result<CommandResult> {
        if bot.id.is_empty()
            || bot.id.len() > 64
            || !bot
                .id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
        {
            return Err(invalid(
                "Bot ID must contain 1–64 letters, digits, underscores or hyphens",
            ));
        }
        bot.name = bot.name.trim().into();
        bot.connection.account = bot
            .connection
            .account
            .trim()
            .trim_start_matches('@')
            .to_ascii_lowercase();
        bot.connection.api_base = bot.connection.api_base.trim().trim_end_matches('/').into();
        bot.connection.bot_token_env = bot.connection.bot_token_env.trim().into();
        bot.connection.validate_transport()?;
        bot.chat_access.normalize()?;
        let ai_bot_id = bot
            .ai_bot_id
            .ok_or_else(|| invalid("Select a local AI Bot for this Telegram bot"))?;
        if !["vault", "environment"].contains(&bot.credential_kind.as_str()) {
            return Err(invalid("Unknown Telegram credential source"));
        }

        let gates = self.bot_locks(&bot.id);
        let _routing = gates.routing.lock().await;
        let _account = gates.poll.lock().await;
        let _transaction = self.registry_lock.lock().await;
        let mut registry: Registry = self.read_record("bots").await?;
        if registry.revision != expected_revision {
            return Err(invalid(
                "Telegram settings changed in another window; refresh before saving",
            ));
        }
        if registry.retired.contains(&bot.id) {
            return Err(invalid(
                "A removed bot identity cannot be reused; create a new bot",
            ));
        }
        let legacy = self.legacy_bot()?;
        let legacy_remains = bot.id != "default"
            && !registry.bots.contains_key("default")
            && !registry.retired.contains("default")
            && !legacy.connection.account.is_empty();
        let projected = registry.bots.len()
            + usize::from(!registry.bots.contains_key(&bot.id))
            + usize::from(legacy_remains);
        if projected > MAX_BOTS {
            return Err(invalid(
                "At most 32 Telegram bots are supported, including the configured default bot",
            ));
        }
        let old = registry.bots.get(&bot.id);
        let legacy_bound =
            bot.id == "default" && old.is_none() && !legacy.connection.account.is_empty();
        // An existing credential can only be loaded or probed after the
        // connection's saved destination has been checked.
        if old.is_some_and(|old| old.config.connection.api_base != bot.connection.api_base) {
            return Err(invalid(
                "The saved Telegram API endpoint is fixed. Add a new bot to use a different endpoint.",
            ));
        }
        if legacy_bound
            && (legacy.connection.api_base.trim().trim_end_matches('/') != bot.connection.api_base
                || (!bot.connection.account.is_empty()
                    && !legacy
                        .connection
                        .account
                        .eq_ignore_ascii_case(&bot.connection.account)))
        {
            return Err(invalid(DEFAULT_IDENTITY_CHANGED));
        }
        let old_secret = old.and_then(|old| old.secret_name.clone());
        let supplied = token
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty());
        let verify = supplied.is_some()
            || old.is_none()
            || bot.connection.account.is_empty()
            || old.is_some_and(|old| {
                old.config.credential_kind != bot.credential_kind
                    || old.config.connection.bot_token_env != bot.connection.bot_token_env
            });
        if verify {
            let credential = if bot.credential_kind == "vault" {
                if let Some(value) = supplied.as_ref() {
                    value.clone()
                } else {
                    let name = old_secret.clone().ok_or_else(|| {
                        invalid("Enter the BotFather token for this Telegram bot")
                    })?;
                    self.host()?.secret_get(HostSecretGetRequest { name }).await?.value
                        .filter(|value| !value.is_empty())
                        .ok_or_else(|| invalid("The saved Telegram token is unavailable; enter a replacement token"))?
                }
            } else {
                bot.connection.token()?
            };
            validate_secret_token(&credential)?;
            let identity = self
                .call_with_token(&bot.connection, &credential, "getMe", json!({}))
                .await
                .map_err(|failure| failure.into_error("getMe"))?;
            if identity.get("is_bot").and_then(Value::as_bool) != Some(true) {
                return Err(invalid(
                    "The supplied token does not identify a Telegram bot",
                ));
            }
            bot.connection.account = identity
                .get("username")
                .and_then(Value::as_str)
                .filter(|value| is_bot_username(value))
                .ok_or_else(|| invalid("Telegram returned no valid bot username"))?
                .to_ascii_lowercase();
            if bot.name.is_empty() {
                bot.name = identity
                    .get("first_name")
                    .and_then(Value::as_str)
                    .filter(|value| !value.trim().is_empty())
                    .unwrap_or(&bot.connection.account)
                    .chars()
                    .take(80)
                    .collect();
            }
        }
        bot.connection.validate()?;
        if bot.name.is_empty() {
            bot.name = bot.connection.account.clone();
        }
        if bot.name.chars().count() > 80 || bot.name.chars().any(char::is_control) {
            return Err(invalid(
                "Bot display name must contain 1–80 characters without control characters",
            ));
        }
        if registry.bots.values().any(|entry| {
            entry.config.id != bot.id
                && entry
                    .config
                    .connection
                    .account
                    .eq_ignore_ascii_case(&bot.connection.account)
        }) {
            return Err(invalid(
                "This Telegram username is already configured; edit the existing bot instead",
            ));
        }
        if legacy_remains
            && legacy
                .connection
                .account
                .eq_ignore_ascii_case(&bot.connection.account)
        {
            return Err(invalid(
                "This Telegram username already belongs to the default bot",
            ));
        }
        if old.is_some_and(|old| old.config.connection.account != bot.connection.account) {
            return Err(invalid(
                "This token belongs to a different Telegram bot; add a new bot instead",
            ));
        }
        if legacy_bound
            && !legacy
                .connection
                .account
                .eq_ignore_ascii_case(&bot.connection.account)
        {
            return Err(invalid(DEFAULT_IDENTITY_CHANGED));
        }
        let (ai_bot, source_session_id) = if !bot.enabled
            && let Some(old) = old.filter(|old| old.config.ai_bot_id == Some(ai_bot_id))
            && let (Some(ai_bot), Some(source)) = (&old.ai_bot, old.source_session_id)
        {
            (ai_bot.clone(), source)
        } else {
            self.resolve_local_ai_bot(ai_bot_id).await?
        };
        let now = chrono::Utc::now().timestamp_millis();
        let key = stream_key(&bot.id, &bot.connection);
        let mut stream: Stream = self.read_record(&key).await?;
        let (access_since_ms, chat_since_ms) =
            if old.is_some_and(|old| old.source_session_id != Some(source_session_id)) {
                (now, BTreeMap::new())
            } else {
                routing::admission_clock(old, &bot, &stream.rooms, now)
            };
        registry.advance_revision()?;
        let secret_name = if bot.credential_kind == "vault" {
            if let Some(value) = supplied.as_ref() {
                let name = format!("telegram-{}-{}", bot.id, uuid::Uuid::new_v4());
                self.host()?
                    .secret_set(HostSecretSetRequest {
                        name: name.clone(),
                        value: value.clone(),
                    })
                    .await?;
                Some(name)
            } else {
                Some(old_secret.clone().ok_or_else(|| {
                    invalid("Enter a BotFather token for this new vault credential")
                })?)
            }
        } else {
            None
        };
        registry.bots.insert(
            bot.id.clone(),
            StoredBot {
                config: bot.clone(),
                secret_name: secret_name.clone(),
                updated_at_ms: now,
                source_session_id: Some(source_session_id),
                ai_bot: Some(ai_bot),
                access_since_ms,
                chat_since_ms,
            },
        );
        // An admitted request may already be on the wire. Notify the sender
        // before waiting for the gate so it can stop at the next HTTP request.
        *gates
            .pending_access
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(SubmissionPolicy {
            enabled: bot.enabled,
            access: bot.chat_access.clone(),
        });
        let pending = PendingAccess(&gates);
        let submission = gates.submission.lock().await;
        if let Err(error) = self.write_record("bots", &registry).await {
            if secret_name != old_secret
                && let Some(name) = secret_name
            {
                let _ = self
                    .host()?
                    .secret_delete(HostSecretDeleteRequest { name })
                    .await;
            }
            return Err(error);
        }
        if old_secret != secret_name
            && let Some(name) = old_secret
        {
            let _ = self
                .host()?
                .secret_delete(HostSecretDeleteRequest { name })
                .await;
        }
        drop(pending);
        drop(submission);
        let scrubbed = stream.enforce_access(Some(&bot.chat_access));
        if verify {
            stream.verification = None;
            stream.last_error = None;
        }
        if verify || scrubbed {
            self.write_record(&key, &stream).await?;
        }
        Ok(result(
            "Telegram bot saved",
            json!({
                "revision": registry.revision, "bot_id": bot.id,
                "source_session_id": source_session_id, "account": bot.connection.account
            }),
        ))
    }
    pub(super) async fn retire_bot(
        &self,
        expected_revision: u64,
        id: String,
    ) -> Result<CommandResult> {
        let gates = self.bot_locks(&id);
        let _routing = gates.routing.lock().await;
        let _account = gates.poll.lock().await;
        let _transaction = self.registry_lock.lock().await;
        let mut registry: Registry = self.read_record("bots").await?;
        if registry.revision != expected_revision {
            return Err(invalid(
                "Telegram settings changed; refresh before removing a bot",
            ));
        }
        let old = registry
            .bots
            .get(&id)
            .ok_or_else(|| invalid("Save and disable this bot before removing it"))?;
        if old.config.enabled {
            return Err(invalid(
                "Disable this bot before removing it; existing bindings will remain stopped",
            ));
        }
        let secret = old.secret_name.clone();
        registry.bots.remove(&id);
        registry.retired.insert(id.clone());
        registry.advance_revision()?;
        let _submission = gates.submission.lock().await;
        self.write_record("bots", &registry).await?;
        if let Some(name) = secret {
            let _ = self
                .host()?
                .secret_delete(HostSecretDeleteRequest { name })
                .await;
        }
        Ok(result(
            "Telegram bot removed; existing bindings cannot select a replacement",
            json!({"revision":registry.revision}),
        ))
    }
    pub(super) async fn inspect_bot(
        &self,
        input: BotSelection,
        synchronize: bool,
    ) -> Result<CommandResult> {
        let id = self.selected_bot_id(&input, None).await?;
        if synchronize {
            let resolved = self.resolve_bot_by_id(&id, None).await?;
            if !resolved.enabled {
                return Err(invalid("Enable this bot before synchronizing its inbox"));
            }
            self.synchronize_managed_bot(&id, true).await?;
        }
        let gates = self.bot_locks(&id);
        let _account = gates.poll.lock().await;
        let resolved = self.resolve_bot_by_id(&id, None).await?;
        let key = stream_key(&id, &resolved.connection);
        let mut stream: Stream = self.read_record(&key).await?;
        if stream.enforce_access(resolved.access()) {
            self.write_record(&key, &stream).await?;
        }
        let recent = stream
            .updates
            .iter()
            .rev()
            .take(100)
            .map(BufferedUpdate::preview)
            .collect::<Vec<_>>();
        Ok(result(
            "Telegram inbox loaded",
            json!({"bot_id":resolved.id,"rooms":stream.rooms.values().collect::<Vec<_>>(),
            "recent":recent,"buffered_updates":stream.updates.len(),"last_poll_ms":stream.last_poll_ms,
            "retry_at_ms":stream.retry_at_ms,"last_error":stream.last_error,"verification":stream.verification,
            "retention_days":7,"room_limit":MAX_ROOMS,"stream_id":stream.id,
            "source_session_id":resolved.source_session_id,"chat_access":resolved.chat_access,
            "routing_error":self.routing_error(&resolved.id).await?}),
        ))
    }
    pub(super) async fn verify_bot(&self, input: BotSelection) -> Result<CommandResult> {
        let id = self.selected_bot_id(&input, None).await?;
        let gates = self.bot_locks(&id);
        let _account = gates.poll.lock().await;
        let resolved = self.resolve_bot_by_id(&id, None).await?;
        let key = stream_key(&id, &resolved.connection);
        // Keep both read-only probes within one transport timeout, rather than
        // spending two full timeout windows inside one host command lease.
        let (identity, webhook) = tokio::join!(
            self.bot_identity(&resolved.connection, true),
            self.call(&resolved.connection, "getWebhookInfo", json!({})),
        );
        let bot = match identity {
            Ok(bot) => bot,
            Err(error) => {
                let mut stream: Stream = self.read_record(&key).await?;
                stream.verification = None;
                stream.last_error = Some(error.to_string());
                self.write_record(&key, &stream).await?;
                return Err(error);
            }
        };
        let mut summary = format!(
            "Connected to @{} (Telegram bot ID {})",
            bot.username, bot.id
        );
        let (webhook_active, pending, warning) = match webhook {
            Ok(value) => match value.get("url").and_then(Value::as_str) {
                Some(url) => (
                    Some(!url.is_empty()),
                    value.get("pending_update_count").and_then(Value::as_u64),
                    None,
                ),
                None => (
                    None,
                    None,
                    Some("Telegram getWebhookInfo returned an invalid webhook status"),
                ),
            },
            Err(_) => (None, None, Some("Telegram getWebhookInfo failed")),
        };
        let webhook_status = match webhook_active {
            Some(true) => "active",
            Some(false) => "inactive",
            None => {
                summary = format!(
                    "Verified @{} (Telegram bot ID {}). Webhook status is unknown because the getWebhookInfo probe failed.",
                    bot.username, bot.id
                );
                "unknown"
            }
        };
        let report = json!({"bot_id":bot.id.to_string(),"username":bot.username,"checked_at_ms":chrono::Utc::now().timestamp_millis(),"webhook_status":webhook_status,"webhook_active":webhook_active,"pending_updates":pending,"webhook_warning":warning});
        let mut stream: Stream = self.read_record(&key).await?;
        stream.verification = Some(report.clone());
        stream.last_error = None;
        self.write_record(&key, &stream).await?;
        Ok(result(&summary, report))
    }
    pub(super) async fn inspect_room(
        &self,
        input: BotSelection,
        chat_id: String,
    ) -> Result<CommandResult> {
        if chat_id.len() > 80
            || !(chat_id.parse::<i64>().is_ok()
                || chat_id.strip_prefix('@').is_some_and(is_bot_username))
        {
            return Err(invalid("Enter a numeric chat ID or public @username"));
        }
        let bot_id = self.selected_bot_id(&input, None).await?;
        let gates = self.bot_locks(&bot_id);
        let _account = gates.poll.lock().await;
        let resolved = self.resolve_bot_by_id(&bot_id, None).await?;
        let bot = self.bot_identity(&resolved.connection, false).await?;
        let chat = self
            .call(&resolved.connection, "getChat", json!({"chat_id":chat_id}))
            .await
            .map_err(|f| f.into_error("getChat"))?;
        let id = chat
            .get("id")
            .and_then(Value::as_i64)
            .ok_or_else(|| invalid("Telegram returned no chat ID"))?
            .to_string();
        let membership = tokio::time::timeout(
            Duration::from_secs(1),
            self.call(
                &resolved.connection,
                "getChatMember",
                json!({"chat_id":id,"user_id":bot.id}),
            ),
        )
        .await
        .ok()
        .and_then(std::result::Result::ok);
        let key = stream_key(&bot_id, &resolved.connection);
        let mut stream: Stream = self.read_record(&key).await?;
        stream.enforce_access(resolved.access());
        if !stream.rooms.contains_key(&id) && stream.rooms.len() >= MAX_ROOMS {
            return Err(invalid("Telegram discovered-chat limit reached"));
        }
        let admitted = stream.observe(
            &json!({"my_chat_member":{"chat":chat,"new_chat_member":membership}}),
            chrono::Utc::now().timestamp_millis(),
            resolved.access(),
        );
        if admitted && let Some(room) = stream.rooms.get_mut(&id) {
            room.details.description = chat
                .get("description")
                .and_then(Value::as_str)
                .map(bounded_text);
        }
        self.write_record(&key, &stream).await?;
        Ok(result(
            "Telegram chat inspected",
            json!({"bot_id":resolved.id,"room":stream.rooms.get(&id)}),
        ))
    }
    async fn collect_updates(
        &self,
        bot: &ResolvedBot,
        stream: &mut Stream,
        immediate: bool,
    ) -> Result<Collection> {
        let now = chrono::Utc::now().timestamp_millis();
        if now < stream.retry_at_ms
            || (!immediate && now.saturating_sub(stream.last_poll_ms) < 1000)
        {
            return Ok(Collection::Skipped);
        }
        stream.prune(now);
        let available = MAX_UPDATES.saturating_sub(stream.updates.len()).min(100);
        if available == 0 {
            return Err(PluginError::internal(
                "Telegram inbox is full; a lagging binding must catch up before new updates are confirmed",
            ));
        }
        let mut body = json!({"limit":available,"allowed_updates":["message","channel_post","chat_member","my_chat_member"],"timeout":if immediate {0} else {bot.connection.long_poll_seconds}});
        if let Some(offset) = stream.offset {
            body["offset"] = json!(offset);
        }
        match self.call(&bot.connection, "getUpdates", body).await {
            Ok(value) => {
                let rows = value.as_array().ok_or_else(|| {
                    PluginError::internal("Telegram getUpdates returned an invalid batch")
                })?;
                stream.append(rows, now, bot.access())?;
                stream.last_error = None;
                stream.retry_at_ms = 0;
                stream.last_poll_ms = now;
                Ok(Collection::Updates)
            }
            Err(failure) => {
                let transient = failure.transient();
                let backoff = i64::from(failure.retry_after.unwrap_or(30));
                let message = failure.into_error("getUpdates").to_string();
                stream.last_error = Some(message.clone());
                stream.retry_at_ms = now.saturating_add(backoff.saturating_mul(1000));
                stream.last_poll_ms = now;
                Ok(Collection::Backoff(
                    (!transient).then(|| PluginError::internal(message)),
                ))
            }
        }
    }
    pub(super) async fn poll_shared(&self, request: &AdapterPollRequest) -> Result<AdapterBatch> {
        let input = BotSelection::deserialize(&request.config)
            .map_err(|_| invalid("Telegram binding config may only select bot_id"))?;
        let id = self
            .selected_bot_id(&input, request.channel_identity.as_ref())
            .await?;
        let gates = self.bot_locks(&id);
        let _account = gates.poll.lock().await;
        let resolved = self
            .resolve_bot_by_id(&id, request.channel_identity.as_ref())
            .await?;
        if !resolved.enabled {
            return Err(invalid("This Telegram bot is disabled"));
        }
        let token = self.credential(&resolved.connection).await?;
        let _binding = self.owned_binding(&resolved, &request.binding_id).await?;
        let bot = self
            .bot_identity_with_token(&resolved.connection, &token, false)
            .await
            .map_err(|failure| failure.into_error("getMe"))?;
        let key = stream_key(&id, &resolved.connection);
        let mut stream: Stream = self.read_record(&key).await?;
        stream.enforce_access(resolved.access());
        if let Some(id) = request.cursor.get("stream_id").and_then(Value::as_str)
            && id != stream.id
        {
            return Err(invalid(
                "Telegram inbox identity changed; review this binding before resuming",
            ));
        }
        if request.cursor.get("sequence").is_none()
            && stream.floor > 0
            && request.not_before_ms < stream.floor_received_ms
        {
            return Err(invalid(
                "This binding predates retained Telegram inbox history; review it before resuming",
            ));
        }
        let cursor = request
            .cursor
            .get("sequence")
            .and_then(Value::as_u64)
            .unwrap_or(stream.floor);
        if cursor < stream.floor || cursor >= stream.next_sequence {
            return Err(invalid(
                "Telegram binding cursor is outside retained history; review and recreate the binding instead of silently skipping messages",
            ));
        }
        stream.consumers.insert(
            request.binding_id.clone(),
            Consumer {
                acknowledged: cursor,
                seen_at_ms: chrono::Utc::now().timestamp_millis(),
            },
        );
        // Drain this binding's retained data before acquiring new upstream data.
        // A busy account cannot starve slower consumers or fill its own queue.
        let collected = if stream
            .updates
            .last()
            .is_none_or(|row| row.sequence <= cursor)
        {
            self.collect_updates(&resolved, &mut stream, false).await?
        } else {
            Collection::Skipped
        };
        // Commit the incoming acknowledgement and any new upstream offset
        // together before another getUpdates can confirm that offset.
        self.commit_poll(&key, &stream, collected).await?;
        let legacy_offset = request.cursor.get("offset").and_then(Value::as_i64);
        let mut next = stream.next_sequence - 1;
        let mut events = Vec::new();
        for row in stream.updates.iter().filter(|row| row.sequence > cursor) {
            if legacy_offset.is_some_and(|offset| row.update_id < offset) {
                continue;
            }
            if let Some(event) =
                self.event_from_update(&row.value, &resolved.connection, &bot, request)
                && (self.host.get().is_none()
                    || event.channel.as_ref().is_some_and(|channel| {
                        let since = resolved.admission_since_ms(&event.resource);
                        resolved.chat_access.allows(&event.resource, channel.kind)
                            && row.received_at_ms >= since
                            && event.occurred_at_ms >= since.div_euclid(1000) * 1000
                    }))
            {
                events.push(event);
            }
            if events.len() >= request.limit.clamp(1, 100) as usize {
                next = row.sequence;
                break;
            }
        }
        Ok(AdapterBatch {
            events,
            cursor: json!({"stream_id":stream.id,"sequence":next}),
            retry_after_seconds: if stream.retry_at_ms > chrono::Utc::now().timestamp_millis() {
                Some(30)
            } else {
                None
            },
        })
    }
}
pub(super) fn validate_secret_token(token: &str) -> Result<()> {
    if token.len() > 256
        || !token
            .trim()
            .split_once(':')
            .is_some_and(|(id, secret)| id.parse::<i64>().is_ok() && !secret.is_empty())
        || token
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '/' | '?' | '#'))
    {
        return Err(invalid(
            "Enter the BotFather token, in bot-ID:secret format",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests;
