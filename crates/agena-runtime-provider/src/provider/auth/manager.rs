use crate::ProviderError;
use agena_provider::{
    AuthData, AuthRefreshStrategy, CopilotDeployment, CredentialIssuer, OAuthTokenResponse,
    OAuthUserInfo,
};
use agena_provider::{DeviceCodeStart, OAuthAuthorizeStart};

use super::{
    AuthStore, exchange_gitlab_oauth_code, exchange_openai_oauth_code, poll_copilot_device_code,
    poll_openai_headless_device_code, refresh_oauth_credential, start_copilot_device_code,
    start_gitlab_oauth, start_openai_browser_oauth, start_openai_headless_device_code,
};

/// Manages provider authentication state.
pub struct AuthManager<S: AuthStore> {
    store: std::sync::Arc<S>,
}

impl<S: AuthStore + 'static> AuthManager<S> {
    pub fn new(store: S) -> Self {
        Self {
            store: std::sync::Arc::new(store),
        }
    }

    pub fn remove(&self, provider_id: &str) -> Result<(), ProviderError> {
        self.store.forget_login(provider_id)
    }

    pub fn set_api_key(
        &self,
        provider_id: &str,
        key: impl Into<String>,
    ) -> Result<(), ProviderError> {
        let key = key.into();
        let key = key.trim();
        if key.is_empty() {
            return Err(ProviderError::Config(format!(
                "{provider_id} api key cannot be empty"
            )));
        }

        self.store.commit_login(
            provider_id,
            AuthData::Api {
                key: key.to_owned(),
            },
        )
    }

    pub fn start_openai_browser_login(
        &self,
        redirect_uri: impl Into<String>,
    ) -> Result<OAuthAuthorizeStart, ProviderError> {
        start_openai_browser_oauth(redirect_uri.into().as_str())
    }

    pub async fn finish_openai_browser_login(
        &self,
        provider_id: &str,
        code: impl Into<String>,
        pkce_verifier: impl Into<String>,
        redirect_uri: impl Into<String>,
    ) -> Result<AuthData, ProviderError> {
        let code = code.into();
        let pkce_verifier = pkce_verifier.into();
        let redirect_uri = redirect_uri.into();
        let token = exchange_openai_oauth_code(
            code.as_str(),
            pkce_verifier.as_str(),
            redirect_uri.as_str(),
            super::OpenAiRefreshTokenRequirement::NonEmpty,
        )
        .await?;
        let auth = oauth_auth_data(
            provider_id,
            CredentialIssuer::OpenaiChatgpt,
            token.refresh,
            token.access,
            token.id_token,
            token.expires_at_ms,
            token.account_id,
            token.chatgpt_account_is_fedramp,
            None,
        )?;
        self.persist_auth(provider_id, auth).await
    }

    pub async fn start_openai_headless_login(&self) -> Result<DeviceCodeStart, ProviderError> {
        start_openai_headless_device_code().await
    }

    pub async fn poll_openai_headless_login(
        &self,
        provider_id: &str,
        device_code: impl Into<String>,
        user_code: impl Into<String>,
    ) -> Result<Option<AuthData>, ProviderError> {
        let device_code = device_code.into();
        let user_code = user_code.into();
        let token =
            poll_openai_headless_device_code(device_code.as_str(), user_code.as_str()).await?;
        let Some(token) = token else {
            return Ok(None);
        };

        let auth = oauth_auth_data(
            provider_id,
            CredentialIssuer::OpenaiChatgpt,
            token.refresh,
            token.access,
            token.id_token,
            token.expires_at_ms,
            token.account_id,
            token.chatgpt_account_is_fedramp,
            None,
        )?;
        self.persist_auth(provider_id, auth).await.map(Some)
    }

    pub async fn refresh_openai_login(&self, provider_id: &str) -> Result<AuthData, ProviderError> {
        self.refresh_login(provider_id, AuthRefreshStrategy::OpenAiOAuth)
            .await
    }

    pub async fn start_copilot_login(
        &self,
        deployment: CopilotDeployment,
    ) -> Result<DeviceCodeStart, ProviderError> {
        let domain = match deployment {
            CopilotDeployment::GitHubCom => "github.com".to_owned(),
            CopilotDeployment::Enterprise { domain } => domain,
        };
        start_copilot_device_code(domain.as_str()).await
    }

    pub async fn poll_copilot_login(
        &self,
        provider_id: &str,
        device_code: impl Into<String>,
        deployment: CopilotDeployment,
    ) -> Result<Option<AuthData>, ProviderError> {
        let device_code = device_code.into();
        let (domain, enterprise_url) = match deployment {
            CopilotDeployment::GitHubCom => ("github.com".to_owned(), None),
            CopilotDeployment::Enterprise { domain } => {
                let normalized = normalize_domain(domain.as_str());
                (normalized.clone(), Some(normalized))
            }
        };

        let token = poll_copilot_device_code(domain.as_str(), device_code.as_str()).await?;
        let Some(token) = token else {
            return Ok(None);
        };

        let auth = oauth_auth_data(
            provider_id,
            CredentialIssuer::GithubCopilot,
            token.refresh,
            token.access,
            token.id_token,
            token.expires_at_ms,
            None,
            token.chatgpt_account_is_fedramp,
            enterprise_url,
        )?;
        self.persist_auth(provider_id, auth).await.map(Some)
    }

    pub fn start_gitlab_login(
        &self,
        instance_url: impl Into<String>,
        redirect_uri: impl Into<String>,
    ) -> Result<OAuthAuthorizeStart, ProviderError> {
        start_gitlab_oauth(instance_url.into().as_str(), redirect_uri.into().as_str())
    }

    pub async fn finish_gitlab_login(
        &self,
        provider_id: &str,
        instance_url: impl Into<String>,
        code: impl Into<String>,
        pkce_verifier: impl Into<String>,
        redirect_uri: impl Into<String>,
    ) -> Result<AuthData, ProviderError> {
        let instance = instance_url.into();
        let code = code.into();
        let pkce_verifier = pkce_verifier.into();
        let redirect_uri = redirect_uri.into();
        let token: OAuthTokenResponse = exchange_gitlab_oauth_code(
            instance.as_str(),
            code.as_str(),
            pkce_verifier.as_str(),
            redirect_uri.as_str(),
        )
        .await?;

        let auth = oauth_auth_data(
            provider_id,
            CredentialIssuer::Gitlab,
            token.refresh,
            token.access,
            token.id_token,
            token.expires_at_ms,
            None,
            token.chatgpt_account_is_fedramp,
            Some(instance),
        )?;
        self.persist_auth(provider_id, auth).await
    }

    pub async fn refresh_gitlab_login(
        &self,
        provider_id: &str,
        instance_url: impl Into<String>,
    ) -> Result<AuthData, ProviderError> {
        self.refresh_login(
            provider_id,
            AuthRefreshStrategy::GitlabOAuth {
                instance_url: instance_url.into(),
            },
        )
        .await
    }

    async fn refresh_login(
        &self,
        provider_id: &str,
        strategy: AuthRefreshStrategy,
    ) -> Result<AuthData, ProviderError> {
        let store = self.store.clone();
        let id = provider_id.to_owned();
        let expected = super::run_auth_store_operation(move || store.get(&id))
            .await?
            .ok_or_else(|| missing_oauth_credential_error(provider_id))?;
        refresh_oauth_credential(
            self.store.clone(),
            provider_id.to_owned(),
            expected,
            strategy,
        )
        .await
    }

    async fn persist_auth(
        &self,
        provider_id: &str,
        auth: AuthData,
    ) -> Result<AuthData, ProviderError> {
        let store = std::sync::Arc::clone(&self.store);
        let provider_id = provider_id.to_owned();
        let stored = auth.clone();
        super::run_auth_store_operation(move || store.commit_login(&provider_id, stored)).await?;
        Ok(auth)
    }
}

#[allow(clippy::too_many_arguments)]
fn oauth_auth_data(
    provider_id: &str,
    issuer: CredentialIssuer,
    refresh: String,
    access: String,
    id_token: Option<String>,
    expires_at_ms: i64,
    account_id: Option<String>,
    chatgpt_account_is_fedramp: bool,
    enterprise_url: Option<String>,
) -> Result<AuthData, ProviderError> {
    oauth_auth_data_with_user(
        provider_id,
        issuer,
        refresh,
        access,
        id_token,
        expires_at_ms,
        account_id,
        chatgpt_account_is_fedramp,
        enterprise_url,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
fn oauth_auth_data_with_user(
    provider_id: &str,
    issuer: CredentialIssuer,
    refresh: String,
    access: String,
    id_token: Option<String>,
    expires_at_ms: i64,
    account_id: Option<String>,
    chatgpt_account_is_fedramp: bool,
    enterprise_url: Option<String>,
    user: Option<OAuthUserInfo>,
) -> Result<AuthData, ProviderError> {
    let auth = AuthData::OAuth {
        issuer: Some(issuer),
        refresh,
        access,
        id_token,
        expires_at_ms,
        account_id,
        chatgpt_account_is_fedramp,
        enterprise_url,
        user,
    };
    validate_auth_data(provider_id, &auth)?;
    Ok(auth)
}

fn validate_auth_data(provider_id: &str, auth: &AuthData) -> Result<(), ProviderError> {
    match auth {
        AuthData::Api { key } => {
            if key.trim().is_empty() {
                return Err(ProviderError::Config(format!(
                    "{provider_id} api key cannot be empty"
                )));
            }
        }
        AuthData::OAuth {
            issuer,
            refresh,
            access,
            user,
            ..
        } => {
            if issuer.is_none() {
                return Err(ProviderError::Config(format!(
                    "{provider_id} oauth credential must include an issuer"
                )));
            }
            if refresh.trim().is_empty() {
                return Err(ProviderError::Config(format!(
                    "{provider_id} oauth refresh token cannot be empty"
                )));
            }
            if access.trim().is_empty() {
                return Err(ProviderError::Config(format!(
                    "{provider_id} oauth access token cannot be empty"
                )));
            }
            if let Some(user) = user {
                if user.id.trim().is_empty() {
                    return Err(ProviderError::Config(format!(
                        "{provider_id} oauth user id cannot be empty"
                    )));
                }
                if user.username.trim().is_empty() {
                    return Err(ProviderError::Config(format!(
                        "{provider_id} oauth username cannot be empty"
                    )));
                }
            }
        }
        AuthData::WellKnown { key, token } => {
            let _ = token;
            if key.trim().is_empty() {
                return Err(ProviderError::Config(format!(
                    "{provider_id} well-known key cannot be empty"
                )));
            }
        }
    }
    Ok(())
}

fn missing_oauth_credential_error(provider_id: &str) -> ProviderError {
    ProviderError::Config(format!("{provider_id} oauth credential not found"))
}

fn normalize_domain(url_or_domain: &str) -> String {
    let trimmed = url_or_domain.trim();
    let without_scheme = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .unwrap_or(trimmed);
    without_scheme.trim_end_matches('/').to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[derive(Clone, Default)]
    struct MemoryStore {
        credentials: Arc<Mutex<Vec<(String, AuthData)>>>,
    }

    impl AuthStore for MemoryStore {
        fn get(&self, provider_id: &str) -> Result<Option<AuthData>, ProviderError> {
            Ok(self
                .credentials
                .lock()
                .unwrap()
                .iter()
                .find(|(id, _)| id == provider_id)
                .map(|(_, auth)| auth.clone()))
        }
        fn set(&self, provider_id: &str, auth: AuthData) -> Result<(), ProviderError> {
            self.credentials
                .lock()
                .unwrap()
                .push((provider_id.to_owned(), auth));
            Ok(())
        }
        fn remove(&self, provider_id: &str) -> Result<(), ProviderError> {
            self.credentials
                .lock()
                .unwrap()
                .retain(|(id, _)| id != provider_id);
            Ok(())
        }
    }

    #[tokio::test]
    async fn protocol_start_has_no_store_write_and_only_explicit_persistence_saves_credentials() {
        let store = MemoryStore::default();
        let manager = AuthManager::new(store.clone());
        let start = manager
            .start_openai_browser_login("http://localhost/callback")
            .unwrap();
        assert!(!start.state.is_empty());
        assert!(store.credentials.lock().unwrap().is_empty());

        let auth = oauth_auth_data(
            "provider",
            CredentialIssuer::OpenaiChatgpt,
            "refresh".into(),
            "access".into(),
            Some("id-token".into()),
            123456,
            Some("account".into()),
            true,
            None,
        )
        .unwrap();
        assert!(store.credentials.lock().unwrap().is_empty());
        manager.persist_auth("provider", auth).await.unwrap();
        let stored = store.credentials.lock().unwrap();
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].0, "provider");
        match &stored[0].1 {
            AuthData::OAuth {
                refresh,
                access,
                id_token,
                expires_at_ms,
                account_id,
                chatgpt_account_is_fedramp,
                ..
            } => {
                assert_eq!(refresh, "refresh");
                assert_eq!(access, "access");
                assert_eq!(id_token.as_deref(), Some("id-token"));
                assert_eq!(*expires_at_ms, 123456);
                assert_eq!(account_id.as_deref(), Some("account"));
                assert!(*chatgpt_account_is_fedramp);
            }
            _ => panic!("OAuth credentials changed kind while saving"),
        }
    }
}
