use super::*;
use agena_api::resource::auth::{
    AuthFlowKind, CredentialLifecycleState, OAuthCallbackMode, ProviderStudioValidationField,
    ProviderStudioValidationProblem, PublicAuthFlowStep,
};
use reqwest::StatusCode;
use serde_json::{Value, from_value, json};
use std::process::Command;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[test]
fn only_local_server_addresses_bypass_proxies() {
    for host in [
        "127.0.0.1",
        "127.8.9.10",
        "0.0.0.0",
        "[::1]",
        "[::]",
        "[::ffff:127.0.0.1]",
        "localhost",
        "LOCALHOST.",
        "agena.localhost",
    ] {
        assert!(
            is_local_server(&url::Url::parse(&format!("http://{host}:3210")).unwrap()),
            "{host}"
        );
    }
    for host in [
        "agena.example",
        "localhost.example",
        "notlocalhost",
        "192.168.1.2",
        "10.0.0.1",
        "[fd00::1]",
        "[::ffff:192.168.1.2]",
    ] {
        assert!(
            !is_local_server(&url::Url::parse(&format!("http://{host}:3210")).unwrap()),
            "{host}"
        );
    }
}

struct Fixture {
    url: String,
    requests: Arc<std::sync::Mutex<Vec<String>>>,
    request_bodies: Arc<std::sync::Mutex<Vec<Vec<u8>>>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Fixture {
    async fn new(address: &str, identity: &'static str, body: Option<&str>) -> Self {
        Self::serve(address, identity, StatusCode::OK, body).await
    }

    async fn serve(
        address: &str,
        identity: &'static str,
        status: StatusCode,
        response_body: Option<&str>,
    ) -> Self {
        let listener = tokio::net::TcpListener::bind(address).await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let response_body = response_body.map(Arc::<str>::from);
        let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
        let captured = requests.clone();
        let request_bodies = Arc::new(std::sync::Mutex::new(Vec::new()));
        let captured_bodies = request_bodies.clone();
        let task = tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let captured = captured.clone();
                let captured_bodies = captured_bodies.clone();
                let response_body = response_body.clone();
                tokio::spawn(async move {
                    let mut bytes = Vec::new();
                    while !bytes.ends_with(b"\r\n\r\n") {
                        bytes.push(socket.read_u8().await.unwrap());
                        assert!(bytes.len() < 16384);
                    }
                    let headers = String::from_utf8(bytes).unwrap();
                    let length = headers
                        .lines()
                        .find_map(|line| {
                            let (name, value) = line.split_once(':')?;
                            name.eq_ignore_ascii_case("content-length")
                                .then(|| value.trim().parse::<usize>().unwrap())
                        })
                        .unwrap_or(0);
                    let mut body = vec![0; length];
                    socket.read_exact(&mut body).await.unwrap();
                    captured.lock().unwrap().push(headers.clone());
                    captured_bodies.lock().unwrap().push(body.clone());
                    let target = headers
                        .lines()
                        .next()
                        .unwrap()
                        .split_whitespace()
                        .nth(1)
                        .unwrap();
                    let body = if target.ends_with("/auth/session") {
                        assert_eq!(
                            serde_json::from_slice::<serde_json::Value>(&body).unwrap()["password"],
                            "test-password"
                        );
                        r#"{"token":"test-token"}"#.to_owned()
                    } else if target.contains("/changes/stream") {
                        ": ready\n\n".to_owned()
                    } else if target.ends_with("/operator/tools") {
                        assert!(
                            headers
                                .to_ascii_lowercase()
                                .contains("authorization: bearer test-token")
                        );
                        "[]".to_owned()
                    } else if let Some(body) = response_body {
                        body.to_string()
                    } else {
                        serde_json::json!({
                            "status": "ok", "generation": 1,
                            "loaded_at": "2026-10-25T00:00:00Z", "database_connected": true,
                            "server": { "instance_id": identity, "id": uuid::Uuid::nil(),
                                "pid": 123, "started_at": "2026-10-25T00:00:00Z",
                                "protocol_version": agena_api::PROTOCOL_VERSION }
                        })
                        .to_string()
                    };
                    socket.write_all(format!(
                        "HTTP/1.1 {} {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        status.as_u16(),
                        status.canonical_reason().unwrap_or_default(),
                        body.len()
                    ).as_bytes()).await.unwrap();
                });
            }
        });
        Self {
            url,
            requests,
            request_bodies,
            task,
        }
    }

    fn assert_requests(&self, expected: &[(&str, Option<Value>)]) {
        let headers = self.requests.lock().unwrap();
        let bodies = self.request_bodies.lock().unwrap();
        assert_eq!(headers.len(), expected.len());
        assert_eq!(bodies.len(), expected.len());
        for ((headers, body), (request_line, expected_body)) in
            headers.iter().zip(bodies.iter()).zip(expected)
        {
            assert_eq!(
                headers.lines().next().unwrap(),
                format!("{request_line} HTTP/1.1")
            );
            match expected_body {
                Some(expected_body) => {
                    assert_eq!(
                        &serde_json::from_slice::<Value>(body).unwrap(),
                        expected_body
                    );
                }
                None => assert!(body.is_empty(), "{request_line} sent a body"),
            }
        }
    }
}

async fn child(mode: &str, urls: &str, proxy: &str) {
    // Proxy environment is process-global. Isolate it in a child instead of
    // racing unsafe set_var calls against concurrent Rust tests.
    let mut command = Command::new(std::env::current_exe().unwrap());
    command.args([
        "--exact",
        "http::tests::proxy_environment_child",
        "--ignored",
        "--nocapture",
    ]);
    for name in [
        "http_proxy",
        "HTTP_PROXY",
        "https_proxy",
        "HTTPS_PROXY",
        "all_proxy",
        "ALL_PROXY",
    ] {
        command.env(name, proxy);
    }
    command
        .env_remove("no_proxy")
        .env_remove("NO_PROXY")
        .env("AGENA_CLIENT_TEST_MODE", mode)
        .env("AGENA_CLIENT_TEST_URLS", urls);
    let output = tokio::task::spawn_blocking(move || command.output().unwrap())
        .await
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[tokio::test]
async fn operator_invocation_transmits_sandbox_mode_separately_from_tool_input() {
    let fixture = Fixture::new("127.0.0.1:0", "sandbox-mode", Some("{}")).await;
    let client = AgenaClient::new(&fixture.url).unwrap();
    client
        .invoke_operator_tool_with_sandbox(
            42,
            "agena.fs.read",
            Some(serde_json::json!({"file_path": "input"})),
            false,
        )
        .await
        .unwrap();
    client
        .invoke_operator_tool(42, "agena.fs.read", None)
        .await
        .unwrap();
    let bodies = fixture.request_bodies.lock().unwrap();
    let direct: serde_json::Value = serde_json::from_slice(&bodies[0]).unwrap();
    assert_eq!(direct["sandbox_enabled"], false);
    assert_eq!(direct["input"], serde_json::json!({"file_path": "input"}));
    let ordinary: serde_json::Value = serde_json::from_slice(&bodies[1]).unwrap();
    assert_eq!(ordinary["sandbox_enabled"], true);
}

#[tokio::test]
async fn local_auth_api_and_live_streams_bypass_proxy_but_remote_servers_use_it() {
    let local = Fixture::new("127.0.0.1:0", "local", None).await;
    let proxy = Fixture::new("127.0.0.1:0", "proxy", None).await;
    let localhost = local.url.replace("127.0.0.1", "localhost");
    child("local", &format!("{}|{localhost}", local.url), &proxy.url).await;
    assert_eq!(local.requests.lock().unwrap().len(), 8);
    assert!(proxy.requests.lock().unwrap().is_empty());
    child(
        "remote",
        "http://agena-remote.fixture.invalid:3210",
        &proxy.url,
    )
    .await;
    assert_eq!(proxy.requests.lock().unwrap().len(), 1);
    assert!(
        proxy.requests.lock().unwrap()[0]
            .starts_with("GET http://agena-remote.fixture.invalid:3210/api/v1/health ")
    );
}

#[tokio::test]
async fn empty_and_invalid_health_responses_include_server_context() {
    for (body, expected) in [
        (" \r\n", "empty response"),
        ("<html>proxy error</html>", "invalid JSON"),
    ] {
        let local = Fixture::new("127.0.0.1:0", "local", Some(body)).await;
        child(expected, &local.url, "http://127.0.0.1:9").await;
    }
}

#[tokio::test]
async fn explicit_list_refresh_revalidates_even_with_a_live_revision_lease() {
    let server = Fixture::new(
        "127.0.0.1:0",
        "unused",
        Some(r#"{"items":[],"page":{"returned":0,"has_more":true,"next_cursor":"next"}}"#),
    )
    .await;
    let client = AgenaClient::new(&server.url).unwrap();
    let resource = "workspace:1:sessions";
    let url = format!("{}/api/v1/sessions?workspace_id=1", server.url);
    {
        let mut reads = client.reads.lock().await;
        reads.global_live_users.store(1, Ordering::Release);
        reads.checked_at = Some(Instant::now());
        reads.versions.insert(resource.to_owned(), "old".to_owned());
        reads.remember(
            format!("{resource}\n{url}"),
            CachedRead {
                resource: resource.to_owned(),
                token: "old".to_owned(),
                etag: "\"old\"".to_owned(),
                value: serde_json::json!({"items":[],"page":{"returned":0,"has_more":false}}),
                bytes: 64,
                used: 0,
                generation: 0,
            },
        );
    }
    let cached: serde_json::Value = client
        .conditional_json(
            resource,
            client.endpoint("/api/v1/sessions?workspace_id=1"),
            false,
        )
        .await
        .unwrap();
    assert_eq!(cached["page"]["has_more"], false);
    assert!(server.requests.lock().unwrap().is_empty());
    let fresh: serde_json::Value = client
        .conditional_json(
            resource,
            client.endpoint("/api/v1/sessions?workspace_id=1"),
            true,
        )
        .await
        .unwrap();
    assert_eq!(fresh["page"]["has_more"], true);
    let requests = server.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert!(
        requests[0]
            .to_ascii_lowercase()
            .contains("if-none-match: \"old\"")
    );
}

#[tokio::test]
async fn conversation_reads_do_not_trust_a_project_global_stream() {
    for resource in ["session:6:state", "session:6:parts", "part:8"] {
        let server = Fixture::new("127.0.0.1:0", "unused", Some(r#"{"state":"completed"}"#)).await;
        let client = AgenaClient::new(&server.url).unwrap();
        let url = client.endpoint("/api/v1/sessions/6/state");
        {
            let mut reads = client.reads.lock().await;
            reads.global_live_users.store(1, Ordering::Release);
            reads.checked_at = Some(Instant::now());
            reads.versions.insert(resource.to_owned(), "old".to_owned());
            reads.remember(
                format!("{resource}\n{url}"),
                CachedRead {
                    resource: resource.to_owned(),
                    token: "old".to_owned(),
                    etag: "\"old\"".to_owned(),
                    value: serde_json::json!({"state":"running"}),
                    bytes: 64,
                    used: 0,
                    generation: 0,
                },
            );
        }
        // A live global/project feed deliberately omits workspace-free Bot
        // sessions. An explicit read must not reuse their stale cached body.
        let fresh: serde_json::Value = client.conditional_json(resource, url, false).await.unwrap();
        assert_eq!(fresh["state"], "completed", "stale body for {resource}");
        let requests = server.requests.lock().unwrap();
        assert_eq!(requests.len(), 1);
        assert!(
            requests[0]
                .to_ascii_lowercase()
                .contains("if-none-match: \"old\"")
        );
    }
}

#[tokio::test]
#[ignore = "invoked by proxy tests in a process with isolated environment"]
async fn proxy_environment_child() {
    let mode = std::env::var("AGENA_CLIENT_TEST_MODE").unwrap();
    let urls = std::env::var("AGENA_CLIENT_TEST_URLS").unwrap();
    for url in urls.split('|') {
        if mode == "local" {
            let client = AgenaClient::connect_server(url, None, Some("test-password"))
                .await
                .unwrap();
            assert_eq!(
                client.operator_tools().await.unwrap(),
                serde_json::json!([])
            );
            let mut subscription = client
                .stream_changes(agena_api::Scope::Global)
                .await
                .unwrap();
            subscription.close();
        } else if mode == "remote" {
            assert_eq!(
                AgenaClient::new(url)
                    .unwrap()
                    .server_identity()
                    .await
                    .unwrap()
                    .instance_id,
                "proxy"
            );
        } else {
            let error = AgenaClient::new(url)
                .unwrap()
                .health()
                .await
                .unwrap_err()
                .operator_diagnostic();
            assert!(error.contains(&mode), "{error}");
            assert!(error.contains("server API"), "{error}");
            assert!(error.contains("200 OK"), "{error}");
            assert!(
                !error.contains("<html>"),
                "response content must stay private: {error}"
            );
        }
    }
}

#[test]
fn attachment_download_names_prefer_utf8_and_keep_literal_plus() {
    assert_eq!(
        download_filename(
            "attachment; filename=\"fallback.txt\"; filename*=UTF-8''%E5%90%91%E6%97%A5%E8%91%B5%20a+b.txt"
        ),
        Some("向日葵 a+b.txt".into())
    );
    assert_eq!(
        download_filename("inline; filename=\"safe.txt\"; filename*=UTF-8''%ZZ"),
        Some("safe.txt".into())
    );
    assert_eq!(
        download_filename("attachment; filename*=UTF-8''..%2Fprivate.txt"),
        Some("private.txt".into())
    );
    assert_eq!(
        download_filename("attachment; filename=\"x.txt\""),
        Some("x.txt".into())
    );
    assert!(sanitize_download_filename(&format!("{}.pdf", "文件".repeat(200))).len() <= 200);
}

#[tokio::test]
async fn session_media_download_limits_reject_before_the_response_body_finishes() {
    // Keep each response unfinished until the client returns. A client that
    // buffers the whole body before checking its limit would time out here.
    for (framing, prefix, limit, expected) in [
        ("Content-Length: 9\r\n".to_owned(), "", 8, "8 byte"),
        (
            "Transfer-Encoding: chunked\r\n".to_owned(),
            "5\r\n12345\r\n",
            4,
            "4 byte",
        ),
        (
            format!("Content-Length: {}\r\n", MAX_BINARY_RESPONSE_BYTES + 1),
            "",
            usize::MAX,
            "100 MiB",
        ),
    ] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (release, held) = tokio::sync::oneshot::channel::<()>();
        let mut server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                request.push(socket.read_u8().await.unwrap());
                assert!(request.len() < 16_384);
            }
            socket
                .write_all(
                    format!("HTTP/1.1 200 OK\r\n{framing}Connection: close\r\n\r\n{prefix}")
                        .as_bytes(),
                )
                .await
                .unwrap();
            let _ = held.await;
            request
        });
        let client = AgenaClient::new(format!("http://{address}")).unwrap();
        let result = tokio::time::timeout(
            Duration::from_secs(2),
            client.download_session_media_file_with_limit(23, "agena:media:v1:opaque", limit),
        )
        .await;
        let _ = release.send(());
        match tokio::time::timeout(Duration::from_secs(2), &mut server).await {
            Ok(joined) => {
                joined.expect("media response fixture failed");
            }
            Err(_) => {
                server.abort();
                let _ = server.await;
                panic!("unfinished media response fixture did not stop");
            }
        }
        let error = result
            .expect("limit was checked only after consuming the entire body")
            .unwrap_err();
        assert!(
            matches!(error, ClientError::Protocol(ref message) if message.contains(expected)),
            "{error:?}"
        );
    }
}

#[tokio::test]
async fn session_media_download_limit_keeps_auth_opaque_query_and_safe_filename() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = Vec::new();
        while !request.ends_with(b"\r\n\r\n") {
            request.push(socket.read_u8().await.unwrap());
            assert!(request.len() < 16_384);
        }
        socket.write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nContent-Disposition: attachment; filename*=UTF-8''..%2Fsafe%2Bname.bin\r\nConnection: close\r\n\r\n3\r\nabc\r\n2\r\nde\r\n0\r\n\r\n").await.unwrap();
        String::from_utf8(request).unwrap()
    });
    let client = AgenaClient::new(format!("http://{address}"))
        .unwrap()
        .with_bearer_token("media-test-token")
        .unwrap();
    let reference = "agena:media:v1:opaque+selector";
    let (filename, bytes) = client
        .download_session_media_file_with_limit(23, reference, 5)
        .await
        .unwrap();
    assert_eq!(filename, "safe+name.bin");
    assert_eq!(bytes, b"abcde");
    let request = server.await.unwrap();
    assert!(
        request
            .to_ascii_lowercase()
            .contains("authorization: bearer media-test-token\r\n")
    );
    let target = request
        .lines()
        .next()
        .unwrap()
        .split_whitespace()
        .nth(1)
        .unwrap();
    let url = url::Url::parse(&format!("http://{address}{target}")).unwrap();
    assert_eq!(url.path(), "/api/v1/sessions/23/media");
    let query = url
        .query_pairs()
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect::<Vec<_>>();
    assert_eq!(query, vec![("path".to_owned(), reference.to_owned())]);
}

#[tokio::test]
async fn inline_ui_human_export_expands_body_references_but_raw_sdk_reads_preserve_them() {
    use agena_domain::{
        ContentChunk, ContentCursor, ContentKind, ContentPage, ContentPayload, ContentRef,
        ContentResource, ContentState, InlineDocument,
    };
    let reference = "ui_123_0123456789abcdef0123456789abcdef";
    let marker = format!("```inline-ui\n{reference}\n```");
    let document = InlineDocument::from_value(serde_json::json!({"version":1,"blocks":[{"type":"paragraph","id":"fact","text":"Exact embedded content"}]})).unwrap();
    let original = format!("Before\n\n{marker}\n\nAfter\n\n````\n{marker}\n````\n");
    let cursor = ContentCursor {
        epoch: uuid::Uuid::new_v4(),
        sequence: original.len() as u64,
    };
    let id = agena_domain::ContentId::new();
    let page = ContentPage {
        inline_ui: Some([(reference.into(), document.clone())].into()),
        resource: ContentResource {
            resource_id: id,
            owner_session_id: 1,
            part_id: 2,
            kind: ContentKind::Text,
            state: ContentState::Complete,
            cursor,
            committed_cursor: cursor,
            total_bytes: Some(cursor.sequence),
            dropped_bytes: 0,
            dropped_packets: 0,
            committed_dropped_bytes: 0,
            committed_dropped_packets: 0,
            retained_ranges: vec![],
            capture_error: None,
        },
        chunks: vec![ContentChunk {
            cursor,
            captured_at_ms: 0,
            payload: ContentPayload::Text {
                text: original.clone(),
            },
        }],
        next_cursor: cursor,
        has_more: false,
        gap: false,
    };
    let response = Box::leak(serde_json::to_string(&page).unwrap().into_boxed_str());
    let server = Fixture::new("127.0.0.1:0", "inline-ui", Some(response)).await;
    let client = AgenaClient::new(&server.url).unwrap();
    let source = ContentRef {
        resource_id: id,
        kind: ContentKind::Text,
    };
    let mut raw = Vec::new();
    client
        .write_content_text(1, &source, &mut raw)
        .await
        .unwrap();
    assert_eq!(String::from_utf8(raw).unwrap(), original);
    let mut human = Vec::new();
    client
        .write_reply_content_text(1, &source, &mut human)
        .await
        .unwrap();
    let human = String::from_utf8(human).unwrap();
    assert_eq!(
        human,
        format!(
            "Before\n\n{}\n\nAfter\n\n````\n{marker}\n````\n",
            document.to_markdown()
        )
    );
    let part = agena_api::part::PartResource {
        part_id: 2,
        kind: "text".into(),
        role: "assistant".into(),
        content: serde_json::json!({"resources":[source]}),
        ..Default::default()
    };
    let mut part_copy = Vec::new();
    client
        .write_reply_part_text(1, &part, &mut part_copy)
        .await
        .unwrap();
    assert_eq!(String::from_utf8(part_copy).unwrap(), human);
}

#[tokio::test]
async fn model_catalog_client_returns_the_public_contract() {
    let server = Fixture::new(
        "127.0.0.1:0",
        "catalog",
        Some(
            r#"{
        "summary": {"model_count": 1},
        "items": [{"model_id":"fixture-model","source":"generated","input":["text"],
            "thinking_modes":{"default":"high","high":{"strategy":"effort","effort":"high"}}}],
        "total":1,"offset":0,"limit":50
    }"#,
        ),
    )
    .await;
    let client = AgenaClient::new(&server.url).unwrap();
    let page: agena_api::resource::ModelCatalogListResponse = client
        .model_catalog("fixture model", Some("fixture"), 0, 50)
        .await
        .unwrap();
    assert_eq!(page.items[0].model_id, "fixture-model");
    assert_eq!(page.items[0].thinking_modes.default.mode(), Some("high"));
    assert!(page.available_origins.is_empty());
    let requests = server.requests.lock().unwrap();
    assert!(requests[0].contains("q=fixture+model"));
    assert!(requests[0].contains("origin=fixture"));
    assert!(requests[0].contains("limit=50"));
}

#[tokio::test]
async fn malformed_catalog_remains_a_client_decode_error() {
    let server = Fixture::new("127.0.0.1:0", "catalog", Some(r#"{"items":[]}"#)).await;
    let client = AgenaClient::new(&server.url).unwrap();
    assert!(client.model_catalog("", None, 0, 50).await.is_err());
}

/// One-response fixture for the JSON decoding boundary, including error HTTP
/// statuses and oversized declared lengths without allocating an oversized body.
async fn json_decoder_response(
    status: reqwest::StatusCode,
    body: &str,
    declared_length: Option<usize>,
) -> reqwest::Response {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let response = format!(
        "HTTP/1.1 {} Fixture\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        status.as_u16(),
        declared_length.unwrap_or(body.len()),
    );
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = Vec::new();
        while !request.ends_with(b"\r\n\r\n") {
            request.push(socket.read_u8().await.unwrap());
            assert!(request.len() < 16384);
        }
        // The oversized-length fixture may close as soon as it reads headers.
        let _ = socket.write_all(response.as_bytes()).await;
    });
    reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .get(format!("http://{address}/"))
        .send()
        .await
        .unwrap()
}

#[tokio::test]
async fn typed_json_decoder_preserves_duplicate_field_compatibility() {
    let client = AgenaClient::new("http://127.0.0.1:1").unwrap();
    let response = json_decoder_response(
        reqwest::StatusCode::OK,
        r#"{
        "summary":{"model_count":1}, "total":1, "offset":0, "limit":50,
        "items":[{"model_id":"earlier","model_id":"last","source":"cache"}]
    }"#,
        None,
    )
    .await;
    let page: agena_api::resource::ModelCatalogListResponse =
        client.parse_json(response).await.unwrap();
    assert_eq!(page.items[0].model_id, "last");
    assert!(page.available_origins.is_empty());
}

#[tokio::test]
async fn typed_json_decoder_preserves_syntax_and_schema_error_categories() {
    let client = AgenaClient::new("http://127.0.0.1:1").unwrap();
    for (body, expected) in [
        (" \r\n", "empty response"),
        ("<html>private-fixture</html>", "invalid JSON"),
        // A typed decoder can fail on summary before discovering the invalid
        // remainder; the established error category must still be Protocol.
        (r#"{"summary":true,"items":]}"#, "invalid JSON"),
    ] {
        let response = json_decoder_response(reqwest::StatusCode::OK, body, None).await;
        let error = client
            .parse_json::<agena_api::resource::ModelCatalogListResponse>(response)
            .await
            .unwrap_err();
        match error {
            ClientError::Protocol(message) => {
                assert!(message.contains("server API"));
                assert!(message.contains("HTTP 200"));
                assert!(message.contains(expected));
                assert!(!message.contains("private-fixture"));
            }
            other => panic!("wrong JSON protocol error: {other:?}"),
        }
    }
    let response = json_decoder_response(reqwest::StatusCode::OK, r#"{"items":[]}"#, None).await;
    assert!(matches!(
        client
            .parse_json::<agena_api::resource::ModelCatalogListResponse>(response)
            .await
            .unwrap_err(),
        ClientError::Decode(_)
    ));
}

#[tokio::test]
async fn typed_json_decoder_preserves_api_error_envelope_and_response_limit() {
    let client = AgenaClient::new("http://127.0.0.1:1").unwrap();
    let expected = agena_api::error::ApiError::bad_request("The request is invalid.");
    let body = serde_json::to_string(&expected).unwrap();
    let response = json_decoder_response(reqwest::StatusCode::BAD_REQUEST, &body, None).await;
    match client
        .parse_json::<agena_api::resource::ModelCatalogListResponse>(response)
        .await
        .unwrap_err()
    {
        ClientError::Api(actual) => assert_eq!(actual, expected),
        other => panic!("wrong structured API error: {other:?}"),
    }

    let response = json_decoder_response(
        reqwest::StatusCode::FORBIDDEN,
        r#"{"access_token":"private-fixture"}"#,
        None,
    )
    .await;
    match client
        .parse_json::<agena_api::resource::ModelCatalogListResponse>(response)
        .await
        .unwrap_err()
    {
        ClientError::Protocol(message) => {
            assert!(message.contains("HTTP 403"));
            assert!(message.contains("shared API envelope"));
            assert!(!message.contains("private-fixture"));
        }
        other => panic!("wrong opaque error response: {other:?}"),
    }

    let response = json_decoder_response(
        reqwest::StatusCode::OK,
        "{}",
        Some(MAX_JSON_RESPONSE_BYTES + 1),
    )
    .await;
    assert!(
        matches!(client.parse_json::<agena_api::resource::ModelCatalogListResponse>(response)
        .await.unwrap_err(), ClientError::Protocol(message) if message.contains("64 MiB limit"))
    );
}

#[tokio::test]
async fn typed_json_decoder_rejects_overflow_numbers_in_unknown_fields() {
    let body = r#"{
        "summary":{"model_count":0}, "items":[], "total":0, "offset":0,
        "limit":50, "future_field":1e9999
    }"#;
    // A directly derived DTO skips unknown values through IgnoredAny. It
    // therefore accepts this document, whereas our established complete-JSON
    // boundary rejects an out-of-range number anywhere in the response.
    let direct: agena_api::resource::ModelCatalogListResponse = serde_json::from_str(body).unwrap();
    assert_eq!(direct.total, 0);

    let client = AgenaClient::new("http://127.0.0.1:1").unwrap();
    let response = json_decoder_response(reqwest::StatusCode::OK, body, None).await;
    match client
        .parse_json::<agena_api::resource::ModelCatalogListResponse>(response)
        .await
        .unwrap_err()
    {
        ClientError::Protocol(message) => {
            assert!(message.contains("server API returned invalid JSON"));
            assert!(message.contains("number out of range"));
        }
        other => panic!("unknown numeric field bypassed JSON validation: {other:?}"),
    }
}

#[tokio::test]
async fn permission_commands_preserve_the_contract_through_the_shared_endpoint() {
    use agena_api::commands::{
        Command as ApiCommand, ReplacePermissionRuleParams, UpsertPermissionRuleParams,
    };
    let server = Fixture::new("127.0.0.1:0", "unused", Some(r#"{"result":"permission_rule","data":{"id":7,"action_key":"tool:read","subject_kind":"tool","mode":"allow","scope":"session","source":"user","created_at":"2026-10-31T00:00:00Z","updated_at":"2026-10-31T00:00:00Z"}}"#)).await;
    let client = AgenaClient::new(&server.url).unwrap();
    let minimal = serde_json::json!({"mode":"ask"});
    let replacement = serde_json::json!({"tool_name":"read","qualifier":"","scope":"session","session_id":7,"mode":"allow"});
    let first = ApiCommand::UpsertPermissionRule(
        serde_json::from_value::<UpsertPermissionRuleParams>(minimal.clone()).unwrap(),
    );
    let second = ApiCommand::ReplacePermissionRule(ReplacePermissionRuleParams {
        rule_id: 7,
        rule: serde_json::from_value(replacement).unwrap(),
    });
    let result = client.command(first.clone()).await.unwrap();
    assert!(matches!(result, CommandResult::PermissionRule(rule) if rule.id == 7));
    client.command(second.clone()).await.unwrap();
    let requests = server.requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert!(
        requests
            .iter()
            .all(|request| request.starts_with("POST /api/v1/commands "))
    );
    let bodies = server.request_bodies.lock().unwrap();
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&bodies[0]).unwrap(),
        serde_json::to_value(first).unwrap()
    );
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&bodies[1]).unwrap(),
        serde_json::to_value(second).unwrap()
    );
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&bodies[0]).unwrap()["params"],
        minimal
    );
}

#[tokio::test]
async fn provider_model_listings_take_encoded_provider_ids() {
    let providers = Fixture::new(
        "127.0.0.1:0",
        "unused",
        Some(r#"[{"provider_id":"fixture","auth_method":"core.api_key","adapters":[{"adapter_id":"anthropic","enabled":true,"configured_model_count":1}]}]"#),
    )
    .await;
    let response = AgenaClient::new(&providers.url)
        .unwrap()
        .list_providers()
        .await
        .unwrap();
    assert_eq!(response.len(), 1);
    assert_eq!(response[0].provider_id, "fixture");
    assert_eq!(response[0].adapters[0].configured_model_count, 1);
    providers.assert_requests(&[("GET /api/v1/providers", None)]);

    let provider_id = "fixture/开发 ?#%+";
    let models_wire = json!({
        "provider_id": provider_id,
        "models": [{"provider_id": provider_id, "id": "example-model"}]
    });
    let models = Fixture::new("127.0.0.1:0", "unused", Some(&models_wire.to_string())).await;
    let response = AgenaClient::new(&models.url)
        .unwrap()
        .list_provider_models(provider_id)
        .await
        .unwrap();
    assert_eq!(response.provider_id, provider_id);
    assert_eq!(response.models[0].id, "example-model");
    models.assert_requests(&[(
        "GET /api/v1/providers/fixture%2F%E5%BC%80%E5%8F%91%20%3F%23%25%2B/models",
        None,
    )]);

    let adapters_wire = json!({
        "provider_id": provider_id,
        "adapters": [{"adapter_id": "anthropic", "enabled": false, "models": models_wire["models"]}]
    });
    let adapters = Fixture::new("127.0.0.1:0", "unused", Some(&adapters_wire.to_string())).await;
    let client = AgenaClient::new(&adapters.url).unwrap();
    let saved = client
        .list_saved_provider_adapter_models(
            provider_id,
            &SavedProviderAdapterModelsRequest {
                adapter_ids: vec!["anthropic".into()],
            },
        )
        .await
        .unwrap();
    let configured = client
        .list_configured_provider_adapter_models(provider_id)
        .await
        .unwrap();
    for response in [saved, configured] {
        assert_eq!(response.provider_id, provider_id);
        assert_eq!(response.adapters[0].adapter_id, "anthropic");
        assert!(!response.adapters[0].enabled);
        assert_eq!(response.adapters[0].models[0].id, "example-model");
    }
    adapters.assert_requests(&[
        (
            "POST /api/v1/providers/fixture%2F%E5%BC%80%E5%8F%91%20%3F%23%25%2B/models",
            Some(json!({"adapter_ids": ["anthropic"]})),
        ),
        (
            "GET /api/v1/providers/fixture%2F%E5%BC%80%E5%8F%91%20%3F%23%25%2B/configured-models",
            None,
        ),
    ]);
}

#[tokio::test]
async fn new_business_operations_need_no_http_client_dispatch_branch() {
    use agena_api::business::{BotListQuery, BusinessCommand, BusinessQuery};
    let server = Fixture::new(
        "127.0.0.1:0",
        "unused",
        Some(r#"{"result":"data","data":{"items":[]}}"#),
    )
    .await;
    let client = AgenaClient::new(&server.url).unwrap();
    assert!(matches!(
        client
            .query(BusinessQuery::ListBots(BotListQuery {
                include_archived: true
            }))
            .await
            .unwrap(),
        QueryResult::Data(_)
    ));
    assert!(matches!(
        client
            .command(BusinessCommand::DismissNotification {
                notification_id: "notice".into()
            })
            .await
            .unwrap(),
        CommandResult::Data(_)
    ));
    let bodies = server.request_bodies.lock().unwrap();
    let query: serde_json::Value = serde_json::from_slice(&bodies[0]).unwrap();
    let command: serde_json::Value = serde_json::from_slice(&bodies[1]).unwrap();
    assert_eq!(query["params"]["params"]["include_archived"], true);
    assert_eq!(command["params"]["params"]["notification_id"], "notice");
}

#[tokio::test]
async fn aws_profiles_are_typed_and_keep_missing_field_defaults_and_decode_errors() {
    for (wire, expected) in [
        (
            r#"{"profiles":["default","开发"]}"#,
            vec!["default", "开发"],
        ),
        ("{}", Vec::new()),
    ] {
        let server = Fixture::new("127.0.0.1:0", "unused", Some(wire)).await;
        let client = AgenaClient::new(&server.url).unwrap();
        let response = client.list_aws_profile_names().await.unwrap();
        assert_eq!(response.profiles, expected);
        server.assert_requests(&[("GET /api/v1/providers/aws-profiles", None)]);
    }
    for wire in [r#"{"profiles":null}"#, r#"{"profiles":[12]}"#] {
        let server = Fixture::new("127.0.0.1:0", "unused", Some(wire)).await;
        let client = AgenaClient::new(&server.url).unwrap();
        assert!(matches!(
            client.list_aws_profile_names().await,
            Err(ClientError::Decode(_))
        ));
    }
}

#[tokio::test]
async fn patch_settings_returns_the_shared_edit_response() {
    let server = Fixture::new("127.0.0.1:0", "unused", Some(r#"{"config_path":"/fixture/config.json","config_found":true,"operation":"patch","dry_run":true,"changed":true,"created":false,"deleted":false,"validated":true,"reload_requested":false,"reload_required":true,"previous":{"enabled":false},"current":{"enabled":true}}"#)).await;
    let client = AgenaClient::new(&server.url).unwrap();
    let response = client
        .patch_settings(
            "providers",
            serde_json::json!({"enabled":true}),
            true,
            false,
        )
        .await
        .unwrap();
    assert_eq!(response.operation, "patch");
    assert!(response.before_revision.is_empty() && response.after_revision.is_empty());
    assert!(response.reload.is_none() && response.path.is_none());
    assert!(response.dry_run && response.reload_required);
    assert_eq!(response.current, serde_json::json!({"enabled":true}));
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&server.request_bodies.lock().unwrap()[0])
            .unwrap(),
        serde_json::json!({
            "path":"providers", "changes":{"enabled":true}, "dry_run":true, "validate":true, "reload":false
        })
    );
    assert!(server.requests.lock().unwrap()[0].starts_with("PATCH /api/v1/settings "));
}

#[tokio::test]
async fn provider_auth_methods_decode_registered_descriptors() {
    let server = Fixture::new(
        "127.0.0.1:0",
        "unused",
        Some(
            r#"{
        "methods": [{
            "id": "acme.sso",
            "display_name": "Example SSO",
            "description": "Sign in to Example",
            "owner_plugin": "acme.sso",
            "requires_credential": true,
            "config_schema": {"version": 1, "root": {
                "id": "root", "path": "", "title": "Settings", "required": true,
                "default": {}, "constraints": {}, "sensitive": false, "secret": false,
                "kind": "object", "fields": []
            }},
            "login_flows": [{"id": "browser", "label": "Sign in", "kind": "oauth_browser"}],
            "compatible_protocols": ["openai_responses"],
            "supports_request_signing": false,
            "supports_model_discovery": false,
            "supports_refresh": true,
            "allowed_auth_origins": ["https://login.example.test"],
            "allowed_endpoint_hosts": []
        }]
    }"#,
        ),
    )
    .await;
    let client = AgenaClient::new(&server.url).unwrap();
    let response = client.list_provider_auth_methods().await.unwrap();
    assert_eq!(response.methods.len(), 1);
    assert_eq!(response.methods[0].id.as_ref(), "acme.sso");
    assert_eq!(
        response.methods[0].login_flows[0].kind,
        AuthFlowKind::OAuthBrowser
    );
    server.assert_requests(&[("GET /api/v1/provider-auth/methods", None)]);
}

fn provider_auth_credential_wire() -> Value {
    json!({
        "credential_id": "cred:fixture",
        "method_id": "acme.sso",
        "state": {"state": "staged", "expires_at_ms": 5000},
        "summary": {"kind_label": "Single sign-on", "account_label": "Example Account"},
        "refresh_supported": true,
        "created_at_ms": 1000,
        "updated_at_ms": 2000
    })
}

#[tokio::test]
async fn provider_auth_credentials_use_encoded_ids_and_empty_delete_responses() {
    let credential_id: CredentialId = "cred:fixture".parse().unwrap();
    let credential = provider_auth_credential_wire();
    let list = Fixture::new(
        "127.0.0.1:0",
        "unused",
        Some(&json!({"credentials": [credential]}).to_string()),
    )
    .await;
    let response = AgenaClient::new(&list.url)
        .unwrap()
        .list_provider_auth_credentials()
        .await
        .unwrap();
    assert_eq!(response.credentials.len(), 1);
    let stored = &response.credentials[0];
    assert_eq!(stored.credential_id, credential_id);
    assert_eq!(
        stored.state,
        CredentialLifecycleState::Staged {
            expires_at_ms: 5000
        }
    );
    assert_eq!(
        stored.summary.account_label.as_deref(),
        Some("Example Account")
    );
    assert!(stored.bound_providers.is_empty());
    assert_eq!(stored.owner_plugin, None);
    list.assert_requests(&[("GET /api/v1/provider-auth/credentials", None)]);

    let server = Fixture::new("127.0.0.1:0", "unused", Some(&credential.to_string())).await;
    let client = AgenaClient::new(&server.url).unwrap();
    assert_eq!(
        &client
            .get_provider_auth_credential(&credential_id)
            .await
            .unwrap(),
        stored
    );
    assert_eq!(
        &client
            .refresh_provider_auth_credential(&credential_id)
            .await
            .unwrap(),
        stored
    );
    server.assert_requests(&[
        ("GET /api/v1/provider-auth/credentials/cred%3Afixture", None),
        (
            "POST /api/v1/provider-auth/credentials/cred%3Afixture/refresh",
            None,
        ),
    ]);

    let server = Fixture::serve("127.0.0.1:0", "unused", StatusCode::NO_CONTENT, Some("")).await;
    AgenaClient::new(&server.url)
        .unwrap()
        .delete_provider_auth_credential(&credential_id)
        .await
        .unwrap();
    server.assert_requests(&[(
        "DELETE /api/v1/provider-auth/credentials/cred%3Afixture",
        None,
    )]);
}

#[tokio::test]
async fn provider_auth_flows_use_typed_steps_and_encoded_flow_ids() {
    let flow_id = "flow/1 ?#%+\t";
    let start_wire = json!({
        "method_id": "acme.sso",
        "flow_id": "browser",
        "config": {"tenant": "fixture"},
        "form_values": {"account": "example"},
        "redirect_uri": "http://127.0.0.1:9876/auth/callback",
        "target_provider_id": "fixture",
        "staged": true
    });
    let request = from_value(start_wire.clone()).unwrap();
    let started_wire = json!({
        "flow_id": flow_id,
        "method_id": "acme.sso",
        "step": {
            "kind": "open_browser", "authorize_url": "https://example.test/authorize",
            "state": "callback-state", "callback_mode": "loopback", "callback_port_hint": 9876
        }
    });
    let server = Fixture::new("127.0.0.1:0", "unused", Some(&started_wire.to_string())).await;
    let response = AgenaClient::new(&server.url)
        .unwrap()
        .start_provider_auth_flow(&request)
        .await
        .unwrap();
    assert_eq!(response.flow_id, flow_id);
    assert_eq!(response.method_id.as_ref(), "acme.sso");
    assert!(matches!(response.step, PublicAuthFlowStep::OpenBrowser {
        state, callback_mode: OAuthCallbackMode::Loopback, callback_port_hint: Some(9876), ..
    } if state == "callback-state"));
    assert!(response.credential.is_none());
    server.assert_requests(&[("POST /api/v1/provider-auth/flows/start", Some(start_wire))]);

    let continued_wire = json!({
        "flow_id": flow_id,
        "method_id": "acme.sso",
        "step": {"kind": "pending", "interval_secs": 3, "message": "Waiting for sign-in"}
    });
    let server = Fixture::new("127.0.0.1:0", "unused", Some(&continued_wire.to_string())).await;
    let continue_wire = json!({"form_values": {}, "poll": true});
    let request = from_value(continue_wire.clone()).unwrap();
    let response = AgenaClient::new(&server.url)
        .unwrap()
        .continue_provider_auth_flow(flow_id, &request)
        .await
        .unwrap();
    assert_eq!(response.flow_id, flow_id);
    assert!(matches!(
        response.step,
        PublicAuthFlowStep::Pending {
            interval_secs: Some(3),
            ..
        }
    ));
    assert!(response.credential.is_none());
    server.assert_requests(&[(
        "POST /api/v1/provider-auth/flows/flow%2F1%20%3F%23%25%2B%09/continue",
        Some(continue_wire),
    )]);

    let server = Fixture::serve("127.0.0.1:0", "unused", StatusCode::NO_CONTENT, Some("")).await;
    AgenaClient::new(&server.url)
        .unwrap()
        .cancel_provider_auth_flow(flow_id)
        .await
        .unwrap();
    server.assert_requests(&[(
        "DELETE /api/v1/provider-auth/flows/flow%2F1%20%3F%23%25%2B%09",
        None,
    )]);
}

#[tokio::test]
async fn provider_auth_responses_preserve_protocol_schema_and_api_errors() {
    let credential_id = "cred:fixture".parse().unwrap();
    let malformed = Fixture::new("127.0.0.1:0", "unused", Some("{")).await;
    let client = AgenaClient::new(&malformed.url).unwrap();
    assert!(matches!(
        client.get_provider_auth_credential(&credential_id).await,
        Err(ClientError::Protocol(_))
    ));

    for invalid in [
        json!({"state": "unsupported"}),
        json!({"state": "staged", "expires_at_ms": "not-a-timestamp"}),
    ] {
        let mut credential = provider_auth_credential_wire();
        credential["state"] = invalid;
        let wire = json!({"credentials": [credential]}).to_string();
        let server = Fixture::new("127.0.0.1:0", "unused", Some(&wire)).await;
        let client = AgenaClient::new(&server.url).unwrap();
        assert!(matches!(
            client.list_provider_auth_credentials().await,
            Err(ClientError::Decode(_))
        ));
    }

    let expected = agena_api::ApiError::not_found("Credential was not found.");
    let wire = serde_json::to_string(&expected).unwrap();
    let missing = Fixture::serve("127.0.0.1:0", "unused", StatusCode::NOT_FOUND, Some(&wire)).await;
    let client = AgenaClient::new(&missing.url).unwrap();
    assert!(matches!(
        client.delete_provider_auth_credential(&credential_id).await,
        Err(ClientError::Api(actual)) if actual == expected
    ));
}

#[tokio::test]
async fn provider_auth_and_model_paths_reject_empty_or_dot_only_ids() {
    let server = Fixture::new("127.0.0.1:0", "unused", Some("null")).await;
    let client = AgenaClient::new(&server.url).unwrap();
    assert!(matches!(
        client.list_provider_models("").await,
        Err(ClientError::Protocol(_))
    ));
    assert!(matches!(
        client.cancel_provider_auth_flow(".").await,
        Err(ClientError::Protocol(_))
    ));
    assert!(matches!(
        client
            .delete_provider_auth_credential(&"..".parse().unwrap())
            .await,
        Err(ClientError::Protocol(_))
    ));
    server.assert_requests(&[]);
}

#[tokio::test]
async fn provider_studio_reads_use_typed_drafts_and_an_optional_encoded_provider_query() {
    let mut draft = ProviderConfigDraft::new_empty();
    draft.provider_id = "fixture/开发 ?#%+".into();
    draft.endpoint.base_url = Some("https://example.test".into());
    draft.endpoint.protocol_paths.anthropic = "/messages".into();
    let wire = serde_json::to_string(&draft).unwrap();
    let server = Fixture::new("127.0.0.1:0", "unused", Some(&wire)).await;
    let client = AgenaClient::new(&server.url).unwrap();
    assert_eq!(client.get_provider_studio_draft(None).await.unwrap(), draft);
    assert_eq!(
        client
            .get_provider_studio_draft(Some(&draft.provider_id))
            .await
            .unwrap(),
        draft
    );
    server.assert_requests(&[
        ("GET /api/v1/provider-studio/draft", None),
        ("GET /api/v1/provider-studio/draft?provider_id=fixture%2F%E5%BC%80%E5%8F%91+%3F%23%25%2B", None),
    ]);

    let models_wire = json!({
        "provider_id": draft.provider_id,
        "adapters": [{"adapter_id": "anthropic", "enabled": true, "models": []}]
    })
    .to_string();
    let server = Fixture::new("127.0.0.1:0", "unused", Some(&models_wire)).await;
    let client = AgenaClient::new(&server.url).unwrap();
    let request = ProviderStudioDraftModelsRequest {
        draft: draft.clone(),
        adapter_ids: vec!["anthropic".into()],
    };
    let response = client
        .list_provider_studio_draft_models(&request)
        .await
        .unwrap();
    assert_eq!(response.provider_id, draft.provider_id);
    assert_eq!(response.adapters[0].adapter_id, "anthropic");
    server.assert_requests(&[(
        "POST /api/v1/provider-studio/draft/models",
        Some(json!({"draft": draft, "adapter_ids": ["anthropic"]})),
    )]);
}

#[tokio::test]
async fn provider_studio_model_drafts_and_catalog_templates_use_shared_payloads() {
    let response_wire = json!({
        "value": {"enabled": true},
        "catalog_defaults": {"enabled": false},
        "catalog_model_id": "catalog-model"
    });
    let server = Fixture::new("127.0.0.1:0", "unused", Some(&response_wire.to_string())).await;
    let client = AgenaClient::new(&server.url).unwrap();
    let model_wire = json!({
        "draft": ProviderConfigDraft::new_empty(),
        "adapter_id": "anthropic",
        "model_id": "example-model",
        "provider_model": null
    });
    let template_wire = json!({
        "provider_id": "fixture",
        "model_id": "example-model",
        "catalog_model_id": "catalog-model",
        "model_value": {"enabled": true},
        "clear": true
    });
    let model = client
        .get_provider_studio_model_draft(&from_value(model_wire.clone()).unwrap())
        .await
        .unwrap();
    let template = client
        .apply_provider_studio_catalog_template(&from_value(template_wire.clone()).unwrap())
        .await
        .unwrap();
    assert_eq!(model, template);
    assert_eq!(serde_json::to_value(model).unwrap(), response_wire);
    server.assert_requests(&[
        ("POST /api/v1/provider-studio/draft/model", Some(model_wire)),
        (
            "POST /api/v1/provider-studio/draft/model/catalog-template",
            Some(template_wire),
        ),
    ]);
}

async fn assert_provider_studio_mutation<Request: serde::de::DeserializeOwned>(
    route: &str,
    request_wire: Value,
    response_wire: Value,
    operation: impl AsyncFnOnce(&AgenaClient, &Request) -> Result<ProviderStudioSaveResult, ClientError>,
) {
    let server = Fixture::new("127.0.0.1:0", "unused", Some(&response_wire.to_string())).await;
    let client = AgenaClient::new(&server.url).unwrap();
    let request = from_value(request_wire.clone()).unwrap();
    let result = operation(&client, &request).await.unwrap();
    assert_eq!(serde_json::to_value(result).unwrap(), response_wire);
    server.assert_requests(&[(route, Some(request_wire))]);
}

#[tokio::test]
async fn provider_studio_saves_and_deletes_use_the_shared_mutation_dtos() {
    let mut draft = ProviderConfigDraft::new_empty();
    draft.provider_id = "fixture".into();
    let adapter = json!({"adapter_id": "anthropic", "enabled": true, "models": []});
    assert_provider_studio_mutation(
        "POST /api/v1/provider-studio/save",
        json!({
            "draft": draft, "adapter_models": [adapter], "selected_adapter_ids": ["anthropic"],
            "selected_model_keys": ["anthropic/example-model"],
            "model_config_values": {"anthropic/example-model": {"enabled": true}}
        }),
        json!({"kind": "provider_draft_saved", "provider_id": "fixture", "promoted_credential_id": "cred_fixture"}),
        AgenaClient::save_provider_studio_draft,
    ).await;
    assert_provider_studio_mutation(
        "POST /api/v1/provider-studio/save-adapter",
        json!({"draft": draft, "adapter": adapter}),
        json!({"kind": "adapter_saved", "provider_id": "fixture", "adapter_id": "anthropic"}),
        AgenaClient::save_provider_studio_adapter,
    )
    .await;
    assert_provider_studio_mutation(
        "POST /api/v1/provider-studio/save-model",
        json!({
            "draft": draft, "adapter_id": "anthropic", "model_id": "example-model",
            "value": {"enabled": true}
        }),
        json!({"kind": "model_saved", "provider_id": "fixture", "adapter_id": "anthropic", "model_id": "example-model"}),
        AgenaClient::save_provider_studio_model,
    ).await;
    assert_provider_studio_mutation(
        "POST /api/v1/provider-studio/delete-provider",
        json!({"provider_id": "fixture", "delete_credential": true}),
        json!({"kind": "provider_deleted", "provider_id": "fixture"}),
        AgenaClient::delete_provider_studio_provider,
    )
    .await;
    assert_provider_studio_mutation(
        "POST /api/v1/provider-studio/delete-adapter",
        json!({"draft": draft, "adapter_id": "anthropic"}),
        json!({"kind": "adapter_deleted", "provider_id": "fixture", "adapter_id": "anthropic"}),
        AgenaClient::delete_provider_studio_adapter,
    )
    .await;
    assert_provider_studio_mutation(
        "POST /api/v1/provider-studio/delete-model",
        json!({"draft": draft, "adapter_id": "anthropic", "model_id": "example-model"}),
        json!({"kind": "model_deleted", "provider_id": "fixture", "adapter_id": "anthropic", "model_id": "example-model"}),
        AgenaClient::delete_provider_studio_model,
    ).await;
}

#[tokio::test]
async fn provider_studio_save_errors_expose_the_user_problem_and_optional_field_path() {
    let request_wire = json!({
        "draft": ProviderConfigDraft::new_empty(),
        "adapter_models": [],
        "selected_adapter_ids": [],
        "selected_model_keys": [],
        "model_config_values": {}
    });
    let request = from_value(request_wire.clone()).unwrap();
    let problem = agena_api::ApiError::bad_request("The provider draft is invalid.").problem;
    for path in [Some("endpoint.base_url"), None] {
        let mut validation = json!({
            "field": "endpoint_base_url",
            "message": "Enter an HTTPS endpoint."
        });
        if let Some(path) = path {
            validation["path"] = json!(path);
        }
        let wire = json!({"problem": problem, "validation": validation}).to_string();
        let server = Fixture::serve(
            "127.0.0.1:0",
            "unused",
            StatusCode::BAD_REQUEST,
            Some(&wire),
        )
        .await;
        let client = AgenaClient::new(&server.url).unwrap();
        let error = client
            .save_provider_studio_draft(&request)
            .await
            .unwrap_err();
        assert!(matches!(error, ClientError::ProviderStudioValidation(_)));
        assert_eq!(error.problem(), Some(&problem));
        assert_eq!(error.to_string(), "The provider draft is invalid.");
        assert_eq!(
            error.provider_studio_validation(),
            Some(&ProviderStudioValidationProblem {
                field: ProviderStudioValidationField::EndpointBaseUrl,
                path: path.map(str::to_owned),
                message: "Enter an HTTPS endpoint.".into(),
            })
        );
        server.assert_requests(&[(
            "POST /api/v1/provider-studio/save",
            Some(request_wire.clone()),
        )]);
    }
}

#[tokio::test]
async fn settings_delete_transmits_false_instead_of_triggering_default_reload() {
    let server = Fixture::new(
        "127.0.0.1:0",
        "settings",
        Some(r#"{"config_path":"/fixture/config.json","config_found":true,"operation":"delete","path":"model","dry_run":false,"changed":true,"created":false,"deleted":true,"validated":true,"reload_requested":false,"reload_required":false,"previous":"old","current":null}"#),
    ).await;
    let client = AgenaClient::new(&server.url).unwrap();
    let result = client
        .delete_settings_layer_value("workspace", "model", false, false)
        .await
        .unwrap();
    assert!(!result.reload_requested);
    let requests = server.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    let line = requests[0].lines().next().unwrap();
    assert!(line.starts_with("DELETE /api/v1/settings/layers/workspace?"));
    let target = line.split_whitespace().nth(1).unwrap();
    let url = url::Url::parse(&format!("{}{target}", server.url)).unwrap();
    let query: BTreeMap<_, _> = url.query_pairs().into_owned().collect();
    assert_eq!(query.get("path").map(String::as_str), Some("model"));
    assert_eq!(query.get("reload").map(String::as_str), Some("false"));
}

#[tokio::test]
async fn attempt_wait_distinguishes_recovered_terminal_from_settled() {
    let server = Fixture::new(
        "127.0.0.1:0",
        "attempts",
        Some(r#"{"session_id":7,"execution_id":"00000000-0000-0000-0000-000000000001","message_id":11,"attempt_generation":2,"current_attempt_generation":2,"phase":"interrupted","settlement":"recovered","kernel_epoch":"00000000-0000-0000-0000-000000000003","owner_epoch":"00000000-0000-0000-0000-000000000002"}"#),
    ).await;
    let client = AgenaClient::new(&server.url).unwrap();
    let execution = uuid::Uuid::from_u128(1);
    let terminal = client
        .wait_execution_attempt_terminal(7, execution, 2, Duration::from_secs(1))
        .await
        .unwrap();
    assert!(terminal.phase.is_terminal());
    assert_eq!(
        terminal.settlement,
        agena_api::resource::ExecutionAttemptSettlement::Recovered
    );
    let error = client
        .wait_execution_attempt_settled(7, execution, 2, Duration::from_secs(1))
        .await
        .unwrap_err();
    assert!(error.operator_diagnostic().contains("Recovered"));
    let requests = server.requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert!(requests.iter().all(|request| request.starts_with(&format!(
        "GET /api/v1/sessions/7/executions/{execution}/attempts/2 ",
    ))));
}

#[tokio::test]
async fn exact_attempt_cancel_sends_generation_and_preserves_mismatch_outcome() {
    let server = Fixture::new(
        "127.0.0.1:0",
        "attempts",
        Some(r#"{"result":"execution_mismatch"}"#),
    )
    .await;
    let client = AgenaClient::new(&server.url).unwrap();
    let execution = uuid::Uuid::from_u128(1);
    let outcome = client
        .cancel_execution_attempt(7, execution, 2)
        .await
        .unwrap();
    assert_eq!(
        outcome.result,
        agena_domain::CancellationResult::ExecutionMismatch
    );
    let requests = server.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert!(requests[0].starts_with(&format!(
        "DELETE /api/v1/sessions/7/executions/{execution}/attempts/2 ",
    )));
}

#[tokio::test]
async fn memory_delete_sends_the_observed_revision() {
    let server = Fixture::new("127.0.0.1:0", "memory", Some("{}")).await;
    let client = AgenaClient::new(&server.url).unwrap();
    let revision = "a".repeat(64);
    client
        .delete_memory("report-style", &revision)
        .await
        .unwrap();
    let requests = server.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0].lines().next().unwrap(),
        format!("DELETE /api/v1/memories/report-style?expected_sha256={revision} HTTP/1.1")
    );
}

#[test]
fn acp_session_path_and_changes_stream_url_select_acp_prefix() {
    let client = AgenaClient::new("http://127.0.0.1:3210").unwrap();
    let acp_id = agena_domain::ACP_SESSION_ID_START + 7;

    assert_eq!(AgenaClient::session_path(7, "/state"), "/api/v1/sessions/7/state");
    assert_eq!(
        AgenaClient::session_path(acp_id, "/state"),
        format!("/api/v1/acp/sessions/{acp_id}/state")
    );
    assert_eq!(
        AgenaClient::session_path(acp_id, ""),
        format!("/api/v1/acp/sessions/{acp_id}")
    );

    assert_eq!(
        client.changes_stream_url(&agena_api::Scope::Global).path(),
        "/api/v1/changes/stream"
    );
    assert_eq!(
        client
            .changes_stream_url(&agena_api::Scope::Workspace { workspace_id: 3 })
            .path(),
        "/api/v1/changes/stream"
    );
    assert_eq!(
        client
            .changes_stream_url(&agena_api::Scope::Session { session_id: 7 })
            .path(),
        "/api/v1/changes/stream"
    );
    let acp_stream = client.changes_stream_url(&agena_api::Scope::Session { session_id: acp_id });
    assert_eq!(acp_stream.path(), "/api/v1/acp/changes/stream");
    assert_eq!(
        acp_stream.query(),
        Some(format!("scope_kind=session&session_id={acp_id}").as_str())
    );
}

#[tokio::test]
async fn acp_session_endpoints_route_under_acp_prefix() {
    let server = Fixture::new("127.0.0.1:0", "acp-routes", Some("{}")).await;
    let client = AgenaClient::new(&server.url).unwrap();
    let acp_id = agena_domain::ACP_SESSION_ID_START + 7;

    let _ = client
        .ask_btw(
            acp_id,
            agena_api::resource::BtwRequest {
                question: "ping".into(),
                options: agena_api::resource::RunOptions::default(),
            },
        )
        .await;
    let _ = client
        .upload_session_file(acp_id, "note.txt", "aGVsbG8=", Some("text/plain"))
        .await;
    let _ = client.list_working_directories(acp_id).await;
    let _ = client.list_session_checkpoints(acp_id).await;
    let _ = client.session_schedules(acp_id).await;
    let _ = client
        .mark_interactive_request_presented(acp_id, "req-1")
        .await;

    let requests = server.requests.lock().unwrap();
    let expected = [
        format!("POST /api/v1/acp/sessions/{acp_id}/btw "),
        format!("POST /api/v1/acp/sessions/{acp_id}/attachments "),
        format!("GET /api/v1/acp/sessions/{acp_id}/working-directories "),
        format!("GET /api/v1/acp/sessions/{acp_id}/checkpoints "),
        format!("GET /api/v1/acp/sessions/{acp_id}/schedules "),
        format!("POST /api/v1/acp/sessions/{acp_id}/interactive/req-1/present "),
    ];
    assert_eq!(requests.len(), expected.len());
    for (request, prefix) in requests.iter().zip(expected.iter()) {
        assert!(
            request.starts_with(prefix),
            "expected request starting with {prefix:?}, got {:?}",
            request.lines().next()
        );
    }
}
