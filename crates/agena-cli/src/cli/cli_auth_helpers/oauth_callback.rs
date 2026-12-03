use std::{
    io,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    time::Duration,
};

use agena_api::resource::{OAuthCallbackMode, ProviderAuthFlowContinueRequest};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    time::timeout,
};
use url::{Host, Url};

use super::{AppError, EMPTY_CONTINUATION, form::prompt_input};

pub(super) struct BrowserStep<'a> {
    pub(super) authorize_url: &'a str,
    pub(super) state: &'a str,
    pub(super) callback_mode: OAuthCallbackMode,
    pub(super) callback_port_hint: Option<u16>,
    pub(super) instructions: Option<&'a str>,
}

impl BrowserStep<'_> {
    pub(super) async fn continuation(
        self,
        requested_port: u16,
    ) -> Result<ProviderAuthFlowContinueRequest, AppError> {
        match self.callback_mode {
            OAuthCallbackMode::Loopback => {
                let redirect_uri = self.redirect_uri(requested_port)?;
                let address = loopback_address(&redirect_uri).ok_or_else(|| {
                    AppError::Provider("invalid loopback redirect URI".to_owned())
                })?;
                let listener = TcpListener::bind(address).await.map_err(|error| {
                    AppError::Provider(format!("could not listen for OAuth on {address}: {error}"))
                })?;
                self.show_instructions();
                wait_for_callback(listener, redirect_uri, self.state).await
            }
            OAuthCallbackMode::ManualPaste => {
                self.show_instructions();
                let url = prompt_input("Paste the callback URL", true)
                    .await?
                    .ok_or_else(|| {
                        AppError::Provider("no OAuth callback URL received".to_owned())
                    })?;
                manual_callback_request(url.trim(), self.state)
            }
        }
    }

    fn show_instructions(&self) {
        eprintln!("Open {} to continue.", self.authorize_url);
        if let Some(instructions) = self.instructions {
            eprintln!("{instructions}");
        }
    }

    fn redirect_uri(&self, requested_port: u16) -> Result<Url, AppError> {
        if let Ok(authorize_url) = Url::parse(self.authorize_url)
            && let Some((_, uri)) = authorize_url
                .query_pairs()
                .find(|(name, _)| name == "redirect_uri")
        {
            return Url::parse(&uri)
                .map_err(|_| AppError::Provider("invalid OAuth redirect URI".to_owned()));
        }
        let uri = browser_redirect_uri(self.callback_port_hint.unwrap_or(requested_port));
        Ok(Url::parse(&uri).expect("localhost redirect URI is valid"))
    }
}

pub(super) fn browser_redirect_uri(port: u16) -> String {
    format!("http://localhost:{port}/auth/callback")
}

fn loopback_address(uri: &Url) -> Option<SocketAddr> {
    if uri.scheme() != "http"
        || !uri.username().is_empty()
        || uri.password().is_some()
        || uri.fragment().is_some()
    {
        return None;
    }
    let ip = match uri.host()? {
        Host::Domain("localhost") => IpAddr::V4(Ipv4Addr::LOCALHOST),
        Host::Ipv4(ip) if ip.is_loopback() => IpAddr::V4(ip),
        Host::Ipv6(ip) if ip.is_loopback() => IpAddr::V6(ip),
        _ => return None,
    };
    let port = uri.port_or_known_default().filter(|port| *port != 0)?;
    Some(SocketAddr::new(ip, port))
}

async fn wait_for_callback(
    listener: TcpListener,
    mut redirect_uri: Url,
    expected_state: &str,
) -> Result<ProviderAuthFlowContinueRequest, AppError> {
    loop {
        let (mut stream, _) = listener.accept().await?;
        let Ok(Ok(Some(target))) =
            timeout(Duration::from_secs(2), read_request_target(&mut stream)).await
        else {
            continue;
        };
        let callback = target
            .split_once('?')
            .filter(|(path, _)| *path == redirect_uri.path());
        let response = if let Some((_, query)) = callback {
            redirect_uri.set_query(Some(query));
            let state_matches = redirect_uri
                .query_pairs()
                .find(|(name, _)| name == "state")
                .is_some_and(|(_, state)| state == expected_state);
            if state_matches {
                let result = callback_request(redirect_uri.as_str(), expected_state);
                let status = if result.is_ok() {
                    "200 OK\r\nConnection: close\r\nCache-Control: no-store\r\n\r\nCallback received. Return to Agena.\n"
                } else {
                    "400 Bad Request\r\nConnection: close\r\nCache-Control: no-store\r\n\r\nAuthorization failed. Return to Agena.\n"
                };
                let _ = write_response(&mut stream, status).await;
                return result;
            }
            "400 Bad Request\r\nConnection: close\r\n\r\nInvalid callback state.\n"
        } else {
            "404 Not Found\r\nConnection: close\r\n\r\n"
        };
        let _ = write_response(&mut stream, response).await;
    }
}

// Only a bounded GET request on the expected callback path is needed. Keep
// the full query for the plugin, including fields beyond standard OAuth.
async fn read_request_target(stream: &mut TcpStream) -> io::Result<Option<String>> {
    let mut reader = BufReader::new(stream).take(16 * 1024);
    let mut request_line = String::new();
    reader.read_line(&mut request_line).await?;
    let mut header = Vec::new();
    loop {
        header.clear();
        if reader.read_until(b'\n', &mut header).await? == 0 {
            return Ok(None);
        }
        if header == b"\r\n" {
            break;
        }
    }
    let mut parts = request_line.split_ascii_whitespace();
    match (parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some("GET"), Some(target), Some("HTTP/1.0" | "HTTP/1.1"), None) => {
            Ok(Some(target.to_owned()))
        }
        _ => Ok(None),
    }
}

async fn write_response(stream: &mut TcpStream, response: &str) -> io::Result<()> {
    stream.write_all(b"HTTP/1.1 ").await?;
    stream.write_all(response.as_bytes()).await
}

fn callback_request(
    url: &str,
    expected_state: &str,
) -> Result<ProviderAuthFlowContinueRequest, AppError> {
    let callback = agena_runtime::parse_oauth_callback_url(url, Some(expected_state))
        .map_err(|error| AppError::Provider(error.to_string()))?;
    Ok(ProviderAuthFlowContinueRequest {
        callback_url: Some(url.to_owned()),
        code: Some(callback.code),
        state: Some(callback.state),
        ..EMPTY_CONTINUATION
    })
}

fn manual_callback_request(
    url: &str,
    expected_state: &str,
) -> Result<ProviderAuthFlowContinueRequest, AppError> {
    let parsed =
        Url::parse(url).map_err(|_| AppError::Provider("invalid OAuth callback URL".to_owned()))?;
    if parsed.query_pairs().any(|(name, _)| name == "error")
        || (parsed.query_pairs().any(|(name, _)| name == "code")
            && parsed.query_pairs().any(|(name, _)| name == "state"))
    {
        return callback_request(url, expected_state);
    }
    Ok(ProviderAuthFlowContinueRequest {
        callback_url: Some(url.to_owned()),
        ..EMPTY_CONTINUATION
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncReadExt;

    #[tokio::test]
    async fn loopback_checks_state_and_preserves_the_callback_query() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let address = listener.local_addr().unwrap();
        let redirect = Url::parse(&format!("http://{address}/plugin/callback")).unwrap();
        let callback = format!("{redirect}?state=session&code=A%2BB&extra=required");

        let (request, ()) = timeout(Duration::from_secs(5), async {
            tokio::join!(wait_for_callback(listener, redirect, "session"), async {
                for (query, expected_status) in [
                    ("?state=wrong&code=wrong", "HTTP/1.1 400"),
                    ("?state=session&code=A%2BB&extra=required", "HTTP/1.1 200"),
                ] {
                    let mut stream = TcpStream::connect(address).await.unwrap();
                    stream
                        .write_all(
                            format!(
                                "GET /plugin/callback{query} HTTP/1.1\r\nHost: {address}\r\n\r\n"
                            )
                            .as_bytes(),
                        )
                        .await
                        .unwrap();
                    let mut response = String::new();
                    stream.read_to_string(&mut response).await.unwrap();
                    assert!(response.starts_with(expected_status));
                }
            })
        })
        .await
        .unwrap();
        assert_eq!(
            request.unwrap(),
            ProviderAuthFlowContinueRequest {
                callback_url: Some(callback),
                code: Some("A+B".to_owned()),
                state: Some("session".to_owned()),
                ..EMPTY_CONTINUATION
            }
        );
    }

    #[test]
    fn manual_paste_preserves_plugin_specific_callbacks() {
        let url = "example-app://authorization#ticket=xyz";
        let request = manual_callback_request(url, "session").unwrap();
        assert_eq!(request.callback_url.as_deref(), Some(url));
        assert!(
            manual_callback_request("https://example.test/?code=x&state=wrong", "session").is_err()
        );
    }
}
