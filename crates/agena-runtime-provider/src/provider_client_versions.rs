//! Explicit Runtime-owned provider-client version refresh.

use std::time::Duration;

use agena_provider::{ProviderClientIdentityProfile, ProviderClientVersions};
use serde::Deserialize;

const CLIENT_VERSION_FETCH_TIMEOUT_SECS: u64 = 5;
const CODEX_VERSION_URL: &str = "https://registry.npmjs.org/@openai%2Fcodex/latest";
const CLAUDE_VERSION_URL: &str = "https://registry.npmjs.org/@anthropic-ai%2Fclaude-code/latest";
const GEMINI_VERSION_URL: &str = "https://registry.npmjs.org/@google%2Fgemini-cli/latest";

/// Immutable client identity owned by a runtime generation or standalone
/// provider. Candidate construction never changes another owner's requests.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProviderClientIdentity {
    versions: ProviderClientVersions,
}

impl ProviderClientIdentity {
    pub fn new(versions: ProviderClientVersions) -> Self {
        Self { versions }
    }

    pub fn versions(&self) -> ProviderClientVersions {
        self.versions.clone()
    }

    pub fn codex_package_version(&self) -> String {
        self.versions.codex.clone()
    }

    pub fn codex_user_agent(&self) -> String {
        crate::runtime_codex_user_agent(&self.versions.codex)
    }

    pub fn claude_code_api_user_agent(&self) -> String {
        format!("claude-cli/{} (external, cli)", self.versions.claude)
    }

    pub fn gemini_cli_user_agent(&self, model: &str) -> String {
        format!(
            "GeminiCLI/{}/{model} ({}; {}; terminal)",
            self.versions.gemini,
            gemini_node_platform(),
            gemini_node_architecture()
        )
    }

    /// Agena's own `<app>/<version>` identity used for first-party HTTP requests.
    pub fn agena_user_agent(&self) -> String {
        agena_domain::AGENA_USER_AGENT.to_owned()
    }

    pub fn user_agent_for(&self, profile: ProviderClientIdentityProfile, model: &str) -> String {
        match profile {
            ProviderClientIdentityProfile::Agena => self.agena_user_agent(),
            ProviderClientIdentityProfile::Codex => self.codex_user_agent(),
            ProviderClientIdentityProfile::ClaudeCode => self.claude_code_api_user_agent(),
            ProviderClientIdentityProfile::GeminiCli => self.gemini_cli_user_agent(model),
        }
    }
}

fn gemini_node_platform() -> &'static str {
    match std::env::consts::OS {
        "macos" => "darwin",
        "windows" => "win32",
        platform => platform,
    }
}

fn gemini_node_architecture() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        "x86" => "ia32",
        "powerpc64" => "ppc64",
        architecture => architecture,
    }
}

#[derive(Debug, thiserror::Error)]
/// Error fetching provider client versions.
pub enum ProviderClientVersionFetchError {
    #[error("failed to fetch latest {package} client version: {message}")]
    Fetch {
        package: &'static str,
        message: String,
    },
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ProviderClientVersionFamilies {
    pub codex: bool,
    pub claude: bool,
    pub gemini: bool,
}

impl ProviderClientVersionFamilies {
    const ALL: Self = Self {
        codex: true,
        claude: true,
        gemini: true,
    };

    pub fn is_empty(self) -> bool {
        !self.codex && !self.claude && !self.gemini
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct ProviderClientVersionUpdates {
    pub codex: Option<String>,
    pub claude: Option<String>,
    pub gemini: Option<String>,
}

/// Fetch the current compatible provider CLI versions from npm.
pub async fn fetch_latest_provider_client_versions()
-> Result<ProviderClientVersions, ProviderClientVersionFetchError> {
    let versions =
        fetch_latest_provider_client_versions_for(ProviderClientVersionFamilies::ALL).await?;
    Ok(ProviderClientVersions {
        codex: versions.codex.expect("Codex was selected for refresh"),
        claude: versions.claude.expect("Claude was selected for refresh"),
        gemini: versions.gemini.expect("Gemini was selected for refresh"),
    })
}

/// Fetch only the selected compatibility families from npm.
pub async fn fetch_latest_provider_client_versions_for(
    families: ProviderClientVersionFamilies,
) -> Result<ProviderClientVersionUpdates, ProviderClientVersionFetchError> {
    if families.is_empty() {
        return Ok(ProviderClientVersionUpdates::default());
    }
    let client =
        npm_client_builder()
            .build()
            .map_err(|error| ProviderClientVersionFetchError::Fetch {
                package: "npm registry",
                message: agena_failure::diagnostic::format_error_chain_with_context(
                    "failed to build the provider client-version HTTP client",
                    &error,
                ),
            })?;
    fetch_provider_client_versions(
        &client,
        families,
        [CODEX_VERSION_URL, CLAUDE_VERSION_URL, GEMINI_VERSION_URL],
    )
    .await
}

fn npm_client_builder() -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .user_agent(agena_domain::AGENA_USER_AGENT)
        .connect_timeout(Duration::from_secs(CLIENT_VERSION_FETCH_TIMEOUT_SECS))
        .timeout(Duration::from_secs(CLIENT_VERSION_FETCH_TIMEOUT_SECS))
}

async fn fetch_provider_client_versions(
    client: &reqwest::Client,
    families: ProviderClientVersionFamilies,
    [codex_url, claude_url, gemini_url]: [&str; 3],
) -> Result<ProviderClientVersionUpdates, ProviderClientVersionFetchError> {
    let (codex, claude, gemini) = tokio::join!(
        fetch_selected_package_version(client, families.codex, "@openai/codex", codex_url),
        fetch_selected_package_version(
            client,
            families.claude,
            "@anthropic-ai/claude-code",
            claude_url
        ),
        fetch_selected_package_version(client, families.gemini, "@google/gemini-cli", gemini_url),
    );
    Ok(ProviderClientVersionUpdates {
        codex: codex?,
        claude: claude?,
        gemini: gemini?,
    })
}

async fn fetch_selected_package_version(
    client: &reqwest::Client,
    selected: bool,
    package: &'static str,
    url: &str,
) -> Result<Option<String>, ProviderClientVersionFetchError> {
    if !selected {
        return Ok(None);
    }
    fetch_npm_package_version(client, url)
        .await
        .map(Some)
        .map_err(|message| ProviderClientVersionFetchError::Fetch { package, message })
}

#[derive(Debug, Deserialize)]
struct NpmPackageVersion {
    version: String,
}

async fn fetch_npm_package_version(client: &reqwest::Client, url: &str) -> Result<String, String> {
    let response = client
        .get(url)
        .send()
        .await
        .map_err(|error| {
            agena_failure::diagnostic::format_error_chain_with_context(
                "failed to request the provider client version from the npm registry",
                &error,
            )
        })?
        .error_for_status()
        .map_err(|error| {
            agena_failure::diagnostic::format_error_chain_with_context(
                "the npm registry rejected the provider client-version request",
                &error,
            )
        })?;
    let payload = response
        .json::<NpmPackageVersion>()
        .await
        .map_err(|error| {
            agena_failure::diagnostic::format_error_chain_with_context(
                "failed to decode the provider client-version response from the npm registry",
                &error,
            )
        })?;
    let version = payload.version.trim();
    if !valid_client_version(version) {
        return Err("registry returned an invalid version".to_owned());
    }
    Ok(version.to_owned())
}

fn valid_client_version(version: &str) -> bool {
    !version.is_empty()
        && version.len() <= 128
        && version
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || ".-+_".contains(character))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    #[tokio::test]
    async fn npm_fetch_contacts_only_selected_families_and_uses_agena_identity() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let registry = [
            format!("{base}/codex"),
            format!("{base}/claude"),
            format!("{base}/gemini"),
        ];
        let endpoints = registry.each_ref().map(String::as_str);
        let (tx, mut received) = tokio::sync::mpsc::unbounded_channel();
        let server = tokio::spawn(async move {
            loop {
                let (socket, _) = listener.accept().await.unwrap();
                let mut socket = BufReader::new(socket);
                let mut request = String::new();
                while !request.ends_with("\r\n\r\n") {
                    assert_ne!(socket.read_line(&mut request).await.unwrap(), 0);
                }
                let path = request.split_whitespace().nth(1).unwrap().to_owned();
                let user_agent = request.lines().find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("user-agent")
                        .then(|| value.trim().to_owned())
                });
                tx.send((path, user_agent)).unwrap();
                let body = r#"{"version":"1.2.3"}"#;
                socket.get_mut().write_all(format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()
                ).as_bytes()).await.unwrap();
            }
        });
        let client = npm_client_builder().no_proxy().build().unwrap();
        let families = ProviderClientVersionFamilies {
            gemini: true,
            ..Default::default()
        };
        assert_eq!(
            fetch_provider_client_versions(&client, families, endpoints)
                .await
                .unwrap(),
            ProviderClientVersionUpdates {
                gemini: Some("1.2.3".into()),
                ..Default::default()
            },
        );
        let user_agent = Some(agena_domain::AGENA_USER_AGENT.to_owned());
        assert_eq!(
            received.try_recv().unwrap(),
            ("/gemini".into(), user_agent.clone())
        );
        assert_eq!(
            received.try_recv(),
            Err(tokio::sync::mpsc::error::TryRecvError::Empty)
        );

        assert_eq!(
            fetch_provider_client_versions(&client, ProviderClientVersionFamilies::ALL, endpoints)
                .await
                .unwrap(),
            ProviderClientVersionUpdates {
                codex: Some("1.2.3".into()),
                claude: Some("1.2.3".into()),
                gemini: Some("1.2.3".into()),
            },
        );
        let mut paths = Vec::new();
        while let Ok((path, actual)) = received.try_recv() {
            assert_eq!(actual, user_agent);
            paths.push(path);
        }
        paths.sort_unstable();
        assert_eq!(paths, ["/claude", "/codex", "/gemini"]);
        server.abort();
    }
}
