use std::{collections::BTreeMap, net::IpAddr, sync::Arc};

use agena_plugin_host::{
    PluginHost,
    sdk::{
        PluginErrorKind,
        provider_auth::{
            METHOD_DISCOVER_MODELS, METHOD_FLOW_CONTINUE, METHOD_FLOW_START, METHOD_RESOLVE,
            METHOD_REVOKE, METHOD_SIGN_REQUEST,
        },
    },
};
use agena_provider::{
    AuthDiscoverModelsRequest, AuthDiscoverModelsResponse, AuthFlowContinueRequest,
    AuthFlowStartRequest, AuthFlowStep, AuthMethodDescriptor, AuthMethodId, AuthResolveRequest,
    AuthResolveResponse, AuthRevokeRequest, AuthRevokeResponse, AuthSignRequest, AuthSignResponse,
    PROVIDER_AUTH_API_VERSION, PROVIDER_AUTH_SERVICE, ProviderErrorKind,
};
use agena_runtime_config::{ProviderKind, ResolvedProviderConfig};
use async_trait::async_trait;
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;
use url::{Host, Url};

use crate::ProviderError;

/// Host-side operations for a provider authentication method.
#[async_trait]
pub trait ProviderAuthMethod: Send + Sync {
    /// Returns the static descriptor declaring this method's ID, flows, schema, and capabilities.
    fn descriptor(&self) -> &AuthMethodDescriptor;

    /// Returns a stable non-secret principal fingerprint derivable synchronously from static
    /// method configuration or environment when no vault credential is bound.
    fn static_principal_fingerprint(&self, _config: &BTreeMap<String, Value>) -> Option<String> {
        None
    }

    /// Begins an interactive login flow and returns the initial `AuthFlowStep`.
    async fn flow_start(&self, req: AuthFlowStartRequest) -> Result<AuthFlowStep, ProviderError>;
    /// Advances an in-progress login flow with user input, OAuth callback data, or a poll tick.
    async fn flow_continue(
        &self,
        req: AuthFlowContinueRequest,
    ) -> Result<AuthFlowStep, ProviderError>;
    /// Resolves request-time authentication headers, query parameters, or endpoint overrides.
    async fn resolve(&self, req: AuthResolveRequest) -> Result<AuthResolveResponse, ProviderError>;

    /// Resolve within the endpoint scope of a configured provider. The explicit
    /// base URL comes from the host and is never added to the plugin's RPC input.
    #[doc(hidden)]
    async fn resolve_for_provider(
        &self,
        req: AuthResolveRequest,
        _explicit_base_url: Option<&str>,
    ) -> Result<AuthResolveResponse, ProviderError> {
        self.resolve(req).await
    }

    /// Signs an outgoing HTTP request when `supports_request_signing` is enabled.
    async fn sign_request(&self, _req: AuthSignRequest) -> Result<AuthSignResponse, ProviderError> {
        Err(unsupported(self.descriptor(), "request signing"))
    }

    /// Discovers available models through the auth method when `supports_model_discovery` is enabled.
    async fn discover_models(
        &self,
        _req: AuthDiscoverModelsRequest,
    ) -> Result<AuthDiscoverModelsResponse, ProviderError> {
        Err(unsupported(self.descriptor(), "model discovery"))
    }

    /// Revokes a stored credential upstream when supported by the method.
    async fn revoke(&self, _req: AuthRevokeRequest) -> Result<AuthRevokeResponse, ProviderError> {
        Ok(AuthRevokeResponse { revoked: false })
    }
}

pub(crate) fn unsupported(descriptor: &AuthMethodDescriptor, operation: &str) -> ProviderError {
    ProviderError::Config(format!(
        "auth method {} does not support {operation}",
        descriptor.id
    ))
}

/// Approve a method-supplied endpoint against its declared hosts or the host
/// explicitly configured for this provider.
pub fn validate_endpoint_override(
    override_url: &str,
    allowed_endpoint_hosts: &[String],
    explicit_provider_base_url: Option<&str>,
) -> Result<String, ProviderError> {
    let url = parse_http_endpoint(override_url).ok_or_else(|| {
        ProviderError::Config(
            "auth endpoint override must be an absolute HTTP URL without user info".into(),
        )
    })?;
    let host = url.host().expect("parsed HTTP endpoint has a host");
    let is_loopback = match host {
        Host::Domain(domain) => domain == "localhost" || domain == "localhost.",
        Host::Ipv4(ip) => ip.is_loopback(),
        Host::Ipv6(ip) => IpAddr::V6(ip).to_canonical().is_loopback(),
    };
    if url.scheme() != "https" && !is_loopback {
        return Err(ProviderError::Config(
            "auth endpoint override requires HTTPS outside loopback".into(),
        ));
    }
    let host_name = normalized_host(&host);
    let matches_explicit_host = explicit_provider_base_url
        .and_then(parse_http_endpoint)
        .and_then(|base| base.host().map(|host| normalized_host(&host)))
        .is_some_and(|allowed| allowed == host_name);
    if !matches_explicit_host
        && !allowed_endpoint_hosts.iter().any(|pattern| {
            if let Some(suffix) = pattern.strip_prefix("*.") {
                return matches!(host, Host::Domain(_))
                    && matches!(Host::parse(suffix), Ok(Host::Domain(suffix))
                        if host_name.strip_suffix(suffix.strip_suffix('.').unwrap_or(&suffix))
                            .is_some_and(|prefix| prefix.len() > 1 && prefix.ends_with('.')));
            }
            if let Some(prefix) = pattern.strip_suffix(".*") {
                let prefix = prefix.to_ascii_lowercase();
                let valid_prefix = !prefix.is_empty()
                    && !prefix.contains(['.', '*', '%'])
                    && prefix
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-');
                return valid_prefix
                    && matches!(host, Host::Domain(_))
                    && host_name
                        .strip_prefix(&format!("{prefix}."))
                        .is_some_and(|rest| {
                            !rest.starts_with('.')
                                && !rest.ends_with('.')
                                && rest.contains('.')
                                && matches!(Host::parse(rest), Ok(Host::Domain(_)))
                        });
            }
            let parsed = pattern
                .parse::<IpAddr>()
                .map(|ip| match ip {
                    IpAddr::V4(ip) => Host::Ipv4(ip),
                    IpAddr::V6(ip) => Host::Ipv6(ip),
                })
                .or_else(|_| Host::parse(pattern));
            parsed.is_ok_and(|allowed| host_name == normalized_host(&allowed))
        })
    {
        return Err(ProviderError::Config(
            "auth endpoint override host is not allowed".into(),
        ));
    }
    Ok(url.into())
}

fn parse_http_endpoint(value: &str) -> Option<Url> {
    let (_, rest) = value.split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    if authority.is_empty()
        || authority.contains('@')
        || value.contains('\\')
        || value
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return None;
    }
    let url = Url::parse(value).ok()?;
    (matches!(url.scheme(), "http" | "https")
        && url.has_host()
        && url.username().is_empty()
        && url.password().is_none())
    .then_some(url)
}

fn normalized_host(host: &Host<impl AsRef<str>>) -> String {
    match host {
        Host::Domain(domain) => {
            let domain = domain.as_ref();
            domain
                .strip_suffix('.')
                .unwrap_or(domain)
                .to_ascii_lowercase()
        }
        Host::Ipv4(ip) => ip.to_string(),
        Host::Ipv6(ip) => ip.to_string(),
    }
}

/// Routes a single method to its owning plugin. The vault is never exposed to
/// the plugin. Host callers retrieve payloads by both descriptor ID and owner.
pub struct PluginAuthMethodAdapter {
    host: Arc<PluginHost>,
    plugin_id: String,
    descriptor: AuthMethodDescriptor,
    exports_revoke: bool,
}

impl PluginAuthMethodAdapter {
    /// Creates a plugin-backed auth adapter after verifying the method ID belongs to `plugin_id`.
    pub fn new(
        host: Arc<PluginHost>,
        plugin_id: String,
        mut descriptor: AuthMethodDescriptor,
    ) -> Result<Self, ProviderError> {
        if !descriptor.id.is_allowed_for_plugin(&plugin_id) {
            return Err(ProviderError::Config(format!(
                "auth method {} is outside plugin {plugin_id} ownership",
                descriptor.id
            )));
        }
        descriptor.owner_plugin = Some(plugin_id.clone());
        let exports_revoke = host.plugins().iter().any(|plugin| {
            plugin.key().to_string() == plugin_id
                && plugin.manifest.services.exports.iter().any(|export| {
                    export.id == PROVIDER_AUTH_SERVICE
                        && export.api_version == PROVIDER_AUTH_API_VERSION
                        && export
                            .methods
                            .iter()
                            .any(|method| method.id == METHOD_REVOKE)
                })
        });
        Ok(Self {
            host,
            plugin_id,
            descriptor,
            exports_revoke,
        })
    }

    fn require_method(&self, method: &AuthMethodId) -> Result<(), ProviderError> {
        if *method != self.descriptor.id {
            return Err(ProviderError::Config(
                "provider-auth RPC method ID does not match the selected method".into(),
            ));
        }
        Ok(())
    }

    async fn invoke<R: DeserializeOwned>(
        &self,
        method_id: &AuthMethodId,
        rpc: &str,
        input: impl Serialize + Send,
    ) -> Result<R, ProviderError> {
        self.require_method(method_id)?;
        let input = serde_json::to_value(input).map_err(|_| {
            ProviderError::Internal(format!("could not encode provider-auth {rpc} input"))
        })?;
        let output = self
            .host
            .invoke_provider_auth_service(
                &self.plugin_id,
                rpc,
                input,
                &self.descriptor.allowed_auth_origins,
            )
            .await
            .map_err(|error| {
                let (kind, retryable) = match error.kind {
                    PluginErrorKind::Timeout => (ProviderErrorKind::Timeout, true),
                    PluginErrorKind::Disconnected | PluginErrorKind::HostUnavailable => {
                        (ProviderErrorKind::Unavailable, true)
                    }
                    PluginErrorKind::InvalidParams | PluginErrorKind::NotImplemented => {
                        (ProviderErrorKind::Misconfiguration, false)
                    }
                    _ => (ProviderErrorKind::Internal, false),
                };
                // The RPC diagnostic can echo input that contained credentials.
                ProviderError::classified(
                    self.descriptor.id.as_ref(),
                    kind,
                    format!("provider-auth {rpc} failed ({:?})", error.kind),
                    retryable,
                )
            })?;
        serde_json::from_value(output).map_err(|_| {
            ProviderError::classified(
                self.descriptor.id.as_ref(),
                ProviderErrorKind::MalformedResponse,
                format!("invalid provider-auth {rpc} response"),
                false,
            )
        })
    }
}

#[async_trait]
impl ProviderAuthMethod for PluginAuthMethodAdapter {
    fn descriptor(&self) -> &AuthMethodDescriptor {
        &self.descriptor
    }

    async fn flow_start(&self, req: AuthFlowStartRequest) -> Result<AuthFlowStep, ProviderError> {
        self.invoke(&req.method_id, METHOD_FLOW_START, &req).await
    }

    async fn flow_continue(
        &self,
        req: AuthFlowContinueRequest,
    ) -> Result<AuthFlowStep, ProviderError> {
        self.invoke(&req.method_id, METHOD_FLOW_CONTINUE, &req)
            .await
    }

    async fn resolve(&self, req: AuthResolveRequest) -> Result<AuthResolveResponse, ProviderError> {
        self.resolve_for_provider(req, None).await
    }

    async fn resolve_for_provider(
        &self,
        req: AuthResolveRequest,
        explicit_base_url: Option<&str>,
    ) -> Result<AuthResolveResponse, ProviderError> {
        let mut result: AuthResolveResponse =
            self.invoke(&req.method_id, METHOD_RESOLVE, &req).await?;
        result.endpoint_override = result
            .endpoint_override
            .as_deref()
            .map(|url| {
                validate_endpoint_override(
                    url,
                    &self.descriptor.allowed_endpoint_hosts,
                    explicit_base_url,
                )
            })
            .transpose()?;
        Ok(result)
    }

    async fn sign_request(&self, req: AuthSignRequest) -> Result<AuthSignResponse, ProviderError> {
        if !self.descriptor.supports_request_signing {
            return Err(unsupported(&self.descriptor, "request signing"));
        }
        self.invoke(&req.method_id, METHOD_SIGN_REQUEST, &req).await
    }

    async fn discover_models(
        &self,
        req: AuthDiscoverModelsRequest,
    ) -> Result<AuthDiscoverModelsResponse, ProviderError> {
        if !self.descriptor.supports_model_discovery {
            return Err(unsupported(&self.descriptor, "model discovery"));
        }
        self.invoke(&req.method_id, METHOD_DISCOVER_MODELS, &req)
            .await
    }

    async fn revoke(&self, req: AuthRevokeRequest) -> Result<AuthRevokeResponse, ProviderError> {
        self.require_method(&req.method_id)?;
        if !self.exports_revoke {
            return Ok(AuthRevokeResponse { revoked: false });
        }
        self.invoke(&req.method_id, METHOD_REVOKE, &req).await
    }
}

/// Error encountered while describing or registering a plugin-exported auth method.
#[derive(Debug, thiserror::Error)]
#[error("provider-auth registration for plugin {plugin_id} failed: {error}")]
pub struct PluginAuthRegistrationError {
    /// Plugin key that exported or attempted to export the auth method.
    pub plugin_id: String,
    /// Method identifier that failed registration, if discovery succeeded.
    pub method_id: Option<AuthMethodId>,
    /// Underlying registration or validation failure.
    #[source]
    pub error: ProviderError,
}

/// Registry of built-in and plugin-exported `ProviderAuthMethod` implementations.
#[derive(Default)]
pub struct AuthMethodRegistry {
    methods: BTreeMap<AuthMethodId, Arc<dyn ProviderAuthMethod>>,
}

impl AuthMethodRegistry {
    /// Creates an empty `AuthMethodRegistry`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers `method`, failing if its `AuthMethodId` is already present.
    pub fn register(&mut self, method: Arc<dyn ProviderAuthMethod>) -> Result<(), ProviderError> {
        let id = &method.descriptor().id;
        match self.methods.entry(id.clone()) {
            std::collections::btree_map::Entry::Vacant(entry) => {
                entry.insert(method);
                Ok(())
            }
            std::collections::btree_map::Entry::Occupied(_) => Err(ProviderError::Config(format!(
                "auth method {id} is already registered"
            ))),
        }
    }

    /// Discovers and registers all provider-auth methods exported by plugins in `host`.
    pub async fn register_from_plugin_host(
        &mut self,
        host: &Arc<PluginHost>,
    ) -> Vec<PluginAuthRegistrationError> {
        let mut errors = Vec::new();
        for plugin_id in host.provider_auth_exporters() {
            let descriptors = match host.describe_provider_auth_methods(&plugin_id).await {
                Ok(descriptors) => descriptors,
                Err(error) => {
                    errors.push(PluginAuthRegistrationError {
                        plugin_id,
                        method_id: None,
                        error: ProviderError::Config(error.to_string()),
                    });
                    continue;
                }
            };
            for descriptor in descriptors {
                let method_id = descriptor.id.clone();
                let result =
                    PluginAuthMethodAdapter::new(host.clone(), plugin_id.clone(), descriptor)
                        .and_then(|adapter| self.register(Arc::new(adapter)));
                if let Err(error) = result {
                    errors.push(PluginAuthRegistrationError {
                        plugin_id: plugin_id.clone(),
                        method_id: Some(method_id),
                        error,
                    });
                }
            }
        }
        errors
    }

    /// Looks up a registered `ProviderAuthMethod` by `id`.
    pub fn get(&self, id: &AuthMethodId) -> Option<Arc<dyn ProviderAuthMethod>> {
        self.methods.get(id).cloned()
    }

    /// Returns descriptors for all registered authentication methods.
    pub fn list_descriptors(&self) -> Vec<AuthMethodDescriptor> {
        self.methods
            .values()
            .map(|method| method.descriptor().clone())
            .collect()
    }

    /// Validates a provider's auth configuration and enabled adapter protocols against the registered method.
    pub fn validate_provider_config(
        &self,
        provider_id: &str,
        config: &ResolvedProviderConfig,
    ) -> Result<Arc<dyn ProviderAuthMethod>, ProviderError> {
        let method = self.require(&config.auth.method)?;
        let descriptor = method.descriptor();
        validate_method_config(descriptor, &config.auth.config)?;
        for (&kind, adapter) in &config.adapters {
            let protocol = protocol_name(kind);
            if adapter.enabled && !descriptor.supports_protocol(protocol) {
                return Err(ProviderError::Config(format!(
                    "provider {provider_id}: auth method {} does not support adapter {protocol}",
                    descriptor.id
                )));
            }
        }
        Ok(method)
    }

    pub(crate) fn require(
        &self,
        id: &AuthMethodId,
    ) -> Result<Arc<dyn ProviderAuthMethod>, ProviderError> {
        self.get(id)
            .ok_or_else(|| ProviderError::Config(format!("auth method {id} is not registered")))
    }
}

pub(crate) fn validate_method_config(
    descriptor: &AuthMethodDescriptor,
    config: &BTreeMap<String, Value>,
) -> Result<(), ProviderError> {
    let value = Value::Object(
        config
            .iter()
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect(),
    );
    descriptor
        .config_schema
        .validate_value(&value)
        .map_err(|error| {
            ProviderError::Config(format!(
                "invalid config for auth method {}: {error}",
                descriptor.id
            ))
        })
}

pub(crate) fn protocol_name(kind: ProviderKind) -> &'static str {
    match kind {
        ProviderKind::Ollama => "ollama",
        ProviderKind::OpenAiResponses => "openai_responses",
        ProviderKind::OpenAiChatCompletions => "openai_chat_completions",
        ProviderKind::Anthropic => "anthropic",
        ProviderKind::Gemini => "gemini",
        ProviderKind::GeminiInteractions => "gemini_interactions",
        ProviderKind::Gitlab => "gitlab",
        ProviderKind::AmazonBedrock => "amazon_bedrock",
    }
}
