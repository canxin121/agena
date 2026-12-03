use super::*;
use agena_assistant::{
    BindingState, IntegrationBinding, IntegrationDetail,
    bot::{BotProfile, BotSession},
};
use agena_plugin_sdk::{
    PluginErrorKind, ToolInvokeOutput,
    hooks::{EventEnvelope, EventFilter},
    host_api::{
        EventSubscription, HostSecretGetResponse, HostStorageGetResponse, LogLevel, NoopHostClient,
        SessionOp, SessionOpResponse,
    },
    operations::{
        business::{BusinessCommand, BusinessQuery},
        commands::Command,
        queries::Query,
    },
};
use futures_util::FutureExt;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    time::timeout,
};

#[test]
fn replay_buffer_is_independent_for_two_chat_bindings() {
    let mut state = Stream::default();
    state.append(&[json!({"update_id":1,"message":{"message_id":1,"date":1,"chat":{"id":11,"type":"private"},"from":{"id":11},"text":"one"}}), json!({"update_id":2,"message":{"message_id":1,"date":1,"chat":{"id":22,"type":"private"},"from":{"id":22},"text":"two"}})],1000,None).unwrap();
    assert_eq!(state.offset, Some(3));
    assert_eq!(
        state.updates.iter().filter(|row| row.sequence > 0).count(),
        2
    );
    // Reading A does not remove either entry before B commits its cursor.
    state.consumers.insert(
        "a".into(),
        Consumer {
            acknowledged: 2,
            seen_at_ms: 1000,
        },
    );
    state.consumers.insert(
        "b".into(),
        Consumer {
            acknowledged: 0,
            seen_at_ms: 1000,
        },
    );
    state.prune(1001);
    assert_eq!(state.updates.len(), 2);
    assert_eq!(state.rooms.len(), 2);
    let restored: Stream = serde_json::from_str(&serde_json::to_string(&state).unwrap()).unwrap();
    assert_eq!(restored.id, state.id);
    assert_eq!(restored.offset, Some(3));
}
#[test]
fn backlog_expiry_advances_an_explicit_floor() {
    let mut state = Stream::default();
    state.append(&[json!({"update_id":5})], 1, None).unwrap();
    state.prune(RETENTION_MS + 2);
    assert!(state.updates.is_empty());
    assert_eq!(state.floor, 1);
}
#[test]
fn directory_uses_the_authoring_chat_for_anonymous_messages() {
    let mut state = Stream::default();
    state.observe(
        &json!({"message":{"message_id":1,"chat":{"id":-8,"type":"supergroup"},
        "from":{"id":77,"first_name":"Compatibility User"},
        "sender_chat":{"id":-8,"title":"Anonymous Group"},"text":"message"}}),
        1,
        None,
    );
    assert_eq!(
        state.rooms["-8"].details.last_sender_id.as_deref(),
        Some("channel:-8")
    );
    assert_eq!(
        state.rooms["-8"].details.last_sender_name.as_deref(),
        Some("Anonymous Group")
    );
    state.observe(
        &json!({"channel_post":{"message_id":1,"chat":{"id":-9,"type":"channel","title":"News"},
        "from":{"id":77,"first_name":"Compatibility User"},"text":"post"}}),
        2,
        None,
    );
    assert_eq!(
        state.rooms["-9"].details.last_sender_id.as_deref(),
        Some("channel:-9")
    );
    assert_eq!(
        state.rooms["-9"].details.last_sender_name.as_deref(),
        Some("News")
    );
}

#[test]
fn credentials_and_ids_are_never_confused() {
    assert!(validate_secret_token("123:abc").is_ok());
    for token in ["BOT_TOKEN", "123:abc/steal", "123:abc?x", "123:abc\n"] {
        assert!(validate_secret_token(token).is_err());
    }
}

const FIXTURE_TOKEN: &str = "4242:local-fixture";
const FIXTURE_ACCOUNT: &str = "fixture_bot";

#[derive(Default)]
struct HostFixture {
    records: Mutex<BTreeMap<String, String>>,
    binding: Mutex<Option<IntegrationBinding>>,
    registry_reads: AtomicUsize,
    writes: AtomicUsize,
    secret_reads: AtomicUsize,
}

#[async_trait::async_trait]
impl HostClient for HostFixture {
    async fn log(&self, _: LogLevel, _: String, _: Value) {}

    async fn publish_event(&self, event: EventEnvelope) -> Result<()> {
        NoopHostClient.publish_event(event).await
    }

    async fn subscribe_events(&self, filter: EventFilter) -> Result<EventSubscription> {
        NoopHostClient.subscribe_events(filter).await
    }

    async fn read_config(&self, path: Option<String>) -> Result<Value> {
        NoopHostClient.read_config(path).await
    }

    async fn invoke_tool(&self, name: String, input: Value) -> Result<ToolInvokeOutput> {
        NoopHostClient.invoke_tool(name, input).await
    }

    async fn storage_get(&self, request: HostStorageGetRequest) -> Result<HostStorageGetResponse> {
        assert_eq!(request.namespace, NAMESPACE);
        assert_eq!(request.visibility, HostStorageVisibility::Private);
        if request.key == "bots" {
            self.registry_reads.fetch_add(1, Ordering::Relaxed);
        }
        Ok(HostStorageGetResponse {
            value: self.records.lock().unwrap().get(&request.key).cloned(),
        })
    }

    async fn storage_set(&self, request: HostStorageSetRequest) -> Result<()> {
        assert_eq!(request.namespace, NAMESPACE);
        self.writes.fetch_add(1, Ordering::Relaxed);
        self.records
            .lock()
            .unwrap()
            .insert(request.key, request.value);
        Ok(())
    }

    async fn secret_get(&self, request: HostSecretGetRequest) -> Result<HostSecretGetResponse> {
        assert_eq!(request.name, "fixture-vault");
        self.secret_reads.fetch_add(1, Ordering::Relaxed);
        Ok(HostSecretGetResponse {
            value: Some(FIXTURE_TOKEN.into()),
        })
    }

    async fn session_op(&self, request: SessionOp) -> Result<SessionOpResponse> {
        let binding = self.binding.lock().unwrap();
        let binding = binding.as_ref().expect("configured fixture binding");
        let data = match request {
            SessionOp::Query(Query::Business(BusinessQuery::GetBot { bot_id })) => {
                assert_eq!(Some(bot_id), binding.owner_bot_id);
                json!(BotProfile {
                    id: bot_id,
                    name: "Fixture AI Bot".into(),
                    persona: Default::default(),
                    agent_profile: None,
                    avatar: None,
                    revision: 1,
                    archived: false,
                    local_session_id: Some(binding.source_session_id),
                    created_at_ms: 1,
                    updated_at_ms: 1,
                })
            }
            SessionOp::Query(Query::Business(BusinessQuery::GetIntegration {
                session_id,
                binding_id,
            })) => {
                assert_eq!(session_id, binding.source_session_id);
                assert_eq!(binding_id, binding.id);
                json!(IntegrationDetail {
                    binding: binding.clone(),
                    events: Vec::new(),
                    deliveries: Vec::new(),
                    channel_sessions: Vec::new(),
                    access_audit: Vec::new(),
                })
            }
            SessionOp::Command(Command::Business(BusinessCommand::EnsureBotSession { bot_id })) => {
                assert_eq!(Some(bot_id), binding.owner_bot_id);
                return Ok(SessionOpResponse::Command(
                    json!({"result": "fixture", "data": BotSession {
                        bot_id, session_id: binding.source_session_id, name: "Fixture AI Bot".into(),
                    }}),
                ));
            }
            other => panic!("unexpected Telegram host request {other:?}"),
        };
        Ok(SessionOpResponse::Query(
            json!({"result": "fixture", "data": data}),
        ))
    }
}

fn managed_bot(id: &str, base: &str) -> StoredBot {
    let ai_bot_id = uuid::Uuid::new_v4();
    StoredBot {
        config: BotConfiguration {
            id: id.into(),
            name: "Fixture Telegram bot".into(),
            enabled: true,
            connection: TelegramConfig {
                api_base: base.into(),
                account: FIXTURE_ACCOUNT.into(),
                allow_loopback_http: true,
                long_poll_seconds: 10,
                ..TelegramConfig::default()
            },
            credential_kind: "vault".into(),
            ai_bot_id: Some(ai_bot_id),
            chat_access: ChatAccess {
                group_enabled: true,
                chat_ids: ["-8".into(), "-9".into()].into_iter().collect(),
                ..ChatAccess::default()
            },
            _legacy_administrator_user_ids: serde::de::IgnoredAny,
        },
        secret_name: Some("fixture-vault".into()),
        updated_at_ms: 1,
        source_session_id: Some(42),
        ai_bot: Some(LocalAiBot {
            id: ai_bot_id,
            name: "Fixture AI Bot".into(),
            archived: false,
        }),
        access_since_ms: 0,
        chat_since_ms: BTreeMap::new(),
    }
}

fn plugin_with_host(host: Arc<HostFixture>, legacy: TelegramConfig) -> Arc<TelegramPlugin> {
    let plugin = TelegramPlugin::new();
    plugin.host.set(host).ok().unwrap();
    plugin
        .settings
        .set(legacy, "fixture initialized once")
        .unwrap();
    Arc::new(plugin)
}

fn configured_plugin(bot: &StoredBot) -> (Arc<TelegramPlugin>, Arc<HostFixture>, ChannelDelivery) {
    let resolved = bot.resolved();
    let request = routing::default_binding(
        &resolved,
        &Room {
            chat_id: "-8".into(),
            title: "Team".into(),
            ..Room::default()
        },
        ConversationKind::Group,
        1,
    )
    .unwrap();
    let mut binding = IntegrationBinding::new(
        None,
        resolved.ai_bot_id,
        resolved.source_session_id.unwrap(),
        request.request_key,
        request.spec,
        "fixture".into(),
        1,
    )
    .unwrap();
    binding.state = BindingState::Enabled;
    let delivery = ChannelDelivery {
        binding_id: binding.id.to_string(),
        config: binding.spec.config.clone(),
        delivery_id: "delivery".into(),
        resource: "-8".into(),
        thread: None,
        text: "hello Telegram".into(),
        channel: binding
            .spec
            .channel_policy
            .as_ref()
            .map(|policy| policy.identity.clone()),
        kind: Some(ConversationKind::Group),
    };
    let registry = Registry {
        revision: 1,
        bots: [(bot.config.id.clone(), bot.clone())].into(),
        ..Registry::default()
    };
    let host = Arc::new(HostFixture {
        records: Mutex::new([("bots".into(), serde_json::to_string(&registry).unwrap())].into()),
        binding: Mutex::new(Some(binding)),
        ..HostFixture::default()
    });
    (
        plugin_with_host(host.clone(), TelegramConfig::default()),
        host,
        delivery,
    )
}

async fn peer() -> (TcpListener, String) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    (listener, base)
}

async fn request(peer: &TcpListener) -> (TcpStream, String, Value) {
    timeout(Duration::from_secs(3), async {
        let (mut stream, _) = peer.accept().await.unwrap();
        let mut bytes = Vec::new();
        loop {
            let mut frame = [0; 4096];
            let size = stream.read(&mut frame).await.unwrap();
            assert!(size > 0);
            bytes.extend_from_slice(&frame[..size]);
            let Some(header_end) = bytes.windows(4).position(|bytes| bytes == b"\r\n\r\n") else {
                continue;
            };
            let headers = std::str::from_utf8(&bytes[..header_end]).unwrap();
            let length = headers
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().unwrap())
                })
                .unwrap();
            let body_start = header_end + 4;
            if bytes.len() >= body_start + length {
                let path = headers
                    .lines()
                    .next()
                    .unwrap()
                    .split_whitespace()
                    .nth(1)
                    .unwrap();
                let method = path
                    .strip_prefix(&format!("/bot{FIXTURE_TOKEN}/"))
                    .unwrap()
                    .to_owned();
                let body = serde_json::from_slice(&bytes[body_start..body_start + length]).unwrap();
                return (stream, method, body);
            }
        }
    })
    .await
    .expect("Telegram fixture request")
}

async fn respond(mut stream: TcpStream, code: u16, body: &str, missing_bytes: usize) {
    let response = format!(
        "HTTP/1.1 {code} Fixture\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len() + missing_bytes,
    );
    stream.write_all(response.as_bytes()).await.unwrap();
}

async fn prove_bot(peer: &TcpListener) {
    let (stream, method, _) = request(peer).await;
    assert_eq!(method, "getMe");
    let response =
        json!({"ok": true, "result": {"id": 4242, "username": FIXTURE_ACCOUNT, "is_bot": true}});
    respond(stream, 200, &response.to_string(), 0).await;
}

fn anonymous_update(id: i64, chat: i64, text: &str) -> Value {
    json!({
        "update_id": id,
        "message": {
            "message_id": id,
            "date": chrono::Utc::now().timestamp(),
            "chat": {"id":chat,"type":"supergroup","title":"Team","username":"team"},
            "from": {"id":77, "first_name":"Compatibility User"},
            "sender_chat": {"id":-99,"title":"Authoring Chat"},
            "message_thread_id":10,
            "forum_topic_created": {"name":"Topic"},
            "text":text,
        },
    })
}

#[tokio::test]
async fn endpoint_edits_are_rejected_before_reading_or_sending_a_token() {
    let (peer, proposed) = peer().await;
    let stored = managed_bot("fixed-endpoint", "https://api.telegram.org");
    let (plugin, host, _) = configured_plugin(&stored);
    let mut edit = stored.config;
    edit.connection.api_base = proposed;
    let error = timeout(
        Duration::from_secs(2),
        plugin.save_managed_bot(1, edit.clone(), None),
    )
    .await
    .unwrap()
    .unwrap_err();
    assert_eq!(error.kind, PluginErrorKind::InvalidParams);
    assert!(
        error
            .diagnostic_message()
            .contains("saved Telegram API endpoint")
    );
    assert_eq!(host.secret_reads.load(Ordering::Relaxed), 0);
    assert_eq!(host.writes.load(Ordering::Relaxed), 0);

    let host = Arc::new(HostFixture::default());
    let legacy = TelegramConfig {
        account: FIXTURE_ACCOUNT.into(),
        ..TelegramConfig::default()
    };
    let plugin = plugin_with_host(host.clone(), legacy);
    edit.id = "default".into();
    let error = timeout(
        Duration::from_secs(2),
        plugin.save_managed_bot(0, edit, Some(FIXTURE_TOKEN.into())),
    )
    .await
    .unwrap()
    .unwrap_err();
    assert_eq!(error.kind, PluginErrorKind::InvalidParams);
    assert!(error.diagnostic_message().contains("default Telegram bot"));
    assert_eq!(host.writes.load(Ordering::Relaxed), 0);
    assert!(
        peer.accept().now_or_never().is_none(),
        "the proposed endpoint must receive no connection"
    );
}

#[tokio::test]
async fn send_and_long_poll_can_overlap_and_poll_commits_the_offset_once() {
    let (peer, base) = peer().await;
    let stored = managed_bot("concurrent-update", &base);
    let (plugin, host, delivery) = configured_plugin(&stored);
    let now = chrono::Utc::now().timestamp_millis();
    let poll = AdapterPollRequest {
        binding_id: delivery.binding_id.clone(),
        config: delivery.config.clone(),
        cursor: Value::Null,
        limit: 32,
        now_ms: now,
        not_before_ms: now - 60_000,
        channel_identity: delivery.channel.clone(),
        channel_kinds: vec![ConversationKind::Group],
    };
    let poll_task = tokio::spawn({
        let plugin = plugin.clone();
        async move { plugin.poll_shared(&poll).await.unwrap() }
    });
    prove_bot(&peer).await;
    let (update_socket, method, body) = request(&peer).await;
    assert_eq!(method, "getUpdates");
    assert_eq!(body["timeout"], 10);

    let send_task = tokio::spawn({
        let plugin = plugin.clone();
        let delivery = delivery.clone();
        async move { plugin.send(&delivery).await.unwrap() }
    });
    let (send_socket, method, body) = request(&peer).await;
    assert_eq!(method, "sendMessage");
    assert_eq!(body["chat_id"], "-8");
    let response = json!({"ok": true, "result": [anonymous_update(10, -8, "admitted")]});
    respond(update_socket, 200, &response.to_string(), 0).await;
    let batch = timeout(Duration::from_secs(3), poll_task)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(batch.events.len(), 1);
    assert_eq!(batch.events[0].actor, "channel:-99");
    assert_eq!(host.writes.load(Ordering::Relaxed), 1);
    assert_eq!(host.registry_reads.load(Ordering::Relaxed), 2);
    let stored_stream: Stream = plugin
        .read_record(&stream_key(&stored.config.id, &stored.config.connection))
        .await
        .unwrap();
    assert_eq!(stored_stream.offset, Some(11));
    assert_eq!(
        stored_stream.consumers[&delivery.binding_id].acknowledged,
        0
    );
    assert_eq!(batch.cursor["sequence"], 1);

    respond(
        send_socket,
        200,
        r#"{"ok":true,"result":{"message_id":42}}"#,
        0,
    )
    .await;
    let receipt = send_task.await.unwrap();
    assert_eq!(receipt.disposition, SendDisposition::Sent);
    assert_eq!(receipt.remote_id.as_deref(), Some("42"));

    let preview = plugin
        .inspect_bot(
            BotSelection {
                bot_id: Some(stored.config.id),
            },
            false,
        )
        .await
        .unwrap()
        .output
        .unwrap();
    assert_eq!(preview["recent"][0]["sender_id"], "channel:-99");
    host.binding.lock().unwrap().as_mut().unwrap().state = BindingState::Paused;
    assert_eq!(
        plugin.send(&delivery).await.unwrap().disposition,
        SendDisposition::Rejected
    );
    assert!(
        peer.accept().now_or_never().is_none(),
        "a paused binding must not deliver"
    );
}

#[tokio::test]
async fn saving_a_revoked_grant_stops_later_chunks_and_the_plain_text_fallback() {
    for formatting_failure in [false, true] {
        let (peer, base) = peer().await;
        let stored = managed_bot("revoked-delivery", &base);
        let (plugin, host, mut delivery) = configured_plugin(&stored);
        delivery.text = "message ".repeat(SEND_CHUNK_UNITS / 2);
        assert!(split_markdown(&delivery.text, SEND_CHUNK_UNITS).len() > 1);
        let sending = tokio::spawn({
            let plugin = plugin.clone();
            let delivery = delivery.clone();
            async move { plugin.send(&delivery).await.unwrap() }
        });
        prove_bot(&peer).await;
        let (first, method, body) = request(&peer).await;
        assert_eq!(method, "sendMessage");
        assert_eq!(body["parse_mode"], "HTML");
        assert_eq!(body["chat_id"], "-8");

        let mut edit = stored.config;
        assert!(edit.chat_access.chat_ids.remove("-8"));
        let gates = plugin.bot_locks(&edit.id);
        let mut saving = Box::pin(plugin.save_managed_bot(1, edit, None));
        assert!(futures_util::poll!(&mut saving).is_pending());
        assert!(gates.pending_access.lock().unwrap().is_some());
        assert_eq!(host.writes.load(Ordering::Relaxed), 0);
        if formatting_failure {
            respond(first, 400, r#"{"ok":false,"error_code":400,"description":"Bad Request: can't parse entities"}"#, 0).await;
        } else {
            respond(first, 200, r#"{"ok":true,"result":{"message_id":42}}"#, 0).await;
        }
        let receipt = timeout(Duration::from_secs(3), sending)
            .await
            .unwrap()
            .unwrap();
        let expected = if formatting_failure {
            (SendDisposition::Rejected, None)
        } else {
            (SendDisposition::Uncertain, Some("42"))
        };
        assert_eq!(
            (receipt.disposition, receipt.remote_id.as_deref()),
            expected
        );
        saving.await.unwrap();
        assert_eq!(
            plugin.send(&delivery).await.unwrap().disposition,
            SendDisposition::Rejected
        );
        assert!(
            peer.accept().now_or_never().is_none(),
            "no second request may reach Telegram"
        );
    }
}

#[tokio::test]
async fn telegram_receipts_require_a_confirmed_positive_message_id() {
    let (peer, base) = peer().await;
    let (plugin, _, delivery) = configured_plugin(&managed_bot("send-receipts", &base));
    plugin
        .client
        .set(
            reqwest::Client::builder()
                .no_proxy()
                .read_timeout(Duration::from_millis(200))
                .retry(reqwest::retry::never())
                .build()
                .unwrap(),
        )
        .unwrap();

    let cases = [
        (
            403,
            r#"{"ok":false,"error_code":403}"#,
            0,
            SendDisposition::Rejected,
        ),
        (
            429,
            r#"{"ok":false,"error_code":429,"parameters":{"retry_after":7}}"#,
            0,
            SendDisposition::Retryable,
        ),
        (
            503,
            r#"{"ok":false,"error_code":400,"description":"can't parse entities"}"#,
            0,
            SendDisposition::Uncertain,
        ),
        (
            200,
            r#"{"ok":true,"result":{"message_id":21}}"#,
            12,
            SendDisposition::Uncertain,
        ),
        (
            200,
            r#"{"ok":true,"result":{}}"#,
            0,
            SendDisposition::Uncertain,
        ),
        (
            200,
            r#"{"ok":true,"result":{"message_id":0}}"#,
            0,
            SendDisposition::Uncertain,
        ),
        (
            200,
            r#"{"ok":true,"result":{"message_id":"21"}}"#,
            0,
            SendDisposition::Uncertain,
        ),
        (
            200,
            r#"{"ok":true,"result":{"message_id":21}}"#,
            0,
            SendDisposition::Sent,
        ),
    ];
    for (index, (status, body, missing, disposition)) in cases.into_iter().enumerate() {
        let mock = async {
            if index == 0 {
                prove_bot(&peer).await;
            }
            let (socket, method, _) = request(&peer).await;
            assert_eq!(method, "sendMessage");
            respond(socket, status, body, missing).await;
        };
        let (receipt, ()) = timeout(Duration::from_secs(3), async {
            tokio::join!(plugin.send(&delivery), mock)
        })
        .await
        .unwrap();
        let receipt = receipt.unwrap();
        assert_eq!(
            receipt.disposition, disposition,
            "HTTP {status}, body {body}"
        );
        assert_eq!(receipt.retry_after_seconds, (status == 429).then_some(7));
        assert_eq!(
            receipt.remote_id.as_deref(),
            (disposition == SendDisposition::Sent).then_some("21")
        );
    }

    let task = tokio::spawn({
        let plugin = plugin.clone();
        let delivery = delivery.clone();
        async move { plugin.send(&delivery).await.unwrap() }
    });
    let (pending, method, _) = request(&peer).await;
    assert_eq!(method, "sendMessage");
    let receipt = timeout(Duration::from_secs(3), task)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(receipt.disposition, SendDisposition::Uncertain);
    assert_eq!(receipt.remote_id, None);
    drop(pending);

    let delivery = ChannelDelivery {
        text: "x".repeat(SEND_CHUNK_UNITS + 10),
        ..delivery
    };
    let mock = async {
        let (socket, method, _) = request(&peer).await;
        assert_eq!(method, "sendMessage");
        respond(socket, 200, r#"{"ok":true,"result":{"message_id":41}}"#, 0).await;
        let (socket, method, _) = request(&peer).await;
        assert_eq!(method, "sendMessage");
        respond(socket, 400, r#"{"ok":false,"error_code":400}"#, 0).await;
    };
    let (receipt, ()) = tokio::join!(plugin.send(&delivery), mock);
    let receipt = receipt.unwrap();
    assert_eq!(receipt.disposition, SendDisposition::Uncertain);
    assert_eq!(receipt.remote_id.as_deref(), Some("41"));
}

#[tokio::test]
async fn changing_admission_scrubs_existing_previews_and_discovers_excluded_rooms_without_details()
{
    let mut stored = managed_bot("discovery-privacy", "https://api.telegram.org");
    stored.config.enabled = false;
    let (plugin, host, _) = configured_plugin(&stored);
    let key = stream_key(&stored.config.id, &stored.config.connection);
    let mut stream = Stream::default();
    stream
        .append(
            &[
                anonymous_update(1, -8, "allowed preview"),
                anonymous_update(2, -9, "excluded preview"),
            ],
            10,
            None,
        )
        .unwrap();
    assert_eq!(
        stream.rooms["-9"].details.last_sender_id.as_deref(),
        Some("channel:-99")
    );
    plugin.write_record(&key, &stream).await.unwrap();
    let snapshot = plugin.bot_registry().await.unwrap();
    assert!(Arc::ptr_eq(
        &snapshot,
        &plugin.bot_registry().await.unwrap()
    ));
    let mut edit = stored.config;
    edit.chat_access.chat_ids.remove("-9");
    plugin
        .save_managed_bot(1, edit.clone(), None)
        .await
        .unwrap();
    assert_eq!(host.secret_reads.load(Ordering::Relaxed), 0);
    assert_eq!(plugin.bot_registry().await.unwrap().revision, 2);

    let mut stream: Stream = plugin.read_record(&key).await.unwrap();
    assert_eq!(stream.floor, 0);
    assert_eq!(
        stream
            .updates
            .iter()
            .map(|row| row.update_id)
            .collect::<Vec<_>>(),
        [1]
    );
    assert_eq!(stream.rooms["-8"].details.last_text, "allowed preview");
    assert_eq!(stream.rooms["-9"].first_seen_ms, 10);
    stream
        .append(
            &[anonymous_update(3, -9, "new excluded text")],
            20,
            Some(&edit.chat_access),
        )
        .unwrap();
    let room = serde_json::to_value(&stream.rooms["-9"]).unwrap();
    assert_eq!(
        room,
        json!({"chat_id":"-9","kind":"group","title":"Team","first_seen_ms":10,"last_seen_ms":20})
    );
    assert_eq!(stream.updates.len(), 1);
    assert_eq!(stream.offset, Some(4));
}

#[tokio::test]
async fn webhook_probe_reports_active_inactive_and_unknown() {
    let (peer, base) = peer().await;
    let id = "webhook-probe";
    let (plugin, _, _) = configured_plugin(&managed_bot(id, &base));
    for (status, payload, active, expected) in [
        (
            200,
            json!({"ok":true,"result":{"url":"https://fixture.invalid","pending_update_count":3}}),
            Some(true),
            "active",
        ),
        (
            200,
            json!({"ok":true,"result":{"url":"","pending_update_count":0}}),
            Some(false),
            "inactive",
        ),
        (503, json!({"ok":false,"error_code":503}), None, "unknown"),
    ] {
        let mock = async {
            let mut seen = std::collections::BTreeSet::new();
            for _ in 0..2 {
                let (socket, method, _) = request(&peer).await;
                assert!(seen.insert(method.clone()));
                match method.as_str() {
                    "getMe" => {
                        let response =
                            json!({"ok":true,"result":{"id":4242,"username":FIXTURE_ACCOUNT}});
                        respond(socket, 200, &response.to_string(), 0).await;
                    }
                    "getWebhookInfo" => respond(socket, status, &payload.to_string(), 0).await,
                    _ => panic!("unexpected Telegram probe {method}"),
                }
            }
        };
        let (result, ()) = tokio::join!(
            plugin.verify_bot(BotSelection {
                bot_id: Some(id.into())
            }),
            mock
        );
        let result = result.unwrap();
        let report = result.output.unwrap();
        assert_eq!(report["webhook_status"], expected);
        assert_eq!(report["webhook_active"], json!(active));
        if active.is_none() {
            assert!(report["pending_updates"].is_null());
            assert_eq!(report["webhook_warning"], "Telegram getWebhookInfo failed");
            assert!(result.summary.contains("Webhook status is unknown"));
            assert!(result.summary.contains("getWebhookInfo probe failed"));
        } else {
            assert_eq!(
                report["pending_updates"],
                payload["result"]["pending_update_count"]
            );
            assert!(report["webhook_warning"].is_null());
        }
    }
}
