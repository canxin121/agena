use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use agena_provider::{AuthMethodId, CredentialSummary};
use agena_runtime_config::{ConfigEnvironment, RawConfig, ResolvedProviderConfig};
use agena_runtime_provider::{AuthMethodRegistry, CredentialVault, ManagedCredential};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    task::JoinHandle,
};

fn scratch() -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    std::env::temp_dir().join(format!(
        "agena-adapter-tests-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed),
    ))
}

#[derive(Default)]
pub(crate) struct TestEnv(pub(crate) BTreeMap<String, String>);

impl ConfigEnvironment for TestEnv {
    fn var(&self, key: &str) -> Option<String> {
        self.0.get(key).cloned()
    }

    fn vars(&self) -> Vec<(String, String)> {
        self.0.clone().into_iter().collect()
    }
}

pub(crate) fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap()
}

pub(crate) struct TestAuth {
    pub(crate) registry: AuthMethodRegistry,
    pub(crate) vault: Arc<CredentialVault>,
    pub(crate) env: Arc<TestEnv>,
    scratch: PathBuf,
}

impl TestAuth {
    pub(crate) fn new() -> Self {
        Self::with_env(TestEnv::default())
    }

    pub(crate) fn with_env(env: TestEnv) -> Self {
        let scratch = scratch();
        let env = Arc::new(env);
        let vault = Arc::new(CredentialVault::at_secrets_dir(scratch.clone()));
        let mut registry = AuthMethodRegistry::new();
        crate::register_builtin_auth_methods(&mut registry, client(), env.clone()).unwrap();
        Self {
            registry,
            vault,
            env,
            scratch,
        }
    }
}

impl Drop for TestAuth {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.scratch);
    }
}

pub(crate) fn api_key(key: &str) -> ManagedCredential {
    // The inline method binds no record and never creates this directory.
    crate::auth_methods::static_api_key(
        Arc::new(CredentialVault::at_secrets_dir(scratch())),
        Arc::new(TestEnv::default()),
        key.to_owned(),
    )
}

pub(crate) fn no_auth() -> ManagedCredential {
    let fixture = TestAuth::new();
    ManagedCredential::new(
        fixture.registry.get(&AuthMethodId::core_none()).unwrap(),
        fixture.vault.clone(),
        None,
        BTreeMap::new(),
        None,
    )
}

pub(crate) fn summary(label: &str) -> CredentialSummary {
    CredentialSummary {
        kind_label: label.to_owned(),
        account_label: None,
        account_id: None,
        enterprise_host: None,
        expires_at_ms: None,
        detail: None,
    }
}

pub(crate) fn provider(config: Value) -> ResolvedProviderConfig {
    let mut overlay: agena_provider::ProviderOverlay = serde_json::from_value(config).unwrap();
    let has_adapters = !overlay.adapters.is_empty();
    if !has_adapters {
        overlay.adapters.insert(
            "ollama".into(),
            agena_provider::ProviderAdapterOverlay::default(),
        );
    }
    for adapter in overlay.adapters.values_mut() {
        adapter.enabled.get_or_insert(true);
    }
    let mut raw = RawConfig::default();
    raw.providers.providers.insert("test".into(), overlay);
    let mut provider = raw.resolve().unwrap().providers.remove("test").unwrap();
    if !has_adapters {
        provider.adapters.clear();
    }
    provider
}

pub(crate) fn request(model: &str) -> agena_provider::CompletionRequest {
    serde_json::from_value(json!({
        "model": model,
        "messages": [{"role":"user","parts":[{"type":"text","text":"hello"}]}],
    }))
    .unwrap()
}

pub(crate) struct HttpRequest {
    pub(crate) method: String,
    pub(crate) target: String,
    pub(crate) headers: BTreeMap<String, String>,
    pub(crate) body: Vec<u8>,
}

pub(crate) async fn read_http(listener: &TcpListener) -> (TcpStream, HttpRequest) {
    let (mut stream, _) = listener.accept().await.unwrap();
    let mut bytes = Vec::new();
    let end = loop {
        if let Some(offset) = bytes.windows(4).position(|window| window == b"\r\n\r\n") {
            break offset;
        }
        assert!(stream.read_buf(&mut bytes).await.unwrap() > 0);
    };
    let mut lines = std::str::from_utf8(&bytes[..end]).unwrap().lines();
    let mut request_line = lines.next().unwrap().split_whitespace();
    let method = request_line.next().unwrap().to_owned();
    let target = request_line.next().unwrap().to_owned();
    let headers = lines
        .map(|line| {
            let (key, value) = line.split_once(':').unwrap();
            (key.to_ascii_lowercase(), value.trim().to_owned())
        })
        .collect::<BTreeMap<_, _>>();
    let length = headers
        .get("content-length")
        .map_or(0, |length| length.parse::<usize>().unwrap());
    let offset = end + 4;
    while bytes.len() < offset + length {
        assert!(stream.read_buf(&mut bytes).await.unwrap() > 0);
    }
    (
        stream,
        HttpRequest {
            method,
            target,
            headers,
            body: bytes[offset..offset + length].to_vec(),
        },
    )
}

pub(crate) async fn reply_http(mut stream: TcpStream, status: &str, body: &Value) {
    let body = body.to_string();
    let response = format!(
        "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len(),
    );
    stream.write_all(response.as_bytes()).await.unwrap();
    stream.shutdown().await.unwrap();
}

/// A loopback peer that serves exactly the provided JSON replies in order.
pub(crate) async fn peer(
    replies: Vec<(&'static str, Value)>,
) -> (String, JoinHandle<Vec<HttpRequest>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        let mut requests = Vec::new();
        for (status, body) in replies {
            let (stream, request) = read_http(&listener).await;
            reply_http(stream, status, &body).await;
            requests.push(request);
        }
        requests
    });
    (base, task)
}
