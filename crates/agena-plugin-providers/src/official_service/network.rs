//! Provider tools bind every actual connection to the IPs permitted by the
//! current invocation. The model provider's independent transport is separate.
use super::*;
use agena_plugin_host::sdk::{
    PluginErrorKind,
    host_api::{BuiltinProviderConnection, HostProcessResources, PermissionQuery},
};
use agena_process::sandbox::SandboxPolicy;
use agena_web::WebHttpRoute;
use std::{collections::VecDeque, net::SocketAddr, sync::Mutex};

#[derive(PartialEq, Eq)]
struct ClientKey {
    origin: url::Origin,
    route: String,
    connect_timeout: Duration,
    timeout: Duration,
}

static CLIENTS: Mutex<VecDeque<(ClientKey, reqwest::Client)>> = Mutex::new(VecDeque::new());

#[derive(Clone)]

pub(crate) struct AuthorizedProviderHttpClient {
    client: reqwest::Client,
    target: url::Url,
    route: WebHttpRoute,
    connect_timeout: Duration,
    timeout: Duration,
}

impl std::ops::Deref for AuthorizedProviderHttpClient {
    type Target = reqwest::Client;

    fn deref(&self) -> &Self::Target {
        &self.client
    }
}

impl AuthorizedProviderHttpClient {
    pub(crate) async fn send(
        &self,
        request: reqwest::RequestBuilder,
    ) -> Result<reqwest::Response, agena_web::CrawlError> {
        self.execute(request.build()?).await
    }

    pub(crate) async fn execute(
        &self,
        request: reqwest::Request,
    ) -> Result<reqwest::Response, agena_web::CrawlError> {
        if request.url().origin() != self.target.origin()
            || request.url().path() != self.target.path()
            || !request.url().username().is_empty()
            || request.url().password().is_some()
        {
            return Err(agena_web::CrawlError::InvalidInput(
                "HTTP destination changed after provider authorization".into(),
            ));
        }
        self.route
            .execute(
                &self.client,
                request,
                self.connect_timeout,
                Some(self.timeout),
                None,
            )
            .await
    }
}

pub(crate) async fn authorized_provider_addresses(
    host: &Arc<dyn HostClient>,
    url: &str,
    timeout: Duration,
) -> SdkResult<Vec<SocketAddr>> {
    let permission_url = provider_permission_url(url)?;
    host.require_network_permission(permission_url.to_string())
        .await?;
    let addresses = resolve_addresses(&permission_url, timeout).await?;
    approved_addresses(host, &permission_url, &addresses).await
}

async fn resolve_addresses(url: &url::Url, timeout: Duration) -> SdkResult<Vec<SocketAddr>> {
    let hostname = url
        .host_str()
        .ok_or_else(|| PluginError::invalid_params("provider URL has no host"))?;
    let port = url
        .port_or_known_default()
        .ok_or_else(|| PluginError::invalid_params("provider URL has no port"))?;
    let mut addresses: Vec<_> = tokio::time::timeout(
        timeout,
        tokio::net::lookup_host((hostname.trim_matches(['[', ']']), port)),
    )
    .await
    .map_err(|_| PluginError::internal("provider endpoint DNS lookup timed out"))?
    .map_err(|_| PluginError::internal("provider endpoint DNS lookup failed"))?
    .collect();
    addresses.sort_unstable();
    addresses.dedup();
    Ok(addresses)
}

async fn approved_addresses(
    host: &Arc<dyn HostClient>,
    permission_url: &url::Url,
    addresses: &[SocketAddr],
) -> SdkResult<Vec<SocketAddr>> {
    let mut permitted = Vec::new();
    for address in addresses {
        match host
            .check_resolved_network_permission(permission_url.to_string(), address.to_string())
            .await?
        {
            PermissionQuery::Allow {} => permitted.push(*address),
            PermissionQuery::Deny { .. } | PermissionQuery::Ask { .. } => {}
        }
    }
    if permitted.is_empty() {
        return Err(PluginError::from_kind(
            PluginErrorKind::PolicyDenied,
            "no resolved provider endpoint IP is permitted by the active network policy",
        ));
    }
    Ok(permitted)
}

pub(crate) async fn authorized_provider_http_client(
    host: &Arc<dyn HostClient>,
    url: &str,
    connection: &BuiltinProviderConnection,
) -> SdkResult<AuthorizedProviderHttpClient> {
    ProviderHttpPreparation::default()
        .authorize(host, url, connection)
        .await
}

/// One invocation may reuse its DNS snapshot and prepared route for polling.
/// Every hop still passes the URL, resolved-IP and current sandbox checks.
#[derive(Default)]
pub(crate) struct ProviderHttpPreparation {
    previous: Option<PreparedRoute>,
}

struct PreparedRoute {
    url: url::Url,
    proxy: String,
    resolved: Vec<SocketAddr>,
    approved: Vec<SocketAddr>,
    policy: SandboxPolicy,
    client: AuthorizedProviderHttpClient,
}

impl ProviderHttpPreparation {
    pub(crate) async fn authorize(
        &mut self,
        host: &Arc<dyn HostClient>,
        url: &str,
        connection: &BuiltinProviderConnection,
    ) -> SdkResult<AuthorizedProviderHttpClient> {
        let url = provider_permission_url(url)?;
        let route = WebHttpRoute::for_url(&url, None)
            .map_err(|_| PluginError::invalid_params("invalid provider HTTP route"))?;
        self.authorize_route(host, url, connection, route).await
    }

    async fn authorize_route(
        &mut self,
        host: &Arc<dyn HostClient>,
        url: url::Url,
        connection: &BuiltinProviderConnection,
        route: WebHttpRoute,
    ) -> SdkResult<AuthorizedProviderHttpClient> {
        host.require_network_permission(url.to_string()).await?;
        if route.remote_dns() {
            return Err(PluginError::from_kind(
                PluginErrorKind::PolicyDenied,
                "the provider tool proxy uses remote DNS, so approved endpoint IPs cannot be pinned; configure a direct route or a SOCKS proxy with local DNS",
            ));
        }
        let proxy = route.cache_key();
        let previous = self.previous.take().filter(|previous| previous.url == url);
        let resolved = match &previous {
            Some(previous) => previous.resolved.clone(),
            None => {
                resolve_addresses(
                    &url,
                    Duration::from_secs(connection.connect_timeout_secs.clamp(1, 30)),
                )
                .await?
            }
        };
        let approved = approved_addresses(host, &url, &resolved).await?;
        let policy = agena_plugin_support::sandbox_operations::policy(
            host.as_ref(),
            HostProcessResources {
                network: vec![url.origin().ascii_serialization()],
                ..Default::default()
            },
        )
        .await?;
        let connect_timeout = Duration::from_secs(connection.connect_timeout_secs.max(1));
        let timeout = Duration::from_secs(connection.timeout_secs.max(1));
        let client = if let Some(previous) = previous
            && previous.proxy == proxy
            && previous.approved == approved
            && previous.policy == policy
            && previous.client.connect_timeout == connect_timeout
            && previous.client.timeout == timeout
        {
            previous.client
        } else {
            let route = route
                .with_addresses(approved.clone())
                .with_sandbox_policy(&url, policy.clone())
                .map_err(|error| PluginError::invalid_params(error.to_string()))?;
            let client = pooled_client(&url, &route, connect_timeout, timeout)?;
            AuthorizedProviderHttpClient {
                client,
                target: url.clone(),
                route,
                connect_timeout,
                timeout,
            }
        };
        let cancellation = agena_plugin_host::current_plugin_call_completion()
            .map(|completion| completion.cancellation_token());
        let mut authorized = client.clone();
        authorized.route = authorized.route.with_cancellation(cancellation);
        self.previous = Some(PreparedRoute {
            url,
            proxy,
            resolved,
            approved,
            policy,
            client,
        });
        Ok(authorized)
    }
}

fn pooled_client(
    url: &url::Url,
    route: &WebHttpRoute,
    connect_timeout: Duration,
    timeout: Duration,
) -> SdkResult<reqwest::Client> {
    let key = ClientKey {
        origin: url.origin(),
        route: route.cache_key(),
        connect_timeout,
        timeout,
    };
    let mut clients = CLIENTS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let client = if let Some(index) = clients.iter().position(|(cached, _)| *cached == key) {
        clients
            .remove(index)
            .expect("cached provider HTTP client")
            .1
    } else {
        let builder = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(timeout)
            .connect_timeout(connect_timeout)
            .pool_max_idle_per_host(4)
            .pool_idle_timeout(Duration::from_secs(60));
        let client = route
            .apply(builder, url)
            .build()
            .map_err(|error| PluginError::internal_error(&error))?;
        if clients.len() == 64 {
            clients.pop_front();
        }
        client
    };
    clients.push_back((key, client.clone()));
    Ok(client)
}

#[cfg(test)]
mod tests {
    use super::*;
    use agena_plugin_host::sdk::{
        EventEnvelope, EventFilter,
        host_api::{EventSubscription, LogLevel, PathPermissionQuery},
    };
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct AddressHost {
        allowed: Option<SocketAddr>,
        denied: PermissionQuery,
        seen: std::sync::Mutex<Vec<(String, String)>>,
        required: AtomicUsize,
        permission_error: Option<PluginErrorKind>,
        deny_write: bool,
    }

    #[async_trait::async_trait]
    impl HostClient for AddressHost {
        async fn log(&self, _: LogLevel, _: String, _: serde_json::Value) {}
        async fn publish_event(&self, _: EventEnvelope) -> SdkResult<()> {
            unreachable!()
        }
        async fn subscribe_events(&self, _: EventFilter) -> SdkResult<EventSubscription> {
            unreachable!()
        }
        async fn read_config(&self, _: Option<String>) -> SdkResult<serde_json::Value> {
            unreachable!()
        }
        async fn invoke_tool(
            &self,
            _: String,
            _: serde_json::Value,
        ) -> SdkResult<ToolInvokeOutput> {
            unreachable!()
        }
        async fn check_network_permission(&self, _: String) -> SdkResult<PermissionQuery> {
            Ok(PermissionQuery::Allow {})
        }
        async fn require_network_permission(&self, _: String) -> SdkResult<()> {
            self.required.fetch_add(1, Ordering::Relaxed);
            if let Some(kind) = self.permission_error {
                return Err(PluginError::from_kind(kind, "test network denial"));
            }
            Ok(())
        }
        async fn require_path_permission(&self, request: PathPermissionQuery) -> SdkResult<()> {
            if self.deny_write && request.kind == agena_domain::PathKind::Write {
                return Err(PluginError::from_kind(
                    PluginErrorKind::UserDeclined,
                    "test write denial",
                ));
            }
            Ok(())
        }
        async fn check_resolved_network_permission(
            &self,
            original: String,
            resolved: String,
        ) -> SdkResult<PermissionQuery> {
            self.seen.lock().unwrap().push((original, resolved.clone()));
            Ok(
                if self
                    .allowed
                    .is_some_and(|address| address.to_string() == resolved)
                {
                    PermissionQuery::Allow {}
                } else {
                    self.denied.clone()
                },
            )
        }
    }

    fn connection(url: &str) -> agena_plugin_sdk::host_api::BuiltinProviderConnection {
        agena_plugin_sdk::host_api::BuiltinProviderConnection {
            provider_id: "fixture".into(),
            base_url: url.into(),
            messages_url: None,
            realtime_ws_url: None,
            headers: BTreeMap::new(),
            model: None,
            timeout_secs: 3,
            connect_timeout_secs: 2,
            receipt_key: "fixture".into(),
        }
    }

    #[tokio::test]
    async fn provider_ip_denials_and_ask_stop_before_connecting_and_hide_query_secrets() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!(
            "http://{}/endpoint?key=private-query#fragment",
            listener.local_addr().unwrap()
        );
        for decision in [
            PermissionQuery::Deny {
                reason: "denied".into(),
            },
            PermissionQuery::Ask {
                reason: "ask".into(),
            },
        ] {
            let host = Arc::new(AddressHost {
                allowed: None,
                denied: decision,
                seen: Default::default(),
                required: Default::default(),
                permission_error: None,
                deny_write: false,
            });
            let authority: Arc<dyn HostClient> = host.clone();
            let error = authorized_provider_addresses(&authority, &url, Duration::from_secs(1))
                .await
                .unwrap_err();
            assert_eq!(error.kind, PluginErrorKind::PolicyDenied);
            assert_eq!(host.seen.lock().unwrap().len(), 1);
            for (original, _) in host.seen.lock().unwrap().iter() {
                assert!(!original.contains("private-query"));
                assert!(!original.contains('?'));
                assert!(!original.contains('#'));
            }
            assert!(!error.to_string().contains("private-query"));
        }
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }

    #[tokio::test]
    async fn provider_http_client_pins_approved_ips_with_sandbox_disabled() {
        agena_process::sandbox::scope_enabled(false, async {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let endpoint = listener.local_addr().unwrap();
            let url = format!("http://localhost:{}/endpoint", endpoint.port());
            let host = Arc::new(AddressHost {
                allowed: Some(endpoint),
                denied: PermissionQuery::Deny {
                    reason: "other address denied".into(),
                },
                seen: Default::default(),
                required: Default::default(),
                permission_error: None,
                deny_write: false,
            });
            let authority: Arc<dyn HostClient> = host.clone();
            let client = ProviderHttpPreparation::default()
                .authorize_route(
                    &authority,
                    url::Url::parse(&url).unwrap(),
                    &connection(&url),
                    agena_web::WebHttpRoute::default(),
                )
                .await
                .unwrap();
            let server = tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") {
                    request.push(stream.read_u8().await.unwrap());
                    assert!(request.len() < 16_384);
                }
                stream
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                    )
                    .await
                    .unwrap();
                String::from_utf8(request).unwrap()
            });
            assert_eq!(
                client
                    .send(client.get(&url))
                    .await
                    .unwrap()
                    .text()
                    .await
                    .unwrap(),
                "ok"
            );
            assert!(
                server
                    .await
                    .unwrap()
                    .to_ascii_lowercase()
                    .contains(&format!("host: localhost:{}\r\n", endpoint.port()))
            );
            assert!(
                host.seen
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|(_, resolved)| resolved == &endpoint.to_string())
            );
        })
        .await;
    }

    #[tokio::test]
    async fn pooled_http_connections_reuse_the_socket_after_authorizing_each_call() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        agena_process::sandbox::scope_enabled(false, async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let endpoint = listener.local_addr().unwrap();
            let url = url::Url::parse(&format!("http://{endpoint}/files")).unwrap();
            let host = Arc::new(AddressHost {
                allowed: Some(endpoint),
                denied: PermissionQuery::Deny {
                    reason: "test denial".into(),
                },
                seen: Default::default(),
                required: Default::default(),
                permission_error: None,
                deny_write: false,
            });
            let authority: Arc<dyn HostClient> = host.clone();
            let connection = connection(url.as_str());
            let server = tokio::spawn(async move {
                let (mut socket, _) = listener.accept().await.unwrap();
                for _ in 0..3 {
                    let mut head = Vec::new();
                    while !head.ends_with(b"\r\n\r\n") {
                        head.push(socket.read_u8().await.unwrap());
                        assert!(head.len() < 8192);
                    }
                    assert!(head.starts_with(b"GET /files "));
                    socket
                        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
                        .await
                        .unwrap();
                }
            });
            let mut polling = ProviderHttpPreparation::default();
            let mut next_call = ProviderHttpPreparation::default();
            for _ in 0..2 {
                let client = polling
                    .authorize_route(
                        &authority,
                        url.clone(),
                        &connection,
                        WebHttpRoute::default(),
                    )
                    .await
                    .unwrap();
                assert_eq!(
                    client
                        .send(client.get(url.clone()))
                        .await
                        .unwrap()
                        .text()
                        .await
                        .unwrap(),
                    "ok"
                );
            }
            let client = next_call
                .authorize_route(
                    &authority,
                    url.clone(),
                    &connection,
                    WebHttpRoute::default(),
                )
                .await
                .unwrap();
            assert_eq!(
                client
                    .send(client.get(url.clone()))
                    .await
                    .unwrap()
                    .text()
                    .await
                    .unwrap(),
                "ok"
            );
            server.await.unwrap();
            assert_eq!(host.required.load(Ordering::Relaxed), 3);
            assert_eq!(host.seen.lock().unwrap().len(), 3);

            let denied: Arc<dyn HostClient> = Arc::new(AddressHost {
                allowed: None,
                denied: PermissionQuery::Deny {
                    reason: "test denial".into(),
                },
                seen: Default::default(),
                required: Default::default(),
                permission_error: None,
                deny_write: false,
            });
            let error = next_call
                .authorize_route(&denied, url, &connection, WebHttpRoute::default())
                .await
                .err()
                .unwrap();
            assert_eq!(error.kind, PluginErrorKind::PolicyDenied);
        })
        .await;
    }

    #[tokio::test]
    async fn pre_submission_denials_keep_their_kind_and_leave_no_upload_record_or_request() {
        use crate::cloud_media::{Service, UploadInput};
        use crate::provider_api::{Family, ResourceInput};
        use agena_plugin_sdk::ToolInvokeContext;
        agena_process::sandbox::scope_enabled(false, async {
            let workspace = crate::TestDirectory::new();
            std::fs::write(workspace.0.join("input.txt"), b"workspace input").unwrap();
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            let url = format!("http://{}/v1", listener.local_addr().unwrap());
            let host = Arc::new(AddressHost {
                allowed: Some(listener.local_addr().unwrap()),
                denied: PermissionQuery::Deny {
                    reason: "test denial".into(),
                },
                seen: Default::default(),
                required: Default::default(),
                permission_error: Some(PluginErrorKind::UserDeclined),
                deny_write: true,
            });
            let authority: Arc<dyn HostClient> = host.clone();
            let layout = agena_storage_layout::StorageLayout::new(workspace.0.join("data"));
            let service = || Service {
                provider: "chatgpt",
                root: &workspace.0,
                host: &authority,
                connection: connection(&url),
                anthropic_version: "2023-06-01",
                layout: layout.clone(),
            };
            let context = ToolInvokeContext {
                tool_name: "file_upload",
                session_id: 1,
                call_id: 2,
                workspace_root: workspace.0.to_str().unwrap(),
                caller: None,
                cancellation: Default::default(),
            };
            let error = service()
                .upload(
                    &context,
                    &UploadInput {
                        path: "input.txt".into(),
                        expected_sha256: None,
                        expires_in_seconds: None,
                    },
                )
                .await
                .unwrap_err();
            assert_eq!(error.kind, PluginErrorKind::UserDeclined);
            assert_eq!(host.required.load(Ordering::Relaxed), 1);
            assert!(!layout.artifacts_dir(&workspace.0).exists());

            let error = crate::provider_api::invoke(
                service(),
                Family::Images,
                serde_json::from_value::<ResourceInput>(serde_json::json!({"action":"list"}))
                    .unwrap(),
            )
            .await
            .unwrap_err();
            assert_eq!(error.kind, PluginErrorKind::InvalidParams);
            let error = crate::provider_api::invoke(
                service(),
                Family::Speech,
                serde_json::from_value(serde_json::json!({"output_path":"audio.wav"})).unwrap(),
            )
            .await
            .unwrap_err();
            assert_eq!(error.kind, PluginErrorKind::UserDeclined);
            assert_eq!(host.required.load(Ordering::Relaxed), 1);
            assert!(!workspace.0.join("audio.wav").exists());
            assert_eq!(
                listener.accept().unwrap_err().kind(),
                std::io::ErrorKind::WouldBlock
            );
        })
        .await;
    }
}
