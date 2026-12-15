use std::{
    collections::BTreeMap,
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

use agena_provider::{ProviderErrorKind, classify_google_interactions_error};
use http::{
    HeaderMap, HeaderName, HeaderValue, Method, StatusCode,
    header::{ACCEPT, CONTENT_TYPE},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use url::Url;

use super::{GeminiAuthMode, ManagedCredential, ProviderError, utils};
use crate::provider::authenticated::{self, KeyPlacement};

impl GeminiAuthMode {
    pub(in crate::provider) fn header_name(&self) -> Result<Option<HeaderName>, ProviderError> {
        match self {
            Self::QueryParameter { .. } => Ok(None),
            Self::Header { name, .. } => {
                HeaderName::from_bytes(name.as_bytes())
                    .map(Some)
                    .map_err(|error| {
                        ProviderError::Config(format!(
                            "invalid Google credential header name: {error}"
                        ))
                    })
            }
        }
    }

    pub(in crate::provider) fn key_placement(&self) -> KeyPlacement<'_> {
        match self {
            Self::Header { name, scheme } => KeyPlacement::Header(name, scheme.as_deref()),
            Self::QueryParameter { name } => KeyPlacement::Query(name),
        }
    }
}

pub(super) fn set_query_parameter(url: &mut Url, name: &str, value: &str) {
    let pairs = url
        .query_pairs()
        .filter(|(key, _)| key != name)
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect::<Vec<_>>();
    url.set_query(None);
    url.query_pairs_mut()
        .extend_pairs(pairs)
        .append_pair(name, value);
}

pub(in crate::provider) fn normalize_google_base_url(url: String) -> String {
    let url = url.trim();
    let path_end = url.find(['?', '#']).unwrap_or(url.len());
    format!(
        "{}{}",
        url[..path_end].trim_end_matches('/'),
        &url[path_end..]
    )
}

pub(in crate::provider) fn is_first_party_google_endpoint(url: &str) -> bool {
    Url::parse(url)
        .ok()
        .and_then(|parsed| parsed.host_str().map(str::to_ascii_lowercase))
        .is_some_and(|host| host == "googleapis.com" || host.ends_with(".googleapis.com"))
}

pub(in crate::provider) fn parse_gemini_model_list_page(
    provider: &str,
    page: Value,
) -> Result<agena_provider::GeminiModelListResponse, ProviderError> {
    if page.get("models").is_none()
        && let Some(data) = page.get("data").and_then(Value::as_array)
    {
        #[derive(Deserialize)]
        struct CompatibleGeminiModel {
            #[serde(default, alias = "id")]
            name: String,
            #[serde(default, alias = "displayName")]
            display_name: Option<String>,
            #[serde(default, alias = "inputTokenLimit", alias = "context_length")]
            input_token_limit: Option<u64>,
            #[serde(default, alias = "outputTokenLimit", alias = "max_completion_tokens")]
            output_token_limit: Option<u64>,
            #[serde(default, alias = "supportedGenerationMethods")]
            supported_generation_methods: Option<Vec<String>>,
        }
        let mut models = Vec::with_capacity(data.len());
        for entry in data {
            let wire: CompatibleGeminiModel =
                utils::parse_json_value(provider, "model list response", entry.clone())?;
            if wire.name.trim().is_empty() {
                continue;
            }
            models.push(agena_provider::GeminiModel {
                name: wire.name,
                display_name: wire.display_name,
                input_token_limit: wire.input_token_limit,
                output_token_limit: wire.output_token_limit,
                supported_generation_methods: wire.supported_generation_methods,
            });
        }
        return Ok(agena_provider::GeminiModelListResponse { models });
    }
    utils::parse_json_value(provider, "model list response", page)
}

pub(super) fn google_header_map(
    configured: &BTreeMap<String, String>,
    credential_header: Option<&HeaderName>,
) -> Result<HeaderMap, ProviderError> {
    let mut headers = HeaderMap::with_capacity(configured.len());
    for (name, value) in configured {
        let name = HeaderName::from_bytes(name.as_bytes()).map_err(|error| {
            ProviderError::Config(format!("invalid Google request header name: {error}"))
        })?;
        if credential_header == Some(&name) {
            continue;
        }
        let value = HeaderValue::from_str(value).map_err(|error| {
            ProviderError::Config(format!("invalid Google request header `{name}`: {error}"))
        })?;
        headers.insert(name, value);
    }
    Ok(headers)
}

pub(in crate::provider) struct GoogleHttpRequest<'a> {
    pub provider: &'a str,
    pub adapter: &'a str,
    pub operation: &'a str,
    pub model: &'a str,
    pub headers: &'a BTreeMap<String, String>,
    pub body: Option<&'a utils::PreparedJsonBody>,
    pub sse: bool,
}

impl GoogleHttpRequest<'_> {
    pub(in crate::provider) async fn send(
        self,
        client: &reqwest::Client,
        credential: &ManagedCredential,
        auth: &GeminiAuthMode,
        mut endpoint: impl FnMut(Option<&str>) -> Result<String, ProviderError>,
    ) -> Result<reqwest::Response, ProviderError> {
        let credential_header = auth.header_name()?;
        let mut headers = google_header_map(self.headers, credential_header.as_ref())?;
        let method = if self.body.is_some() {
            headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
            Method::POST
        } else {
            Method::GET
        };
        if self.sse {
            headers.insert(ACCEPT, HeaderValue::from_static("text/event-stream"));
        }
        let protected = credential_header.as_ref().map(HeaderName::as_str);
        let default_goog_header = matches!(
            auth,
            GeminiAuthMode::Header { name, scheme: None }
                if name.eq_ignore_ascii_case("x-goog-api-key")
        );
        let allow_bearer_fallback = default_goog_header
            && !self
                .headers
                .keys()
                .any(|name| name.eq_ignore_ascii_case("authorization"))
            && !endpoint(None)
                .ok()
                .is_some_and(|target| is_first_party_google_endpoint(&target));
        let response = authenticated::send_with_bearer_fallback(
            self.provider,
            credential,
            auth.key_placement(),
            allow_bearer_fallback,
            protected.as_slice(),
            |endpoint_override| {
                let endpoint = endpoint(endpoint_override)?;
                utils::adapter_log_http_request_prepared(
                    self.provider,
                    self.adapter,
                    self.operation,
                    method.as_str(),
                    &endpoint,
                    headers
                        .iter()
                        .filter_map(|(name, value)| Some((name.as_str(), value.to_str().ok()?))),
                    self.body,
                );
                let request = client
                    .request(method.clone(), endpoint)
                    .headers(headers.clone());
                Ok(match self.body {
                    Some(body) => request.body(body.bytes()),
                    None => request,
                })
            },
        )
        .await?;
        if response.status().is_success() {
            return Ok(response);
        }

        let status = response.status();
        let headers = response.headers().clone();
        utils::adapter_log_http_response_open(
            self.provider,
            self.adapter,
            self.operation,
            status,
            &headers,
        );
        let body = utils::response_text_bounded(
            response,
            utils::MAX_PROVIDER_ERROR_RESPONSE_BYTES,
            "Google RPC error response",
        )
        .await
        .unwrap_or_default();
        Err(classify_google_rpc_error(
            self.provider,
            self.model,
            status,
            &headers,
            &body,
        ))
    }
}

pub(super) fn classify_google_rpc_error(
    provider: &str,
    model: &str,
    status: StatusCode,
    headers: &HeaderMap,
    body: &str,
) -> ProviderError {
    let generic = utils::classify_http_response_error(provider, status, headers, body);
    let (kind, retryable, message) = match status {
        StatusCode::UNAUTHORIZED => (
            ProviderErrorKind::Authentication,
            false,
            "Google rejected authentication.".to_owned(),
        ),
        StatusCode::TOO_MANY_REQUESTS | StatusCode::FORBIDDEN => {
            let google = classify_google_interactions_error(status.as_u16(), None, body, model);
            let (kind, retryable, message) = match google.kind {
                ProviderErrorKind::QuotaExceeded => (
                    ProviderErrorKind::QuotaExceeded,
                    false,
                    format!("Daily limit reached for {model}. Check your Gemini API quota."),
                ),
                ProviderErrorKind::RateLimited => (
                    ProviderErrorKind::RateLimited,
                    true,
                    "Google rate limit exceeded.".to_owned(),
                ),
                ProviderErrorKind::Unavailable => (
                    ProviderErrorKind::Misconfiguration,
                    false,
                    "The Google API is disabled for this project.".to_owned(),
                ),
                _ => return generic,
            };
            (kind, retryable, message)
        }
        _ => return generic,
    };
    let request_ids = match &generic {
        ProviderError::HttpStatus { body, .. } => body
            .find(" [")
            .map(|start| &body[start..])
            .unwrap_or_default(),
        _ => "",
    };
    ProviderError::HttpStatus {
        provider: provider.to_owned(),
        status,
        body: format!("{message}{request_ids}"),
        kind,
        retryable,
        retry_after: generic.retry_after(),
        should_retry: generic.should_retry(),
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(untagged)]
pub(in crate::provider) enum GoogleRpcCode {
    Number(u16),
    Name(String),
}

impl GoogleRpcCode {
    fn http_status(&self) -> Option<StatusCode> {
        let status = match self {
            Self::Number(code @ 400..=599) => *code,
            Self::Number(3 | 9 | 11) => 400,
            Self::Number(4) => 504,
            Self::Number(5) => 404,
            Self::Number(6 | 10) => 409,
            Self::Number(7) => 403,
            Self::Number(8) => 429,
            Self::Number(12) => 501,
            Self::Number(2 | 13 | 15) => 500,
            Self::Number(14) => 503,
            Self::Number(16) => 401,
            Self::Number(_) => return None,
            Self::Name(code) => match code
                .rsplit(['/', '#'])
                .next()
                .unwrap_or(code)
                .to_ascii_lowercase()
                .as_str()
            {
                "deadline_exceeded" | "gateway_timeout" | "request_timeout" | "timeout" => 504,
                "unavailable" | "service_unavailable" | "overloaded" => 503,
                "internal" | "internal_error" | "server_error" => 500,
                "bad_gateway" => 502,
                "unauthenticated" | "unauthorized" | "authentication_error" => 401,
                "permission_denied" | "forbidden" => 403,
                "resource_exhausted" | "rate_limit_exceeded" | "too_many_requests" => 429,
                "not_found" => 404,
                "unimplemented" => 501,
                "invalid_argument" | "failed_precondition" | "invalid_request" => 400,
                numeric => numeric
                    .parse::<u16>()
                    .ok()
                    .filter(|code| (400..=599).contains(code))?,
            },
        };
        StatusCode::from_u16(status).ok()
    }

    fn diagnostic(&self) -> Option<String> {
        match self {
            Self::Number(code) => Some(code.to_string()),
            Self::Name(code)
                if !code.is_empty()
                    && code.len() <= 128
                    && code
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"_-.:/#".contains(&b)) =>
            {
                Some(code.clone())
            }
            Self::Name(_) => None,
        }
    }
}

#[derive(Debug, Default, Deserialize, Serialize)]
pub(in crate::provider) struct GoogleRpcError {
    pub code: Option<GoogleRpcCode>,
    pub status: Option<GoogleRpcCode>,
    pub message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    details: Option<Value>,
}

impl GoogleRpcError {
    pub(in crate::provider) fn stream_error(&self, provider: &str, model: &str) -> ProviderError {
        let status = self
            .code
            .as_ref()
            .and_then(GoogleRpcCode::http_status)
            .or_else(|| self.status.as_ref().and_then(GoogleRpcCode::http_status));
        let payload = serde_json::json!({ "error": self });
        let error = if let Some(status) = status {
            classify_google_rpc_error(
                provider,
                model,
                status,
                &HeaderMap::new(),
                &payload.to_string(),
            )
        } else {
            utils::chat_stream_error(provider, &payload).unwrap_or_else(|| {
                ProviderError::classified(
                    provider,
                    ProviderErrorKind::Unavailable,
                    "Google reported a stream error.",
                    false,
                )
            })
        };
        let diagnostic = self.code.as_ref().and_then(GoogleRpcCode::diagnostic);
        let status = self.status.as_ref().and_then(GoogleRpcCode::diagnostic);
        let codes = diagnostic
            .into_iter()
            .chain(status)
            .collect::<Vec<_>>()
            .join(", ");
        let message = match &error {
            ProviderError::HttpStatus { body, .. } => body.as_str(),
            ProviderError::ProviderClassified { message, .. } => message.as_str(),
            _ => "Google reported a stream error.",
        };
        ProviderError::ProviderClassified {
            provider: provider.to_owned(),
            message: if codes.is_empty() {
                message.to_owned()
            } else {
                format!("{message} ({codes})")
            },
            kind: error
                .provider_error_kind()
                .unwrap_or(ProviderErrorKind::Unavailable),
            retryable: error.retryable(),
            retry_after: error.retry_after(),
            should_retry: error.should_retry(),
        }
    }
}

pub(in crate::provider) fn synthetic_call_id() -> String {
    // Include a process namespace so persisted replays also survive restarts.
    static PROCESS: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
        let time = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        format!("{:x}-{:x}", std::process::id(), time.as_nanos())
    });
    static NEXT_CALL: AtomicU64 = AtomicU64::new(0);
    let index = NEXT_CALL.fetch_add(1, Ordering::Relaxed);
    format!("call-{}-{index:x}", *PROCESS)
}

pub(in crate::provider) fn media_markdown_label(mime: &str) -> &'static str {
    match mime.split_once('/').map(|(kind, _)| kind) {
        Some("image") => "![Generated image]",
        Some("audio") => "[Generated audio]",
        Some("video") => "[Generated video]",
        _ => "[Generated file]",
    }
}

pub(in crate::provider) fn valid_media_mime(mime: &str) -> bool {
    mime.split_once('/').is_some_and(|(kind, subtype)| {
        !kind.is_empty()
            && kind
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"+.-".contains(&byte))
            && !subtype.is_empty()
            && subtype
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"+.-_;=".contains(&byte))
    })
}

pub(in crate::provider) fn valid_inline_media_data(data: &str) -> bool {
    !data.is_empty()
        && data
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"+/=_-".contains(&byte))
}

pub(in crate::provider) fn valid_file_uri(uri: &str) -> bool {
    if uri.bytes().any(|byte| {
        byte.is_ascii_whitespace() || byte.is_ascii_control() || b"\\<>".contains(&byte)
    }) {
        return false;
    }
    if let Some(id) = uri.strip_prefix("files/") {
        return !id.is_empty()
            && id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte));
    }
    if !uri.starts_with("https://") && !uri.starts_with("gs://") {
        return false;
    }
    Url::parse(uri).is_ok_and(|url| {
        url.host_str().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.fragment().is_none()
            && (url.scheme() == "https"
                || (url.scheme() == "gs" && !url.path().trim_matches('/').is_empty()))
    })
}

pub(in crate::provider) fn supports_model_method(
    model: &agena_provider::GeminiModel,
    methods: &[&str],
) -> bool {
    model
        .supported_generation_methods
        .as_ref()
        .is_none_or(|supported| {
            supported.iter().any(|method| {
                methods
                    .iter()
                    .any(|wanted| wanted.eq_ignore_ascii_case(method))
            })
        })
}

#[cfg(test)]
pub(in crate::provider) async fn spawn_mock_server(
    status_line: &'static str,
    headers: &'static str,
    body: &'static str,
) -> (String, tokio::task::JoinHandle<String>) {
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut buf = Vec::new();
        let mut tmp = [0u8; 4096];
        let header_end = loop {
            let n = socket.read(&mut tmp).await.unwrap();
            if n == 0 {
                break buf.len();
            }
            buf.extend_from_slice(&tmp[..n]);
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break pos;
            }
        };
        let head = String::from_utf8_lossy(&buf[..header_end]).into_owned();
        let content_length = head
            .lines()
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("content-length")
                    .then(|| value.trim().parse::<usize>().ok())
                    .flatten()
            })
            .unwrap_or(0);
        let body_start = (header_end + 4).min(buf.len());
        while buf.len() < body_start + content_length {
            let n = socket.read(&mut tmp).await.unwrap();
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&tmp[..n]);
        }
        let captured = String::from_utf8_lossy(&buf).into_owned();
        let response = format!(
            "{status_line}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        socket.write_all(response.as_bytes()).await.unwrap();
        captured
    });
    (format!("http://{addr}"), handle)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{is_first_party_google_endpoint, parse_gemini_model_list_page};

    #[test]
    fn detects_first_party_google_endpoints_only_on_googleapis_hosts() {
        assert!(is_first_party_google_endpoint(
            "https://generativelanguage.googleapis.com/v1beta/models"
        ));
        assert!(is_first_party_google_endpoint(
            "https://googleapis.com/v1beta"
        ));
        assert!(!is_first_party_google_endpoint(
            "https://api.cxits.cn/v1beta/models"
        ));
        assert!(!is_first_party_google_endpoint(
            "http://127.0.0.1:8080/v1beta/models"
        ));
        assert!(!is_first_party_google_endpoint(
            "https://evilgoogleapis.com/v1beta/models"
        ));
    }

    #[test]
    fn parses_openai_compatible_and_native_gemini_model_lists() {
        let compatible = parse_gemini_model_list_page(
            "shared-gateway",
            json!({
                "object": "list",
                "data": [
                    {"id": "gemini-2.5-pro", "display_name": "Gemini 2.5 Pro", "context_length": 1048576},
                    {"id": "   "}
                ]
            }),
        )
        .expect("compatible envelope should parse");
        assert_eq!(compatible.models.len(), 1);
        assert_eq!(compatible.models[0].name, "gemini-2.5-pro");
        assert_eq!(
            compatible.models[0].display_name.as_deref(),
            Some("Gemini 2.5 Pro")
        );
        assert_eq!(compatible.models[0].input_token_limit, Some(1_048_576));

        let native = parse_gemini_model_list_page(
            "gemini",
            json!({
                "models": [
                    {"name": "models/gemini-2.5-flash", "displayName": "Gemini 2.5 Flash"}
                ]
            }),
        )
        .expect("native envelope should parse");
        assert_eq!(native.models.len(), 1);
        assert_eq!(native.models[0].name, "models/gemini-2.5-flash");
    }
}
