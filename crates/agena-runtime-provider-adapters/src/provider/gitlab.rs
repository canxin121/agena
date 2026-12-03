use std::{
    collections::{BTreeMap, HashMap},
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex},
    time::Duration,
};

use agena_domain::*;
use agena_provider::{
    AdapterDialectPatch, AdapterDiscoveryStatus, AdapterModelDiscovery, AuthResolveReason,
    CapabilityFamily, CompletionRequest, CompletionStreamEvent, GitlabProviderConfig,
    PromptCacheShape, ProviderErrorKind, ProviderModelDiscovery,
};
use agena_runtime_config::ConfigEnvironment;
use agena_runtime_provider::{
    CredentialVault, ResolvedAuthMaterial, StoredCredential,
    provider::media_input::{MediaProtocol, validate},
};
use async_trait::async_trait;
use futures_core::Stream;
use futures_util::{StreamExt, future::join_all};
use reqwest::header::{AUTHORIZATION, HeaderMap, HeaderName, HeaderValue};
use serde::Deserialize;
use serde_json::Value;

use super::{core::remap_stream_event_provider_id, model_pagination::ModelPagination};
use crate::{
    ProviderError,
    auth_methods::{gitlab_duo, static_api_key},
    provider::{
        AnthropicAdapter, AnthropicAdapterOptions, CompletionResponse, ManagedCredential,
        ModelRuntime, OpenAiChatCompletionsAdapter, OpenAiChatCompletionsAdapterOptions,
        OpenAiResponsesAdapter, OpenAiResponsesAdapterOptions, authenticated,
        should_retry_credential, utils,
    },
};

const PROVIDER_ID: &str = "gitlab";
const ADAPTER_KIND: &str = "gitlab";
const DIRECT_ACCESS_CACHE_TTL: Duration = Duration::from_secs(25 * 60);
const DIRECT_ACCESS_EXPIRY_MARGIN: Duration = Duration::from_secs(60);
const ANTHROPIC_BETA: &str = "context-1m-2025-08-07";
const DUO_WIRE_MODELS: &[(&str, &str)] = &[
    ("duo-chat-opus-4-6", "claude-opus-4-6"),
    ("duo-chat-sonnet-4-6", "claude-sonnet-4-6"),
    ("duo-chat-opus-4-5", "claude-opus-4-5-20251101"),
    ("duo-chat-sonnet-4-5", "claude-sonnet-4-5-20250929"),
    ("duo-chat-haiku-4-5", "claude-haiku-4-5-20251001"),
    ("duo-chat-gpt-5-1", "gpt-5.1-2025-11-13"),
    ("duo-chat-gpt-5-2", "gpt-5.2-2025-12-11"),
    ("duo-chat-gpt-5-mini", "gpt-5-mini-2025-08-07"),
    ("duo-chat-gpt-5-codex", "gpt-5-codex"),
    ("duo-chat-gpt-5-2-codex", "gpt-5.2-codex"),
];

type CompletionStream =
    Pin<Box<dyn Stream<Item = Result<CompletionStreamEvent, ProviderError>> + Send>>;

pub fn default_ai_gateway_headers() -> HashMap<String, String> {
    HashMap::from([(
        reqwest::header::USER_AGENT.as_str().to_owned(),
        AGENA_USER_AGENT.to_owned(),
    )])
}

pub fn default_feature_flags() -> HashMap<String, bool> {
    HashMap::from([
        ("duo_agent_platform_agentic_chat".to_owned(), true),
        ("duo_agent_platform".to_owned(), true),
    ])
}

#[derive(Clone, Copy)]
pub(crate) enum GitlabBackend {
    OpenAiResponses,
    OpenAiChatCompletions,
    Anthropic,
}

impl GitlabBackend {
    fn for_model(model: &str) -> Option<Self> {
        let model = agena_provider::normalized_catalog_model_id(model);
        let duo = model.strip_prefix("duo-chat-");
        let short = duo.unwrap_or(&model);
        if model.contains("claude")
            || duo.is_some_and(|alias| {
                ["opus-", "sonnet-", "haiku-"]
                    .iter()
                    .any(|prefix| alias.starts_with(prefix))
            })
        {
            Some(Self::Anthropic)
        } else if model.contains("codex") {
            Some(Self::OpenAiResponses)
        } else if short.starts_with("gpt-")
            || short.starts_with("chatgpt-")
            || matches!(short.split('-').next(), Some("o1" | "o3" | "o4"))
        {
            Some(Self::OpenAiChatCompletions)
        } else {
            None
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::OpenAiResponses => "openai_responses",
            Self::OpenAiChatCompletions => "openai_chat_completions",
            Self::Anthropic => "anthropic",
        }
    }

    fn gateway(self) -> Gateway {
        match self {
            Self::OpenAiResponses | Self::OpenAiChatCompletions => Gateway::OpenAi,
            Self::Anthropic => Gateway::Anthropic,
        }
    }

    pub(crate) fn proxy_path(self) -> &'static str {
        self.gateway().proxy_path()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Gateway {
    OpenAi,
    Anthropic,
}

impl Gateway {
    fn proxy_path(self) -> &'static str {
        match self {
            Self::OpenAi => "ai/v1/proxy/openai/v1",
            Self::Anthropic => "ai/v1/proxy/anthropic/v1",
        }
    }

    fn discovery_operation(self) -> &'static str {
        match self {
            Self::OpenAi => "list_models.openai_proxy",
            Self::Anthropic => "list_models.anthropic_proxy",
        }
    }

    fn add_default_headers(self, headers: &mut HashMap<String, String>) {
        if matches!(self, Self::Anthropic) {
            utils::ensure_header_case_insensitive(headers, "anthropic-beta", || {
                ANTHROPIC_BETA.to_owned()
            });
        }
    }
}

/// Provider for GitLab.
pub struct GitlabProvider {
    client: reqwest::Client,
    api_key: ManagedCredential,
    vault: Arc<CredentialVault>,
    env: Arc<dyn ConfigEnvironment>,
    dialect: AdapterDialectPatch,
    instance_url: Option<url::Url>,
    ai_gateway_url: String,
    default_model: ModelId,
    backend: Option<GitlabBackend>,
    ai_gateway_headers: HashMap<String, String>,
    feature_flags: BTreeMap<String, bool>,
    direct_access_cache: Mutex<Option<Arc<CachedDirectAccessToken>>>,
    direct_access_refresh: tokio::sync::Mutex<()>,
}

impl GitlabProvider {
    pub fn from_managed_token_with_config(
        client: reqwest::Client,
        token: ManagedCredential,
        vault: Arc<CredentialVault>,
        env: Arc<dyn ConfigEnvironment>,
        config: GitlabProviderConfig,
        dialect: AdapterDialectPatch,
    ) -> Result<Self, ProviderError> {
        let mut ai_gateway_headers = config.ai_gateway_headers;
        ai_gateway_headers.retain(|name, _| !is_authorization(name));

        Ok(Self {
            client,
            api_key: token,
            vault,
            env,
            dialect,
            instance_url: if config.instance_url.is_empty() {
                None
            } else {
                Some(gitlab_duo::instance_url(&config.instance_url)?)
            },
            ai_gateway_url: gitlab_url(&config.ai_gateway_url, "AI gateway")?,
            default_model: ModelId::try_new(config.default_model)
                .map_err(|error| ProviderError::Config(error.to_string()))?,
            backend: None,
            ai_gateway_headers,
            feature_flags: config.feature_flags.into_iter().collect(),
            direct_access_cache: Mutex::new(None),
            direct_access_refresh: tokio::sync::Mutex::new(()),
        })
    }

    pub(crate) fn with_backend(mut self, backend: GitlabBackend) -> Self {
        self.backend = Some(backend);
        self
    }

    fn mapped_model(model: &str) -> String {
        let model = match model {
            "claude-sonnet-4-5" => "duo-chat-sonnet-4-5",
            model => model,
        };
        DUO_WIRE_MODELS
            .iter()
            .find_map(|(alias, wire)| (*alias == model).then_some(*wire))
            .unwrap_or(model)
            .to_owned()
    }

    fn backend(&self, model: &str) -> Result<GitlabBackend, ProviderError> {
        let inferred = GitlabBackend::for_model(model);
        if let Some(backend) = self.backend {
            if inferred.is_some_and(|model_backend| model_backend.gateway() != backend.gateway()) {
                return Err(ProviderError::classified(
                    PROVIDER_ID,
                    ProviderErrorKind::InvalidRequest,
                    format!(
                        "GitLab model `{model}` is incompatible with the `{}` adapter",
                        backend.label()
                    ),
                    false,
                ));
            }
            return Ok(backend);
        }
        Ok(inferred.unwrap_or(GitlabBackend::OpenAiChatCompletions))
    }

    fn listed_model(&self, raw_model_id: String, display_name: Option<String>) -> Option<Model> {
        let id = ModelId::try_new(raw_model_id).ok()?;
        let catalog_source = DUO_WIRE_MODELS
            .iter()
            .find_map(|(alias, wire)| (*wire == id.as_ref()).then_some(*alias))
            .unwrap_or(id.as_ref());
        let catalog_model_id = agena_provider::catalog_model_id_for_raw(catalog_source)
            .and_then(|id| ModelId::try_new(id).ok());
        let capability_model = catalog_model_id.as_ref().unwrap_or(&id);
        Some(Model {
            provider_id: ProviderId::new(PROVIDER_ID),
            adapter_id: None,
            capabilities: self.model_capabilities(capability_model),
            metadata: self.model_metadata(capability_model),
            id,
            catalog_model_id,
            display_name: utils::normalize_optional_text(display_name),
            native_compaction: true,
            thinking_modes: Vec::new(),
            speed_modes: BTreeMap::new(),
        })
    }

    async fn discover_duo_models(&self) -> Result<ProviderModelDiscovery, ProviderError> {
        const OPERATION: &str = "list_models.duo";
        const QUERY: &str = "query AgenaDuoModels {
            aiChatAvailableModels {
                selectableModels { ref name }
                defaultModel { ref name }
                pinnedModel { ref name }
            }
        }";

        let auth = self.resolve_instance_auth(false).await?;
        let (response, _) = self
            .send_instance_json(
                auth,
                "api/graphql",
                OPERATION,
                serde_json::json!({ "query": QUERY }),
            )
            .await?;
        let payload: DuoModelsResponse =
            utils::parse_json_response_logged(PROVIDER_ID, ADAPTER_KIND, OPERATION, response)
                .await?;
        self.duo_model_discovery(payload)
    }

    fn duo_model_discovery(
        &self,
        payload: DuoModelsResponse,
    ) -> Result<ProviderModelDiscovery, ProviderError> {
        let mut models = BTreeMap::new();
        if let Some(catalog) = payload.data.and_then(|data| data.available_models) {
            for entry in catalog
                .selectable_models
                .into_iter()
                .flatten()
                .chain(catalog.default_model)
                .chain(catalog.pinned_model)
            {
                if let Some(model) = self.listed_model(entry.reference, entry.name) {
                    models.entry(model.id.clone()).or_insert(model);
                }
            }
        }
        if models.is_empty() {
            return Err(ProviderError::classified(
                PROVIDER_ID,
                ProviderErrorKind::Unavailable,
                "GitLab Duo GraphQL did not return any available models",
                false,
            ));
        }
        let models = models.into_values().filter(|model| {
            self.backend.is_none_or(|backend| {
                GitlabBackend::for_model(model.id.as_ref())
                    .is_some_and(|model_backend| model_backend.gateway() == backend.gateway())
            })
        });
        let mut discovery = ProviderModelDiscovery::from_models(models.collect());
        if !payload.errors.is_empty() {
            report_partial_discovery(
                &mut discovery,
                "GitLab Duo GraphQL returned errors with its model list".into(),
            );
        }
        Ok(discovery)
    }

    async fn fetch_gateway_models(
        &self,
        probe: &mut GatewayProbe,
        token: &CachedDirectAccessToken,
    ) -> Result<(), ProviderError> {
        let operation = probe.gateway.discovery_operation();
        let headers = Self::gateway_discovery_headers(probe.gateway, token)?;
        loop {
            let endpoint = &probe.endpoint;
            utils::adapter_log_http_request_prepared(
                PROVIDER_ID,
                ADAPTER_KIND,
                operation,
                "GET",
                endpoint,
                headers.iter().filter_map(|(name, value)| {
                    value.to_str().ok().map(|value| (name.as_str(), value))
                }),
                None,
            );
            let response = utils::send_request_builder(
                PROVIDER_ID,
                self.client.get(endpoint).headers(headers.clone()),
            )
            .await?;
            let mut page: Value =
                utils::parse_json_response_logged(PROVIDER_ID, ADAPTER_KIND, operation, response)
                    .await?;
            let next = probe
                .pagination
                .next_page(&mut page)
                .map_err(remap_delegate_error);
            let page: GatewayModelList =
                utils::parse_json_value(PROVIDER_ID, "GitLab gateway model list", page)?;
            for entry in page.into_items() {
                if let Some(model) = self.listed_model(entry.id, entry.display_name.or(entry.name))
                {
                    probe.models.entry(model.id.clone()).or_insert(model);
                }
            }
            let Some(next) = next? else { return Ok(()) };
            probe.endpoint = next;
        }
    }

    fn gateway_discovery_headers(
        gateway: Gateway,
        token: &CachedDirectAccessToken,
    ) -> Result<HeaderMap, ProviderError> {
        let mut configured = token.headers.clone();
        gateway.add_default_headers(&mut configured);
        if matches!(gateway, Gateway::Anthropic) {
            utils::ensure_header_case_insensitive(&mut configured, "anthropic-version", || {
                "2023-06-01".to_owned()
            });
        }
        let mut headers = HeaderMap::new();
        for (name, value) in configured {
            let name = HeaderName::from_bytes(name.as_bytes())
                .map_err(|_| ProviderError::Config("invalid GitLab gateway header name".into()))?;
            let value = HeaderValue::from_str(&value).map_err(|_| {
                ProviderError::Config(format!("invalid value for GitLab gateway header {name}"))
            })?;
            headers.insert(name, value);
        }
        let mut bearer = HeaderValue::from_str(&format!("Bearer {}", token.token))
            .map_err(|_| malformed_token())?;
        bearer.set_sensitive(true);
        headers.insert(AUTHORIZATION, bearer);
        Ok(headers)
    }

    async fn discover_gateway_models(
        &self,
        gateways: &[Gateway],
    ) -> Result<ProviderModelDiscovery, ProviderError> {
        let mut probes = gateways
            .iter()
            .copied()
            .map(|gateway| GatewayProbe::new(gateway, &self.ai_gateway_url))
            .collect::<Result<Vec<_>, _>>()?;
        let token = self.get_direct_access_token().await?;
        join_all(
            probes
                .iter_mut()
                .map(|probe| self.run_gateway_probe(probe, &token)),
        )
        .await;

        if probes.iter().any(GatewayProbe::rejected_token) {
            match self.renew_rejected_token(&token).await {
                Ok(Some(replacement)) => {
                    join_all(
                        probes
                            .iter_mut()
                            .filter(|probe| probe.rejected_token())
                            .map(|probe| self.run_gateway_probe(probe, &replacement)),
                    )
                    .await;
                    if probes.iter().any(GatewayProbe::rejected_token) {
                        self.invalidate_direct_access_cache(&replacement);
                    }
                }
                Ok(None) => {}
                Err(error) => {
                    if let Some(probe) = probes.iter_mut().find(|probe| probe.rejected_token()) {
                        probe.error = Some(error);
                    }
                }
            }
        }

        let mut models = BTreeMap::new();
        let mut failures = Vec::new();
        for probe in probes {
            for (id, model) in probe.models {
                models.entry(id).or_insert(model);
            }
            if let Some(error) = probe.error {
                failures.push((probe.gateway.discovery_operation(), error));
            }
        }
        if models.is_empty() && !failures.is_empty() {
            let (_, error) = failures
                .into_iter()
                .max_by_key(|(_, error)| discovery_error_priority(error))
                .expect("checked for at least one failed discovery");
            return Err(error);
        }

        let mut discovery = ProviderModelDiscovery::from_models(models.into_values().collect());
        for (operation, error) in failures {
            report_partial_discovery(
                &mut discovery,
                format!(
                    "GitLab {operation} failed ({:?})",
                    error.provider_error_kind()
                ),
            );
        }
        Ok(discovery)
    }

    async fn run_gateway_probe(&self, probe: &mut GatewayProbe, token: &CachedDirectAccessToken) {
        probe.error = self.fetch_gateway_models(probe, token).await.err();
    }

    async fn discover_models_with_fallback(
        &self,
        gateways: &[Gateway],
    ) -> Result<ProviderModelDiscovery, ProviderError> {
        match self.discover_duo_models().await {
            Ok(discovery) => Ok(discovery),
            Err(error) => {
                tracing::debug!(
                    kind = ?error.provider_error_kind(),
                    "GitLab Duo GraphQL discovery is unavailable; probing AI Gateway model lists"
                );
                match self.discover_gateway_models(gateways).await {
                    Err(gateway_error)
                        if discovery_error_priority(&error)
                            > discovery_error_priority(&gateway_error) =>
                    {
                        Err(error)
                    }
                    gateway => gateway,
                }
            }
        }
    }

    fn cached_direct_access_token(&self) -> Option<Arc<CachedDirectAccessToken>> {
        self.direct_access_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .filter(|cached| cached.refresh_at_ms > now_ms())
            .cloned()
    }

    async fn read_credential(&self) -> Result<Option<StoredCredential>, ProviderError> {
        let Some(id) = self.api_key.credential_id().cloned() else {
            return Ok(None);
        };
        static READS: agena_async::BlockingPool = agena_async::BlockingPool::new(4);
        let vault = self.vault.clone();
        let method = self.api_key.method_id().clone();
        let owner = self.api_key.descriptor().owner_plugin.clone();
        READS
            .run(move || {
                vault
                    .get_for_owner(&id, &method, owner.as_deref())?
                    .map(Some)
                    .ok_or_else(|| {
                        ProviderError::Config(format!("credential {id} is missing or expired"))
                    })
            })
            .await
            .map_err(|error| {
                ProviderError::Internal(format!("GitLab credential vault read failed: {error}"))
            })?
    }

    async fn resolve_instance_auth(&self, force: bool) -> Result<InstanceAuth, ProviderError> {
        let reason = if force {
            AuthResolveReason::Unauthorized401
        } else {
            AuthResolveReason::Initial
        };
        for attempt in 0..3 {
            let auth = self
                .api_key
                .resolve_auth(force && attempt == 0, reason)
                .await?;
            // ManagedCredential caches auth material. Verify the vault version
            // before using that material or any downstream Direct Access token.
            let stored = self.read_credential().await?;
            if stored.as_ref().map(|credential| credential.version) != auth.credential_version {
                self.api_key.invalidate_cache();
                continue;
            }
            let issuer = if self.api_key.method_id().as_ref() == agena_provider::BUILTIN_GITLAB_DUO
            {
                stored
                    .as_ref()
                    .map(|record| gitlab_duo::oauth_instance(&record.payload))
                    .transpose()?
                    .flatten()
            } else {
                None
            };
            if let Some(issuer) = &issuer
                && self
                    .instance_url
                    .as_ref()
                    .is_some_and(|configured| !utils::same_provider_origin(issuer, configured))
            {
                return Err(ProviderError::classified(
                    PROVIDER_ID,
                    ProviderErrorKind::Authentication,
                    "GitLab OAuth credential was issued by a different origin",
                    false,
                ));
            }
            let instance_url = auth
                .endpoint_override
                .clone()
                .or_else(|| issuer.or_else(|| self.instance_url.clone()).map(Into::into))
                .unwrap_or_else(|| gitlab_duo::DEFAULT_INSTANCE.to_owned());
            return Ok(InstanceAuth {
                material: auth,
                instance_url,
            });
        }
        Err(ProviderError::classified(
            PROVIDER_ID,
            ProviderErrorKind::Authentication,
            "GitLab credential changed repeatedly during authorization",
            true,
        ))
    }

    async fn get_direct_access_token(&self) -> Result<Arc<CachedDirectAccessToken>, ProviderError> {
        let auth = self.resolve_instance_auth(false).await?;
        if let Some(token) = self
            .cached_direct_access_token()
            .filter(|token| token.identity.matches(&auth))
        {
            return Ok(token);
        }
        let _refresh = self.direct_access_refresh.lock().await;
        for _ in 0..3 {
            let auth = self.resolve_instance_auth(false).await?;
            if let Some(token) = self
                .cached_direct_access_token()
                .filter(|token| token.identity.matches(&auth))
            {
                return Ok(token);
            }
            let token = Arc::new(self.negotiate_direct_access(auth).await?);
            let current = self.resolve_instance_auth(false).await?;
            if !token.identity.matches(&current) {
                continue;
            }
            *self
                .direct_access_cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(token.clone());
            return Ok(token);
        }
        Err(ProviderError::classified(
            PROVIDER_ID,
            ProviderErrorKind::Authentication,
            "GitLab credential changed repeatedly during Direct Access negotiation",
            true,
        ))
    }

    fn invalidate_direct_access_cache(&self, rejected: &Arc<CachedDirectAccessToken>) {
        let mut cache = self
            .direct_access_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // The Arc identifies the exact token generation used by the failed request.
        if cache
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, rejected))
        {
            *cache = None;
        }
    }

    async fn renew_rejected_token(
        &self,
        rejected: &Arc<CachedDirectAccessToken>,
    ) -> Result<Option<Arc<CachedDirectAccessToken>>, ProviderError> {
        self.invalidate_direct_access_cache(rejected);
        let replacement = self.get_direct_access_token().await?;
        Ok(
            (replacement.token != rejected.token || replacement.identity != rejected.identity)
                .then_some(replacement),
        )
    }

    async fn negotiate_direct_access(
        &self,
        auth: InstanceAuth,
    ) -> Result<CachedDirectAccessToken, ProviderError> {
        const OPERATION: &str = "direct_access.token";

        let body = if self.feature_flags.is_empty() {
            serde_json::json!({})
        } else {
            serde_json::json!({ "feature_flags": self.feature_flags })
        };
        // A gateway rejection only invalidates Direct Access. Only this POST
        // can establish that the underlying GitLab credential was rejected.
        let (response, auth) = self
            .send_instance_json(
                auth,
                "api/v4/ai/third_party_agents/direct_access",
                OPERATION,
                body,
            )
            .await?;
        let parsed: DirectAccessResponse =
            utils::parse_json_response_logged(PROVIDER_ID, ADAPTER_KIND, OPERATION, response)
                .await?;
        let now = now_ms();
        let expires_at_ms = direct_access_expires_at_ms(&parsed, now)
            .unwrap_or(now + DIRECT_ACCESS_CACHE_TTL.as_millis() as i64);
        let remaining_ms = expires_at_ms.saturating_sub(now);
        if remaining_ms <= 0
            || parsed.token.trim().is_empty()
            || HeaderValue::from_str(&parsed.token).is_err()
        {
            return Err(malformed_token());
        }
        let margin_ms = (remaining_ms / 10).min(DIRECT_ACCESS_EXPIRY_MARGIN.as_millis() as i64);
        Ok(CachedDirectAccessToken {
            credential: static_api_key(self.vault.clone(), self.env.clone(), parsed.token.clone()),
            identity: DirectAccessIdentity {
                fingerprint: auth.material.principal_fingerprint,
                version: auth.material.credential_version,
                instance_url: auth.instance_url,
            },
            token: parsed.token,
            headers: self.proxy_headers(parsed.headers),
            refresh_at_ms: expires_at_ms - margin_ms,
        })
    }

    async fn send_instance_json(
        &self,
        auth: InstanceAuth,
        path: &str,
        operation: &str,
        body: Value,
    ) -> Result<(reqwest::Response, InstanceAuth), ProviderError> {
        let body = utils::prepare_request_body(body, BTreeMap::new()).await?;
        let (response, auth) = self
            .send_instance_attempt(auth, path, operation, &body, false)
            .await?;
        if !should_retry_credential(response.status())
            || !self.api_key.descriptor().supports_refresh
        {
            return Ok((response, auth));
        }
        let next = self.resolve_instance_auth(true).await?;
        let signing = self.api_key.supports_request_signing();
        if auth.material == next.material && auth.instance_url == next.instance_url && !signing {
            return Ok((response, auth));
        }
        drop(response);
        let force_sign = signing && auth.material == next.material;
        self.send_instance_attempt(next, path, operation, &body, force_sign)
            .await
    }

    async fn send_instance_attempt(
        &self,
        mut auth: InstanceAuth,
        path: &str,
        operation: &str,
        body: &utils::PreparedJsonBody,
        mut force_sign: bool,
    ) -> Result<(reqwest::Response, InstanceAuth), ProviderError> {
        for _ in 0..3 {
            let endpoint = utils::append_provider_url_path(&auth.instance_url, path)?;
            let protected: Vec<_> = auth.material.headers.keys().map(String::as_str).collect();
            let configured = BTreeMap::from([
                ("content-type".to_owned(), "application/json".to_owned()),
                ("user-agent".to_owned(), AGENA_USER_AGENT.to_owned()),
            ]);
            utils::adapter_log_http_request_prepared_with_protected(
                PROVIDER_ID,
                ADAPTER_KIND,
                operation,
                "POST",
                &endpoint,
                &configured,
                Some(body),
                &protected,
            );
            let headers = utils::resolved_request_headers_with_protected_async(
                PROVIDER_ID,
                configured,
                &protected,
            )
            .await?;
            let mut request = utils::apply_resolved_request_headers(
                self.client.post(endpoint).body(body.bytes()),
                &headers,
            )
            .build()?;
            authenticated::apply_query(request.url_mut(), &auth.material.query_params);
            authenticated::insert_auth_headers(
                request.headers_mut(),
                auth.material.headers.clone(),
            )?;
            let url = request.url().as_str().to_owned();
            authenticated::apply_signature(
                &self.api_key,
                "POST",
                &url,
                request.headers_mut(),
                &body.bytes(),
                force_sign,
            )
            .await?;
            force_sign = false;
            if self.api_key.supports_request_signing() && self.api_key.credential_id().is_some() {
                let current = self.resolve_instance_auth(false).await?;
                if current.material.credential_version != auth.material.credential_version {
                    auth = current;
                    continue;
                }
            }
            return Ok((self.client.execute(request).await?, auth));
        }
        Err(ProviderError::Provider(
            "credential changed repeatedly while signing the GitLab request".into(),
        ))
    }

    fn proxy_headers(&self, gateway_headers: HashMap<String, String>) -> HashMap<String, String> {
        let mut headers = default_ai_gateway_headers();
        for (name, value) in gateway_headers {
            if !is_authorization(&name)
                && !["x-api-key", "user-agent", "originator"]
                    .iter()
                    .any(|protected| name.eq_ignore_ascii_case(protected))
            {
                utils::insert_header_case_insensitive(&mut headers, name, value);
            }
        }
        for (name, value) in &self.ai_gateway_headers {
            utils::insert_header_case_insensitive(&mut headers, name.clone(), value.clone());
        }
        headers
    }

    fn delegate(
        &self,
        backend: GitlabBackend,
        model: &ModelId,
        token: &CachedDirectAccessToken,
    ) -> Result<Box<dyn ModelRuntime>, ProviderError> {
        let gateway = backend.gateway();
        let proxy_url =
            utils::append_provider_url_path(&self.ai_gateway_url, backend.proxy_path())?;
        // The shared credential transport replays a 401 only if it can obtain
        // a different secret. The outer GitLab transport owns token renewal.
        let credential = token.credential.clone();
        let mut headers = token.headers.clone();
        gateway.add_default_headers(&mut headers);
        let client = self.client.clone();
        let model = model.as_ref();
        Ok(match backend {
            GitlabBackend::OpenAiResponses => {
                Box::new(OpenAiResponsesAdapter::new_managed_with_options(
                    "openai",
                    client,
                    credential,
                    proxy_url,
                    model,
                    OpenAiResponsesAdapterOptions {
                        backend: self
                            .dialect
                            .openai_responses_backend
                            .unwrap_or_default()
                            .into(),
                        profile: gitlab_openai_profile(&self.dialect),
                        rules: self.dialect.request_rules.clone(),
                        extra_headers: headers,
                        ..OpenAiResponsesAdapterOptions::default()
                    },
                ))
            }
            GitlabBackend::OpenAiChatCompletions => {
                Box::new(OpenAiChatCompletionsAdapter::new_managed_with_options(
                    "openai",
                    client,
                    credential,
                    proxy_url,
                    model,
                    OpenAiChatCompletionsAdapterOptions {
                        capability_family: CapabilityFamily::OpenAiCompatible,
                        profile: gitlab_openai_profile(&self.dialect),
                        rules: self.dialect.request_rules.clone(),
                        extra_headers: headers,
                        ..OpenAiChatCompletionsAdapterOptions::default()
                    },
                ))
            }
            GitlabBackend::Anthropic => Box::new(AnthropicAdapter::new_managed_with_options(
                "anthropic",
                client,
                credential,
                proxy_url,
                model,
                AnthropicAdapterOptions {
                    auth_header: AUTHORIZATION.as_str().to_owned(),
                    auth_scheme: Some("Bearer".to_owned()),
                    profile: match self.dialect.anthropic_profile {
                        Some(agena_provider::AnthropicDialectProfile::GithubCopilot) => {
                            agena_provider::AnthropicProfile::GithubCopilot
                        }
                        _ => agena_provider::AnthropicProfile::Standard,
                    },
                    rules: self.dialect.request_rules.clone(),
                    extra_headers: headers,
                    ..AnthropicAdapterOptions::default()
                },
            )),
        })
    }

    async fn complete_with_delegate<T, Fut>(
        &self,
        mut request: CompletionRequest,
        send: impl Fn(Box<dyn ModelRuntime>, CompletionRequest) -> Fut + Send,
    ) -> Result<T, ProviderError>
    where
        Fut: Future<Output = Result<T, ProviderError>> + Send,
    {
        request.model = ModelId::try_new(Self::mapped_model(request.model.as_ref()))
            .map_err(|error| ProviderError::Config(error.to_string()))?;
        request
            .request_override
            .headers
            .retain(|name, _| !is_authorization(name));
        let backend = self.backend(request.model.as_ref())?;
        let token = self.get_direct_access_token().await?;
        let delegate = self.delegate(backend, &request.model, &token)?;
        match send(delegate, request.clone()).await {
            Err(error) if is_unauthorized(&error) => {
                let Some(replacement) = self.renew_rejected_token(&token).await? else {
                    return Err(remap_delegate_error(error));
                };
                let delegate = self.delegate(backend, &request.model, &replacement)?;
                let result = send(delegate, request).await;
                if result.as_ref().is_err_and(is_unauthorized) {
                    self.invalidate_direct_access_cache(&replacement);
                }
                result.map_err(remap_delegate_error)
            }
            result => result.map_err(remap_delegate_error),
        }
    }
}

#[async_trait]
impl ModelRuntime for GitlabProvider {
    fn id(&self) -> &str {
        PROVIDER_ID
    }

    fn default_model(&self) -> &ModelId {
        &self.default_model
    }

    fn capability_family(&self) -> Option<CapabilityFamily> {
        Some(
            self.dialect
                .capability_family
                .map_or(CapabilityFamily::Gitlab, Into::into),
        )
    }

    fn validate_media_inputs_for_adapter(
        &self,
        _: Option<&AdapterId>,
        model: &ModelId,
        attachments: &[AttachmentItem],
    ) -> Result<(), ProviderError> {
        let protocol = match self.backend(&Self::mapped_model(model.as_ref()))? {
            GitlabBackend::OpenAiResponses => MediaProtocol::OpenAiResponses,
            GitlabBackend::OpenAiChatCompletions => MediaProtocol::OpenAiChat,
            GitlabBackend::Anthropic => MediaProtocol::Anthropic,
        };
        validate(protocol, attachments)
    }

    fn prompt_cache_shape(&self, model: &ModelId) -> Option<PromptCacheShape> {
        let mapped_model = Self::mapped_model(model.as_ref());
        let backend = self.backend(&mapped_model).ok()?;
        let mut route_headers = self.cached_direct_access_token().map_or_else(
            || self.proxy_headers(HashMap::new()),
            |cached| cached.headers.clone(),
        );
        backend.gateway().add_default_headers(&mut route_headers);

        let mut shape = PromptCacheShape::from_fields(
            PROVIDER_ID,
            [
                ("auth_scope", self.api_key.prompt_cache_scope()),
                (
                    "instance_url",
                    self.instance_url.as_ref().map_or_else(
                        || gitlab_duo::DEFAULT_INSTANCE.to_owned(),
                        |url| url.as_str().to_owned(),
                    ),
                ),
                ("ai_gateway_url", self.ai_gateway_url.clone()),
                (
                    "ai_gateway_headers",
                    PromptCacheShape::json_field_value(&utils::prompt_cache_header_entries(
                        &route_headers,
                    )),
                ),
                ("mapped_model", mapped_model),
                ("backend", backend.label().to_owned()),
            ],
        );
        if !self.feature_flags.is_empty() {
            shape.extend_prefixed(
                "direct_access",
                &PromptCacheShape::from_fields(
                    PROVIDER_ID,
                    [(
                        "feature_flags",
                        PromptCacheShape::json_field_value(&self.feature_flags),
                    )],
                ),
            );
        }
        Some(shape)
    }

    async fn list_models(&self) -> Result<Vec<Model>, ProviderError> {
        Ok(self
            .discover_models()
            .await?
            .models
            .into_iter()
            .map(|entry| entry.model)
            .collect())
    }

    async fn discover_models(&self) -> Result<ProviderModelDiscovery, ProviderError> {
        if self.api_key.descriptor().supports_model_discovery {
            let auth = self.resolve_instance_auth(false).await?;
            let protocol = self.backend.map_or(ADAPTER_KIND, GitlabBackend::label);
            let models = self
                .api_key
                .discover_models(protocol, Some(&auth.instance_url))
                .await?;
            return Ok(ProviderModelDiscovery::from_models(models));
        }
        match self.backend {
            Some(backend) => {
                self.discover_models_with_fallback(&[backend.gateway()])
                    .await
            }
            None => {
                self.discover_models_with_fallback(&[Gateway::OpenAi, Gateway::Anthropic])
                    .await
            }
        }
    }

    async fn complete(
        &self,
        request: CompletionRequest,
    ) -> Result<CompletionResponse, ProviderError> {
        let mut response = self
            .complete_with_delegate(request, |delegate, request| async move {
                delegate.complete(request).await
            })
            .await?;
        response.provider_id = ProviderId::new(PROVIDER_ID);
        Ok(response)
    }

    async fn complete_stream(
        &self,
        request: CompletionRequest,
    ) -> Result<CompletionStream, ProviderError> {
        let stream = self
            .complete_with_delegate(request, |delegate, request| async move {
                delegate.complete_stream(request).await
            })
            .await?;
        let provider_id = ProviderId::new(PROVIDER_ID);
        Ok(Box::pin(stream.map(move |item| {
            item.map(|event| remap_stream_event_provider_id(&provider_id, event))
                .map_err(remap_delegate_error)
        })))
    }
}

fn gitlab_openai_profile(dialect: &AdapterDialectPatch) -> agena_provider::OpenAiProfile {
    match dialect.openai_profile {
        Some(agena_provider::OpenAiDialectProfile::GithubCopilot) => {
            agena_provider::OpenAiProfile::GithubCopilot
        }
        _ => agena_provider::OpenAiProfile::Standard,
    }
}

struct InstanceAuth {
    material: ResolvedAuthMaterial,
    instance_url: String,
}

#[derive(PartialEq, Eq)]
struct DirectAccessIdentity {
    fingerprint: String,
    version: Option<u64>,
    instance_url: String,
}

impl DirectAccessIdentity {
    fn matches(&self, auth: &InstanceAuth) -> bool {
        self.fingerprint == auth.material.principal_fingerprint
            && self.version == auth.material.credential_version
            && self.instance_url == auth.instance_url
    }
}

struct CachedDirectAccessToken {
    credential: ManagedCredential,
    identity: DirectAccessIdentity,
    token: String,
    headers: HashMap<String, String>,
    refresh_at_ms: i64,
}

#[derive(Deserialize)]
struct DirectAccessResponse {
    token: String,
    #[serde(default)]
    headers: HashMap<String, String>,
    expires_in: Option<u64>,
    expires_at: Option<Value>,
    expires_at_ms: Option<i64>,
}

#[derive(Deserialize)]
struct DuoModelsResponse {
    data: Option<DuoModelsData>,
    #[serde(default)]
    errors: Vec<serde::de::IgnoredAny>,
}

#[derive(Deserialize)]
struct DuoModelsData {
    #[serde(rename = "aiChatAvailableModels")]
    available_models: Option<DuoModels>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DuoModels {
    selectable_models: Option<Vec<DuoModel>>,
    default_model: Option<DuoModel>,
    pinned_model: Option<DuoModel>,
}

#[derive(Deserialize)]
struct DuoModel {
    #[serde(rename = "ref")]
    reference: String,
    name: Option<String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum GatewayModelList {
    Wrapped {
        #[serde(alias = "models")]
        data: Vec<GatewayModel>,
    },
    Bare(Vec<GatewayModel>),
}

impl GatewayModelList {
    fn into_items(self) -> Vec<GatewayModel> {
        match self {
            Self::Wrapped { data } | Self::Bare(data) => data,
        }
    }
}

#[derive(Deserialize)]
struct GatewayModel {
    id: String,
    display_name: Option<String>,
    name: Option<String>,
}

struct GatewayProbe {
    gateway: Gateway,
    endpoint: String,
    pagination: ModelPagination,
    models: BTreeMap<ModelId, Model>,
    error: Option<ProviderError>,
}

impl GatewayProbe {
    fn new(gateway: Gateway, base_url: &str) -> Result<Self, ProviderError> {
        let endpoint =
            utils::append_provider_url_path(base_url, &format!("{}/models", gateway.proxy_path()))?;
        Ok(Self {
            gateway,
            pagination: ModelPagination::new(&endpoint)?,
            endpoint,
            models: BTreeMap::new(),
            error: None,
        })
    }

    fn rejected_token(&self) -> bool {
        self.error.as_ref().is_some_and(is_unauthorized)
    }
}

fn report_partial_discovery(discovery: &mut ProviderModelDiscovery, warning: String) {
    tracing::warn!(provider = PROVIDER_ID, %warning, "GitLab model discovery returned a partial catalog");
    discovery.complete = false;
    discovery.adapters.push(AdapterModelDiscovery {
        adapter_id: None,
        status: AdapterDiscoveryStatus::Discovered,
        warning: Some(warning),
    });
}

fn is_unauthorized(error: &ProviderError) -> bool {
    matches!(error, ProviderError::HttpStatus { status, .. } if should_retry_credential(*status))
}

fn discovery_error_priority(error: &ProviderError) -> u8 {
    use reqwest::StatusCode;
    match error {
        _ if error.provider_error_kind() == Some(ProviderErrorKind::Authentication) => 2,
        ProviderError::HttpStatus {
            status:
                StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED | StatusCode::NOT_IMPLEMENTED,
            ..
        }
        | ProviderError::ProviderClassified {
            kind: ProviderErrorKind::Unavailable,
            retryable: false,
            ..
        } => 0,
        _ => 1,
    }
}

fn remap_delegate_error(mut error: ProviderError) -> ProviderError {
    match &mut error {
        ProviderError::HttpStatus { provider, body, .. }
        | ProviderError::ProviderClassified {
            provider,
            message: body,
            ..
        } if provider != PROVIDER_ID => {
            *body = format!("upstream {provider}: {body}");
            *provider = PROVIDER_ID.to_owned();
        }
        _ => {}
    }
    error
}

fn is_authorization(name: &str) -> bool {
    name.trim().eq_ignore_ascii_case(AUTHORIZATION.as_str())
}

fn gitlab_url(value: &str, name: &str) -> Result<String, ProviderError> {
    let mut url = url::Url::parse(value.trim())
        .map_err(|_| ProviderError::Config(format!("invalid GitLab {name} URL")))?;
    utils::append_url_path_segments(&mut url, "")?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err(ProviderError::Config(format!(
            "GitLab {name} URL contains credentials"
        )));
    }
    Ok(utils::normalize_base_url(url.as_str()))
}

fn malformed_token() -> ProviderError {
    ProviderError::classified(
        PROVIDER_ID,
        ProviderErrorKind::MalformedResponse,
        "GitLab returned an unusable Direct Access token",
        false,
    )
}

fn direct_access_expires_at_ms(value: &DirectAccessResponse, now: i64) -> Option<i64> {
    if let Some(ms) = value.expires_at_ms.and_then(normalize_unix_timestamp_ms) {
        return Some(ms);
    }
    if let Some(seconds) = value
        .expires_in
        .filter(|seconds| *seconds > 0)
        .and_then(|seconds| i64::try_from(seconds).ok())
    {
        return Some(now.saturating_add(seconds.saturating_mul(1_000)));
    }

    value
        .expires_at
        .as_ref()
        .and_then(direct_access_expires_at_from_value)
}

fn direct_access_expires_at_from_value(value: &Value) -> Option<i64> {
    match value {
        Value::Number(number) => number.as_i64().and_then(normalize_unix_timestamp_ms),
        Value::String(raw) => {
            let raw = raw.trim();
            if let Ok(parsed) = raw.parse::<i64>() {
                return normalize_unix_timestamp_ms(parsed);
            }

            chrono::DateTime::parse_from_rfc3339(raw)
                .ok()
                .map(|datetime| datetime.timestamp_millis())
        }
        _ => None,
    }
}

fn normalize_unix_timestamp_ms(value: i64) -> Option<i64> {
    match value {
        ..=0 => None,
        1..=10_000_000_000 => Some(value * 1_000),
        _ => Some(value),
    }
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn provider_with_headers(ai_gateway_headers: HashMap<String, String>) -> GitlabProvider {
        let fixture = crate::test_support::TestAuth::new();
        GitlabProvider::from_managed_token_with_config(
            reqwest::Client::new(),
            crate::test_support::api_key("key"),
            fixture.vault.clone(),
            fixture.env.clone(),
            GitlabProviderConfig {
                instance_url: "https://gitlab.example.test".into(),
                ai_gateway_url: "https://gateway.example.test".into(),
                default_model: "test-model".into(),
                ai_gateway_headers,
                feature_flags: HashMap::new(),
            },
            AdapterDialectPatch::default(),
        )
        .unwrap()
    }

    #[test]
    fn gitlab_direct_access_filters_protected_headers_and_prefers_configured_headers() {
        let negotiated = HashMap::from([
            ("User-AGENT".into(), "gateway-agent/1".into()),
            ("ORIGINATOR".into(), "gateway-origin".into()),
            ("X-API-Key".into(), "gateway-key".into()),
            ("AuthORIzation".into(), "gateway-bearer".into()),
            ("X-Route".into(), "gateway-route".into()),
        ]);
        let headers = provider_with_headers(HashMap::new()).proxy_headers(negotiated.clone());
        assert_eq!(
            headers,
            HashMap::from([
                ("user-agent".into(), AGENA_USER_AGENT.into()),
                ("X-Route".into(), "gateway-route".into()),
            ])
        );
        let configured = HashMap::from([
            ("User-Agent".into(), "configured-agent/2".into()),
            ("Originator".into(), "configured-origin".into()),
        ]);
        let mut headers = configured.clone();
        headers.insert("AUTHORIZATION".into(), "configured-bearer".into());
        let provider = provider_with_headers(headers);
        let headers = provider.proxy_headers(negotiated);
        assert_eq!(
            headers,
            configured
                .into_iter()
                .chain([("X-Route".into(), "gateway-route".into())])
                .collect()
        );

        let token = CachedDirectAccessToken {
            credential: crate::test_support::api_key("minted-token"),
            identity: DirectAccessIdentity {
                fingerprint: "test-fingerprint".into(),
                version: None,
                instance_url: "https://gitlab.example.test".into(),
            },
            token: "minted-token".into(),
            headers,
            refresh_at_ms: i64::MAX,
        };
        let headers = GitlabProvider::gateway_discovery_headers(Gateway::OpenAi, &token).unwrap();
        assert_eq!(
            headers.get_all(AUTHORIZATION).iter().collect::<Vec<_>>(),
            [&HeaderValue::from_static("Bearer minted-token")]
        );
    }

    #[test]
    fn gitlab_headers_merge_case_insensitively_and_default_beta_only_for_anthropic() {
        let provider = provider_with_headers(HashMap::from([(
            "X-Gateway-Route".into(),
            "configured".into(),
        )]));
        let openai = provider.proxy_headers(HashMap::from([
            ("x-gateway-route".into(), "negotiated".into()),
            ("X-API-Key".into(), "unused".into()),
        ]));
        assert_eq!(
            openai,
            HashMap::from([
                ("user-agent".into(), AGENA_USER_AGENT.into()),
                ("X-Gateway-Route".into(), "configured".into()),
            ])
        );
        let mut anthropic = openai;
        Gateway::Anthropic.add_default_headers(&mut anthropic);
        assert_eq!(anthropic["anthropic-beta"], ANTHROPIC_BETA);

        let negotiated = provider.proxy_headers(HashMap::from([(
            "Anthropic-Beta".into(),
            "gateway-beta".into(),
        )]));
        let mut headers = negotiated.clone();
        Gateway::Anthropic.add_default_headers(&mut headers);
        assert_eq!(headers, negotiated);
    }

    #[test]
    fn gitlab_discovery_preserves_wire_id_and_separates_catalog_identity() {
        let provider = provider_with_headers(HashMap::new());
        let model = provider
            .listed_model("gpt-5.2-2025-12-11".into(), None)
            .unwrap();
        assert_eq!(model.id.as_ref(), "gpt-5.2-2025-12-11");
        assert_eq!(model.catalog_model_id.unwrap().as_ref(), "gpt-5.2");
    }

    #[test]
    fn gitlab_explicit_routes_filter_duo_discovery_and_reject_cross_family_execution() {
        let discovery = || {
            serde_json::from_value(serde_json::json!({"data":{"aiChatAvailableModels":{
                "selectableModels":[{"ref":"duo-chat-opus-4-6"},{"ref":"duo-chat-gpt-5-2"}],
                "defaultModel":{"ref":"duo-chat-gpt-5-2-codex"},
                "pinnedModel":{"ref":"claude-sonnet-4-6"},
            }}}))
            .unwrap()
        };
        for (backend, expected, incompatible) in [
            (
                GitlabBackend::Anthropic,
                ["claude-sonnet-4-6", "duo-chat-opus-4-6"],
                "duo-chat-gpt-5-2",
            ),
            (
                GitlabBackend::OpenAiResponses,
                ["duo-chat-gpt-5-2", "duo-chat-gpt-5-2-codex"],
                "duo-chat-opus-4-6",
            ),
            (
                GitlabBackend::OpenAiChatCompletions,
                ["duo-chat-gpt-5-2", "duo-chat-gpt-5-2-codex"],
                "duo-chat-opus-4-6",
            ),
        ] {
            let provider = provider_with_headers(HashMap::new()).with_backend(backend);
            let result = provider.duo_model_discovery(discovery()).unwrap();
            assert_eq!(
                result
                    .models
                    .iter()
                    .map(|entry| entry.model.id.as_ref())
                    .collect::<Vec<_>>(),
                expected
            );
            for model in expected {
                let selected = provider
                    .backend(&GitlabProvider::mapped_model(model))
                    .unwrap();
                assert_eq!(selected.label(), backend.label());
            }
            let error = provider
                .backend(&GitlabProvider::mapped_model(incompatible))
                .err()
                .unwrap();
            assert_eq!(
                error.provider_error_kind(),
                Some(ProviderErrorKind::InvalidRequest)
            );
            assert!(!error.retryable());
        }
        assert_eq!(
            provider_with_headers(HashMap::new())
                .duo_model_discovery(discovery())
                .unwrap()
                .models
                .len(),
            4
        );
    }

    #[test]
    fn gitlab_late_rejection_preserves_the_current_token_generation() {
        // A delayed rejection must leave a newer generation cached even if
        // the issuer returned the same token string.
        let provider = provider_with_headers(HashMap::new());
        let token = || {
            Arc::new(CachedDirectAccessToken {
                credential: crate::test_support::api_key("reused-value"),
                identity: DirectAccessIdentity {
                    fingerprint: "test-fingerprint".into(),
                    version: None,
                    instance_url: "https://gitlab.example.test".into(),
                },
                token: "reused-value".into(),
                headers: HashMap::new(),
                refresh_at_ms: i64::MAX,
            })
        };
        let rejected = token();
        let replacement = token();
        *provider.direct_access_cache.lock().unwrap() = Some(replacement.clone());
        provider.invalidate_direct_access_cache(&rejected);
        assert!(Arc::ptr_eq(
            &provider.cached_direct_access_token().unwrap(),
            &replacement
        ));
        provider.invalidate_direct_access_cache(&replacement);
        assert!(provider.cached_direct_access_token().is_none());
    }
}
