use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, LazyLock, Mutex},
    time::SystemTime,
};

use agena_provider::{AuthData, OpenAiResponsesBackendConfig, ProviderCredentialAuthConfig};
use agena_runtime_config::{
    ConfigEnvironment, ProcessEnvironment, ProviderApiAuthConfig, ProviderAuthConfig,
    ProviderGitlabAuthConfig, ResolvedProviderConfig,
};
use agena_secret_store::{FileSecretStore, SecretStore};
use sha2::{Digest, Sha256};

use crate::{
    ProviderError,
    provider::auth::{AuthStore, with_auth_store_write},
};

pub const PROVIDER_SECRET_NAMESPACE: &str = "agena.provider";

/// Managed API keys and OAuth records use the same private secret backend as
/// MCP and plugins. Saving or refreshing a credential never rewrites config.
#[derive(Clone)]
pub struct ProviderSecretCredentialStore {
    secrets: Arc<dyn SecretStore>,
    file: Option<PathBuf>,
}

#[derive(Clone, PartialEq, Eq)]
struct StoreFileVersion {
    modified: SystemTime,
    len: u64,
    #[cfg(unix)]
    device: u64,
    #[cfg(unix)]
    inode: u64,
}

impl StoreFileVersion {
    fn read(path: &std::path::Path) -> Option<Self> {
        let metadata = path.metadata().ok()?;
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        Some(Self {
            modified: metadata.modified().ok()?,
            len: metadata.len(),
            #[cfg(unix)]
            device: metadata.dev(),
            #[cfg(unix)]
            inode: metadata.ino(),
        })
    }
}

type StoreReadCache = HashMap<(PathBuf, String), (StoreFileVersion, AuthData)>;
static MANAGED_API_KEYS: LazyLock<Mutex<StoreReadCache>> = LazyLock::new(Mutex::default);

impl std::fmt::Debug for ProviderSecretCredentialStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProviderSecretCredentialStore")
            .finish_non_exhaustive()
    }
}

impl Default for ProviderSecretCredentialStore {
    fn default() -> Self {
        Self::new()
    }
}

impl ProviderSecretCredentialStore {
    pub fn new() -> Self {
        Self::at(ProcessEnvironment.storage_layout().secrets_dir())
    }

    pub fn at(directory: PathBuf) -> Self {
        let namespace_digest = hex::encode(Sha256::digest(PROVIDER_SECRET_NAMESPACE.as_bytes()));
        let file = directory.join(format!("{namespace_digest}.enc"));
        Self {
            secrets: Arc::new(FileSecretStore::at(directory, PROVIDER_SECRET_NAMESPACE)),
            file: Some(file),
        }
    }

    pub async fn get_async(&self, provider_id: &str) -> Result<Option<AuthData>, ProviderError> {
        let store = self.clone();
        let id = provider_id.to_owned();
        crate::provider::auth::run_auth_store_operation(move || store.get(&id)).await
    }

    pub fn with_secret_store(secrets: Arc<dyn SecretStore>) -> Self {
        Self {
            secrets,
            file: None,
        }
    }
}

impl AuthStore for ProviderSecretCredentialStore {
    fn get(&self, provider_id: &str) -> Result<Option<AuthData>, ProviderError> {
        let cache_key = self
            .file
            .as_ref()
            .map(|file| (file.clone(), provider_id.to_owned()));
        let version = self.file.as_deref().and_then(StoreFileVersion::read);
        if let (Some(key), Some(version)) = (&cache_key, &version)
            && let Some((_, credential)) = MANAGED_API_KEYS
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .get(key)
                .filter(|(cached, _)| cached == version)
        {
            return Ok(Some(credential.clone()));
        }

        let credential = self
            .secrets
            .get_secret(provider_id)
            .map_err(|error| ProviderError::Config(error.to_string()))?
            .map(|value| {
                serde_json::from_str(&value).map_err(|_| {
                    ProviderError::Config("invalid managed provider credential".to_owned())
                })
            })
            .transpose()?;
        if let Some(key) = cache_key {
            let unchanged_version =
                version.filter(|version| StoreFileVersion::read(&key.0).as_ref() == Some(version));
            let mut cache = MANAGED_API_KEYS
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if let (Some(version), Some(credential @ AuthData::Api { .. })) =
                (unchanged_version, &credential)
            {
                cache.insert(key, (version, credential.clone()));
            } else {
                cache.remove(&key);
            }
        }
        Ok(credential)
    }

    fn refresh_scope(&self) -> Option<String> {
        Some(self.file.as_ref().map_or_else(
            || format!("managed-store:{:p}", Arc::as_ptr(&self.secrets)),
            |path| format!("managed-store:{}", path.display()),
        ))
    }

    fn set(&self, provider_id: &str, auth: AuthData) -> Result<(), ProviderError> {
        with_auth_store_write(|| self.set_unlocked(provider_id, auth))
    }

    fn remove(&self, provider_id: &str) -> Result<(), ProviderError> {
        with_auth_store_write(|| self.secrets.delete_secret(provider_id))
            .map_err(|error| ProviderError::Config(error.to_string()))
    }

    fn commit_login(&self, provider_id: &str, auth: AuthData) -> Result<(), ProviderError> {
        self.set(provider_id, auth)
    }

    fn forget_login(&self, provider_id: &str) -> Result<(), ProviderError> {
        self.remove(provider_id)
    }

    fn replace_if_current(
        &self,
        provider_id: &str,
        expected: &AuthData,
        updated: AuthData,
    ) -> Result<Option<AuthData>, ProviderError> {
        with_auth_store_write(|| {
            let current = self.get(provider_id)?;
            if current.as_ref() != Some(expected) {
                return Ok(current);
            }
            self.set_unlocked(provider_id, updated.clone())?;
            Ok(Some(updated))
        })
    }
}

impl ProviderSecretCredentialStore {
    fn set_unlocked(&self, provider_id: &str, auth: AuthData) -> Result<(), ProviderError> {
        if matches!(auth, AuthData::OAuth { issuer: None, .. }) {
            return Err(ProviderError::Config(
                "managed OAuth credential requires an issuer".to_owned(),
            ));
        }
        let encoded = serde_json::to_string(&auth).map_err(|_| {
            ProviderError::Config("cannot encode managed provider credential".to_owned())
        })?;
        self.secrets
            .set_secret(provider_id, &encoded)
            .map_err(|error| ProviderError::Config(error.to_string()))
    }
}

/// Resolve a managed record without exposing the secret backend to adapters.
pub fn managed_provider_auth_data(provider_id: &str) -> Result<Option<AuthData>, ProviderError> {
    ProviderSecretCredentialStore::new().get(provider_id)
}

pub fn provider_auth_data(resolved: &ResolvedProviderConfig) -> Option<AuthData> {
    match &resolved.auth {
        ProviderAuthConfig::None => None,
        ProviderAuthConfig::Api(api) => secret_auth_data(api),
        ProviderAuthConfig::Credential(config) => config.credential().cloned(),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
/// OAuth target of a provider credential flow.
pub enum ProviderOAuthTarget {
    OpenAi,
    Gitlab { instance_url: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Device-auth target of a provider credential flow.
pub enum ProviderDeviceAuthTarget {
    OpenAi,
    Copilot,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
/// Error resolving a provider auth target.
pub enum ProviderAuthTargetError {
    #[error(
        "provider auth target is ambiguous because multiple compatible providers are configured"
    )]
    AmbiguousProvider,
    #[error(
        "provider auth target is ambiguous because multiple GitLab configurations are available"
    )]
    AmbiguousGitlab,
}

pub fn provider_supports_openai_oauth(resolved: &ResolvedProviderConfig) -> bool {
    matches!(
        resolved.auth,
        ProviderAuthConfig::Credential(ProviderCredentialAuthConfig::OpenaiChatgpt { .. })
    ) && resolved.adapters.values().any(|adapter| {
        matches!(
            &adapter.definition,
            super::ProviderAdapterDefinition::OpenAiResponses(config)
                if matches!(
                    config.options.backend,
                    OpenAiResponsesBackendConfig::ChatgptCodex
                )
        )
    })
}

pub fn provider_has_gitlab_adapter(resolved: &ResolvedProviderConfig) -> bool {
    matches!(
        resolved.auth,
        ProviderAuthConfig::Api(ref api)
            if api.gitlab().is_some()
    ) || resolved.adapters.values().any(|adapter| {
        matches!(
            adapter.definition,
            super::ProviderAdapterDefinition::Gitlab(_)
        )
    }) || matches!(
        resolved.auth,
        ProviderAuthConfig::Credential(ProviderCredentialAuthConfig::Gitlab { .. })
    )
}

pub const GITLAB_DEFAULT_INSTANCE: &str = "https://gitlab.com";
pub const GITLAB_DEFAULT_GATEWAY: &str = "https://cloud.gitlab.com";
pub const OPENAI_CODEX_BASE_URL: &str = "https://chatgpt.com/backend-api/codex";
pub const COPILOT_PUBLIC_BASE_URL: &str = "https://api.githubcopilot.com";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitlabEndpoints {
    pub instance_url: String,
    pub ai_gateway_url: String,
}

/// GitLab auth owns the connection when it specifies an endpoint. A unique
/// Direct Access adapter endpoint is the fallback for older configurations.
pub fn provider_gitlab_endpoints(
    resolved: &ResolvedProviderConfig,
) -> Result<Option<GitlabEndpoints>, ProviderAuthTargetError> {
    if !provider_has_gitlab_adapter(resolved) {
        return Ok(None);
    }
    let (instance, gateway) = match &resolved.auth {
        ProviderAuthConfig::Api(api) => api
            .gitlab()
            .map(|config| (config.instance_url, config.ai_gateway_url))
            .unwrap_or_default(),
        ProviderAuthConfig::Credential(config) => config
            .gitlab()
            .map(|config| (config.instance_url.clone(), config.ai_gateway_url.clone()))
            .unwrap_or_default(),
        ProviderAuthConfig::None => (None, None),
    };
    let adapters = resolved
        .adapters
        .values()
        .filter_map(|adapter| match &adapter.definition {
            super::ProviderAdapterDefinition::Gitlab(options) if adapter.enabled => Some(options),
            _ => None,
        });
    let one_endpoint =
        |configured: Option<String>,
         fallback: &str,
         from_adapter: fn(&agena_runtime_config::GitlabProviderOptions) -> Option<&str>|
         -> Result<String, ProviderAuthTargetError> {
            if let Some(configured) = normalize_text(configured.as_deref()) {
                return Ok(configured);
            }
            let urls = adapters
                .clone()
                .filter_map(from_adapter)
                .filter_map(|value| normalize_text(Some(value)))
                .map(|url| url.trim_end_matches('/').to_owned())
                .collect::<std::collections::BTreeSet<_>>();
            if urls.len() > 1 {
                return Err(ProviderAuthTargetError::AmbiguousGitlab);
            }
            Ok(urls
                .into_iter()
                .next()
                .unwrap_or_else(|| fallback.to_owned()))
        };
    Ok(Some(GitlabEndpoints {
        instance_url: one_endpoint(instance, GITLAB_DEFAULT_INSTANCE, |options| {
            options.instance_url.as_deref()
        })?,
        ai_gateway_url: one_endpoint(gateway, GITLAB_DEFAULT_GATEWAY, |options| {
            options.ai_gateway_url.as_deref()
        })?,
    }))
}

pub fn provider_gitlab_instance_url(resolved: &ResolvedProviderConfig) -> Option<String> {
    provider_gitlab_endpoints(resolved)
        .ok()
        .flatten()
        .map(|endpoints| endpoints.instance_url)
}

pub fn copilot_connection_base(auth: Option<&AuthData>) -> String {
    auth.and_then(AuthData::enterprise_url)
        .map(|domain| {
            format!(
                "https://copilot-api.{}",
                domain
                    .trim()
                    .trim_start_matches("https://")
                    .trim_start_matches("http://")
                    .trim_end_matches('/')
            )
        })
        .unwrap_or_else(|| COPILOT_PUBLIC_BASE_URL.to_owned())
}

pub fn provider_supports_copilot_device(resolved: &ResolvedProviderConfig) -> bool {
    matches!(
        resolved.auth,
        ProviderAuthConfig::Credential(ProviderCredentialAuthConfig::GithubCopilot { .. })
    ) && resolved.adapters.values().any(|adapter| {
        matches!(
            &adapter.definition,
            super::ProviderAdapterDefinition::OpenAiResponses(config)
                if matches!(
                    config.options.backend,
                    OpenAiResponsesBackendConfig::Api
                )
        ) || matches!(
            &adapter.definition,
            super::ProviderAdapterDefinition::OpenAiChatCompletions(_)
        )
    })
}

pub fn provider_supports_api_key_write(resolved: &ResolvedProviderConfig) -> bool {
    match resolved.auth {
        ProviderAuthConfig::Api(_) => {
            !provider_supports_openai_oauth(resolved) && !provider_supports_copilot_device(resolved)
        }
        ProviderAuthConfig::Credential(_) => false,
        ProviderAuthConfig::None => false,
    }
}

pub fn resolve_provider_oauth_target(
    resolved: &ResolvedProviderConfig,
) -> Result<Option<ProviderOAuthTarget>, ProviderAuthTargetError> {
    let openai = provider_supports_openai_oauth(resolved);
    let gitlab = provider_has_gitlab_adapter(resolved);
    match (openai, gitlab) {
        (true, false) => Ok(Some(ProviderOAuthTarget::OpenAi)),
        (false, true) => provider_gitlab_instance_url(resolved)
            .map(|instance_url| ProviderOAuthTarget::Gitlab { instance_url })
            .map(Some)
            .ok_or(ProviderAuthTargetError::AmbiguousGitlab),
        (false, false) => Ok(None),
        _ => Err(ProviderAuthTargetError::AmbiguousProvider),
    }
}

pub fn resolve_provider_device_auth_target(
    resolved: &ResolvedProviderConfig,
) -> Result<Option<ProviderDeviceAuthTarget>, ProviderAuthTargetError> {
    let openai = provider_supports_openai_oauth(resolved);
    let copilot = provider_supports_copilot_device(resolved);
    match (openai, copilot) {
        (true, false) => Ok(Some(ProviderDeviceAuthTarget::OpenAi)),
        (false, true) => Ok(Some(ProviderDeviceAuthTarget::Copilot)),
        (false, false) => Ok(None),
        _ => Err(ProviderAuthTargetError::AmbiguousProvider),
    }
}

fn secret_auth_data(secret: &ProviderApiAuthConfig) -> Option<AuthData> {
    if let Some(key) = normalize_text(secret.api_key()) {
        return Some(AuthData::Api { key });
    }
    if let Some(gitlab) = secret.gitlab() {
        return gitlab_auth_data(&gitlab);
    }
    None
}

fn gitlab_auth_data(secret: &ProviderGitlabAuthConfig) -> Option<AuthData> {
    if let Some(credential) = secret.access.credential().cloned() {
        return Some(credential);
    }
    if let Some(key) = secret
        .access
        .api_key_source()
        .and_then(|source| normalize_text(source.inline()))
    {
        return Some(AuthData::Api { key });
    }
    None
}

fn normalize_text(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
}
