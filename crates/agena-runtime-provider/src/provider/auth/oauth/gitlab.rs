use crate::ProviderError;
use agena_provider::OAuthAuthorizeStart;

use super::shared::{
    exchange_oauth_code, oauth_authorize_start, oauth_client, oauth_http_client,
    refresh_oauth_token,
};
use agena_provider::OAuthTokenResponse;

pub fn start_gitlab_oauth(
    instance_url: &str,
    redirect_uri: &str,
) -> Result<OAuthAuthorizeStart, ProviderError> {
    let client = gitlab_oauth_client(instance_url, redirect_uri, false)?;

    Ok(oauth_authorize_start(
        &client,
        &["read_user", "ai_features"],
        &[],
    ))
}

pub async fn exchange_gitlab_oauth_code(
    instance_url: &str,
    code: &str,
    pkce_verifier: &str,
    redirect_uri: &str,
) -> Result<OAuthTokenResponse, ProviderError> {
    let client = gitlab_oauth_client(instance_url, redirect_uri, true)?;

    exchange_oauth_code(
        client,
        code,
        pkce_verifier,
        oauth_http_client()?,
        "gitlab oauth token exchange failed",
        |_| None,
    )
    .await
}

pub async fn refresh_gitlab_token(
    instance_url: &str,
    refresh_token: &str,
) -> Result<OAuthTokenResponse, ProviderError> {
    let refresh_token = refresh_token.trim();
    if refresh_token.is_empty() {
        return Err(ProviderError::Config(
            "gitlab oauth refresh token is empty".to_owned(),
        ));
    }

    let client = gitlab_oauth_client(instance_url, "http://localhost", true)?;
    refresh_oauth_token(
        client,
        refresh_token,
        oauth_http_client()?,
        "gitlab oauth token refresh failed",
        |_| None,
    )
    .await
}

fn gitlab_oauth_client(
    instance_url: &str,
    redirect_uri: &str,
    include_secret: bool,
) -> Result<super::shared::OAuthClient, ProviderError> {
    let instance = url::Url::parse(instance_url.trim())
        .map_err(|_| ProviderError::Config("invalid GitLab OAuth instance URL".into()))?;
    if !matches!(instance.scheme(), "http" | "https")
        || instance.host().is_none()
        || !instance.username().is_empty()
        || instance.password().is_some()
    {
        return Err(ProviderError::Config(
            "invalid GitLab OAuth instance origin".into(),
        ));
    }
    let endpoint = |route: &str| {
        let mut endpoint = instance.clone();
        endpoint
            .path_segments_mut()
            .expect("HTTP URLs have path segments")
            .pop_if_empty()
            .extend(["oauth", route]);
        endpoint.set_fragment(None);
        endpoint.into()
    };
    let client_id = std::env::var("GITLAB_CLIENT_ID")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| ProviderError::Config("GITLAB_CLIENT_ID is not set".to_owned()))?;
    let client_secret = include_secret
        .then(|| std::env::var("GITLAB_CLIENT_SECRET").ok())
        .flatten()
        .filter(|value| !value.trim().is_empty());

    oauth_client(
        "gitlab",
        client_id,
        client_secret,
        endpoint("authorize"),
        endpoint("token"),
        Some(redirect_uri),
    )
}
