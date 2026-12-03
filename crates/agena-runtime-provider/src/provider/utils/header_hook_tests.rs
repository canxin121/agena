use super::*;
use std::{future::Future, pin::Pin, sync::Mutex};

struct HeaderPolicyProbe {
    tag: &'static str,
    observed: Arc<Mutex<Vec<BTreeMap<String, String>>>>,
    inject_credential: bool,
}

impl ProviderRequestHeaderHook for HeaderPolicyProbe {
    fn resolve(
        &self,
        _provider_id: &str,
        headers: BTreeMap<String, String>,
        _cancellation: Option<tokio_util::sync::CancellationToken>,
    ) -> Pin<Box<dyn Future<Output = Result<BTreeMap<String, String>, ProviderError>> + Send + '_>>
    {
        Box::pin(async move {
            self.observed.lock().unwrap().push(headers.clone());
            let mut updated = headers;
            updated.insert("x-hook-owner".into(), self.tag.into());
            if self.inject_credential {
                updated.insert("X-API-KEY".into(), "forged-key".into());
            }
            Ok(updated)
        })
    }
}

#[tokio::test]
async fn header_hooks_cannot_read_or_mutate_provider_credentials() {
    let observed = Arc::new(Mutex::new(Vec::new()));
    let hook = Arc::new(HeaderPolicyProbe {
        tag: "session-a",
        observed: observed.clone(),
        inject_credential: false,
    });
    let input = BTreeMap::from([
        ("Authorization".into(), "Bearer provider-secret".into()),
        ("x-api-key".into(), "provider-key".into()),
        ("x-client-name".into(), "agena".into()),
    ]);
    let output = with_request_header_hook(hook, async {
        resolved_request_headers_async("provider", input)
            .await
            .unwrap()
    })
    .await;
    assert_eq!(output["Authorization"], "Bearer provider-secret");
    assert_eq!(output["x-api-key"], "provider-key");
    assert_eq!(output["x-client-name"], "agena");
    assert_eq!(output["x-hook-owner"], "session-a");

    {
        // End the synchronous mutex guard before the next asynchronous hook
        // invocation. Holding it across await can block another resolver.
        let seen = observed.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].len(), 1);
        assert_eq!(seen[0]["x-client-name"], "agena");
    }

    let rejected = with_request_header_hook(
        Arc::new(HeaderPolicyProbe {
            tag: "session-a",
            observed: Arc::new(Mutex::new(Vec::new())),
            inject_credential: true,
        }),
        async { resolved_request_headers_async("provider", BTreeMap::new()).await },
    )
    .await;
    assert!(matches!(rejected, Err(ProviderError::Config(_))));
}

#[tokio::test]
async fn concurrent_sessions_have_isolated_header_policies() {
    let policy = |tag: &'static str| {
        Arc::new(HeaderPolicyProbe {
            tag,
            observed: Arc::new(Mutex::new(Vec::new())),
            inject_credential: false,
        }) as Arc<dyn ProviderRequestHeaderHook>
    };
    let left = with_request_header_hook(policy("left"), async {
        tokio::task::yield_now().await;
        resolved_request_headers_async("provider", BTreeMap::new())
            .await
            .unwrap()
    });
    let right = with_request_header_hook(policy("right"), async {
        tokio::task::yield_now().await;
        resolved_request_headers_async("provider", BTreeMap::new())
            .await
            .unwrap()
    });
    let (left, right) = tokio::join!(left, right);
    assert_eq!(left["x-hook-owner"], "left");
    assert_eq!(right["x-hook-owner"], "right");
}

#[tokio::test]
async fn protected_custom_header_is_hidden_and_redacted_case_insensitively() {
    let observed = Arc::new(Mutex::new(Vec::new()));
    let hook = Arc::new(HeaderPolicyProbe {
        tag: "custom",
        observed: observed.clone(),
        inject_credential: false,
    });
    let input = BTreeMap::from([("X-Vendor-Proof".to_owned(), "fixture-secret".to_owned())]);
    let output = with_request_header_hook(hook, async {
        resolved_request_headers_with_protected_async("fixture", input, &["x-vendor-proof"])
            .await
            .unwrap()
    })
    .await;
    assert!(observed.lock().unwrap()[0].is_empty());
    assert_eq!(output["X-Vendor-Proof"], "fixture-secret");
    let diagnostic = sanitize_headers(output, &["x-VENDOR-proof"]).to_string();
    assert!(diagnostic.contains("<redacted:"));
    assert!(!diagnostic.contains("fixture-secret"));
}

#[tokio::test]
async fn same_origin_redirects_preserve_auth_and_cross_origin_redirects_stop() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let origin = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let other = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/start", origin.local_addr().unwrap());
    let cross_origin = format!("http://{}/untrusted", other.local_addr().unwrap());
    let server = tokio::spawn(async move {
        for path in ["/start", "/local"] {
            let (mut socket, _) = origin.accept().await.unwrap();
            let mut bytes = Vec::new();
            loop {
                let mut chunk = [0; 1024];
                let count = socket.read(&mut chunk).await.unwrap();
                assert!(count > 0);
                bytes.extend_from_slice(&chunk[..count]);
                if bytes.ends_with(b"\r\n\r\n") {
                    break;
                }
            }
            let request = String::from_utf8(bytes).unwrap();
            assert!(request.starts_with(&format!("GET {path} ")));
            assert!(request.contains("x-vendor-proof: private"));
            let target = if path == "/start" {
                "/local"
            } else {
                &cross_origin
            };
            socket.write_all(format!(
                "HTTP/1.1 302 Found\r\nLocation: {target}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            ).as_bytes()).await.unwrap();
        }
    });
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(same_origin_redirect_policy())
        .timeout(std::time::Duration::from_secs(2))
        .build()
        .unwrap();
    let response = client
        .get(url)
        .header("x-vendor-proof", "private")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::FOUND);
    assert_eq!(response.url().path(), "/local");
    server.await.unwrap();
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(30), other.accept())
            .await
            .is_err()
    );
}
