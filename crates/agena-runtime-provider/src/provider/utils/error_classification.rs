use super::{
    ProviderError, ProviderErrorKind as Kind, response_header_value, responses_event_type,
};
use reqwest::{StatusCode, header::HeaderMap};
use serde_json::Value;
use std::time::Duration;

/// Standard delay-seconds and HTTP dates are relative to the local clock.
pub fn retry_after_from_headers(headers: &HeaderMap) -> Option<Duration> {
    let value = response_header_value(headers, "retry-after")?;
    if let Ok(seconds) = value.parse::<u64>() {
        return Some(Duration::from_secs(seconds));
    }
    let date = chrono::DateTime::parse_from_rfc2822(&value)
        .map(|date| date.to_utc())
        .ok()
        .or_else(|| {
            ["%A, %d-%b-%y %T GMT", "%a %b %e %T %Y"]
                .into_iter()
                .find_map(|format| {
                    chrono::NaiveDateTime::parse_from_str(&value, format)
                        .ok()
                        .map(|date| date.and_utc())
                })
        })?;
    Some(
        date.signed_duration_since(chrono::Utc::now())
            .to_std()
            .unwrap_or_default(),
    )
}

fn parse_should_retry(value: &str) -> Option<bool> {
    match value.to_ascii_lowercase().as_str() {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

type Classification = (Kind, bool, &'static str);

fn structured_error(code: &str) -> Option<Classification> {
    // AWS sometimes namespaces the type, or appends a colon and service name.
    let code = code
        .rsplit('#')
        .next()?
        .split(':')
        .next()?
        .trim()
        .to_ascii_lowercase();
    Some(match code.as_str() {
        "context_length_exceeded" | "context_window_exceeded" | "max_tokens_exceeded" => (
            Kind::ContextOverflow,
            false,
            "Input exceeds the model context window.",
        ),
        "insufficient_quota"
        | "quota_exceeded"
        | "billing_hard_limit_reached"
        | "servicequotaexceededexception"
        | "usage_not_included"
        | "quota_limit_exceeded"
        | "daily_limit_exceeded"
        | "dailylimitexceeded" => (
            Kind::QuotaExceeded,
            false,
            "Provider quota exceeded. Check the plan and billing settings.",
        ),
        "rate_limit_exceeded"
        | "rate_limit_error"
        | "too_many_requests"
        | "slow_down"
        | "request_limit_exceeded"
        | "throttlingexception"
        | "toomanyrequestsexception"
        | "resource_exhausted"
        | "rate_limit"
        | "ratelimitexceeded"
        | "userratelimitexceeded" => (Kind::RateLimited, true, "Provider rate limit exceeded."),
        "invalid_api_key"
        | "authentication_error"
        | "unauthorized"
        | "unauthenticated"
        | "permission_denied"
        | "permission_error"
        | "api_key_invalid"
        | "invalid_grant"
        | "invalid_client"
        | "unauthorized_client"
        | "accessdeniedexception"
        | "unrecognizedclientexception"
        | "expiredtokenexception"
        | "refresh_token_expired"
        | "refresh_token_reused"
        | "refresh_token_invalidated"
        | "refresh_token_revoked" => (
            Kind::Authentication,
            false,
            "Provider rejected authentication.",
        ),
        "request_timeout"
        | "timeout"
        | "deadline_exceeded"
        | "modeltimeoutexception"
        | "requesttimeoutexception" => (Kind::Timeout, true, "Provider request timed out."),
        "connection_error" => (Kind::Connection, true, "Provider connection failed."),
        "server_error"
        | "internal_error"
        | "internal_server_error"
        | "api_error"
        | "upstream_error"
        | "overloaded"
        | "overloaded_error"
        | "server_is_overloaded"
        | "temporarily_unavailable"
        | "service_unavailable"
        | "unavailable"
        | "internal"
        | "modelnotreadyexception"
        | "modelerrorexception"
        | "internalserverexception"
        | "serviceunavailableexception"
        | "temporarily_unavailable_error" => {
            (Kind::Unavailable, true, "Provider service is unavailable.")
        }
        "array_above_max_length" => (Kind::InvalidRequest, false, "array_above_max_length"),
        "invalid_prompt"
        | "invalid_request_error"
        | "invalid_argument"
        | "failed_precondition"
        | "bad_request"
        | "validationexception"
        | "not_found_error"
        | "not_found"
        | "resourcenotfoundexception"
        | "request_too_large" => (
            Kind::InvalidRequest,
            false,
            "Provider rejected the request.",
        ),
        _ => return None,
    })
}

fn payload_details(payload: &Value, retry_after: Option<Duration>) -> Option<Classification> {
    let details = payload.get("details")?.as_array()?;
    // ErrorInfo can distinguish billing restrictions from temporary quotas.
    for detail in details {
        if detail_type(detail, "ErrorInfo")
            && let Some(classified) = detail
                .get("reason")
                .and_then(Value::as_str)
                .and_then(structured_error)
        {
            return Some(classified);
        }
    }
    if let Some(quota) = details
        .iter()
        .find(|detail| detail_type(detail, "QuotaFailure"))
    {
        let hard_limit = quota
            .get("violations")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .any(|violation| {
                let daily = violation
                    .get("quotaId")
                    .or_else(|| violation.get("quota_id"))
                    .and_then(Value::as_str)
                    .is_some_and(|id| {
                        let id = id.to_ascii_lowercase();
                        id.contains("perday") || id.contains("per_day")
                    });
                let zero = violation
                    .get("quotaValue")
                    .or_else(|| violation.get("quota_value"))
                    .is_some_and(|value| value.as_u64() == Some(0) || value.as_str() == Some("0"));
                daily || zero
            });
        return Some(if retry_after.is_some() && !hard_limit {
            (
                Kind::RateLimited,
                true,
                "Provider is temporarily enforcing a quota.",
            )
        } else {
            (
                Kind::QuotaExceeded,
                false,
                "Provider quota exceeded. Check the quota settings.",
            )
        });
    }
    None
}

fn detail_type(detail: &Value, name: &str) -> bool {
    detail
        .get("@type")
        .and_then(Value::as_str)
        .and_then(|value| value.rsplit('.').next())
        == Some(name)
}

fn retry_delay(payload: &Value) -> Option<Duration> {
    let value = payload
        .get("details")?
        .as_array()?
        .iter()
        .find_map(|detail| {
            detail_type(detail, "RetryInfo")
                .then(|| detail.get("retryDelay").and_then(Value::as_str))
                .flatten()
        })?;
    let seconds = value.strip_suffix('s')?;
    let (whole, nanos) = match seconds.split_once('.') {
        Some((whole, fraction)) if !fraction.is_empty() && fraction.len() <= 9 => (
            whole,
            fraction.parse::<u32>().ok()? * 10_u32.pow(9 - fraction.len() as u32),
        ),
        Some(_) => return None,
        None => (seconds, 0),
    };
    Some(Duration::new(whole.parse().ok()?, nanos))
}

fn context_overflow(message: &str) -> bool {
    let message = message.to_ascii_lowercase();
    [
        "exceeds the context window",
        "maximum context length",
        "context length",
        "too many tokens",
        "prompt is too long",
        "input is too long",
        "maximum number of tokens",
        "context window",
    ]
    .iter()
    .any(|pattern| message.contains(pattern))
}

fn http_fallback(status: StatusCode, message: &str) -> Classification {
    match status {
        StatusCode::BAD_REQUEST | StatusCode::UNPROCESSABLE_ENTITY if context_overflow(message) => {
            (
                Kind::ContextOverflow,
                false,
                "Input exceeds the model context window.",
            )
        }
        StatusCode::PAYLOAD_TOO_LARGE => (
            Kind::InvalidRequest,
            false,
            "HTTP request payload exceeds the provider's size limit.",
        ),
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => (
            Kind::Authentication,
            false,
            "Provider rejected authentication.",
        ),
        StatusCode::TOO_MANY_REQUESTS => (Kind::RateLimited, true, "Provider rate limit exceeded."),
        StatusCode::REQUEST_TIMEOUT | StatusCode::GATEWAY_TIMEOUT => {
            (Kind::Timeout, true, "Provider request timed out.")
        }
        _ if status.is_server_error() => {
            (Kind::Unavailable, true, "Provider service is unavailable.")
        }
        _ => (
            Kind::InvalidRequest,
            status == StatusCode::CONFLICT,
            "Provider rejected the request.",
        ),
    }
}

fn payload_classification(
    payload: &Value,
    retry_after: Option<Duration>,
) -> Option<Classification> {
    // Generic type/status entries come after specific codes and RPC details.
    payload
        .get("code")
        .and_then(Value::as_str)
        .and_then(structured_error)
        .or_else(|| payload.as_str().and_then(structured_error))
        .or_else(|| {
            payload
                .get("error_code")
                .and_then(Value::as_str)
                .and_then(structured_error)
        })
        .or_else(|| payload_details(payload, retry_after))
        .or_else(|| {
            ["__type", "type", "status"].into_iter().find_map(|field| {
                payload
                    .get(field)
                    .and_then(Value::as_str)
                    .and_then(structured_error)
            })
        })
}

fn classified_with_message(
    provider: &str,
    kind: Kind,
    retryable: bool,
    message: String,
    retry_after: Option<Duration>,
    should_retry: Option<bool>,
) -> ProviderError {
    ProviderError::ProviderClassified {
        provider: provider.to_owned(),
        kind,
        retryable,
        message,
        retry_after,
        should_retry,
    }
}

/// Classify the upstream payload before HTTP status. Diagnostics use local
/// descriptions and bounded request references, so an echoed secret, prompt,
/// signed URL, or HTML error page cannot become a public error message.
pub fn classify_http_response_error(
    provider: &str,
    status: StatusCode,
    headers: &HeaderMap,
    raw_body: &str,
) -> ProviderError {
    let parsed = serde_json::from_str::<Value>(raw_body).unwrap_or(Value::Null);
    let payload = parsed
        .get("error")
        .filter(|value| !value.is_null())
        .unwrap_or(&parsed);
    let retry_after = retry_after_from_headers(headers).or_else(|| retry_delay(payload));
    let should_retry = response_header_value(headers, "x-should-retry")
        .as_deref()
        .and_then(parse_should_retry);
    let message = payload
        .get("message")
        .or_else(|| parsed.get("message"))
        .and_then(Value::as_str)
        .unwrap_or(raw_body);
    let fallback = http_fallback(status, message);
    let classified = payload_classification(payload, retry_after)
        .or_else(|| payload_classification(&parsed, retry_after))
        .or_else(|| {
            response_header_value(headers, "x-amzn-errortype")
                .as_deref()
                .and_then(structured_error)
        });
    let (kind, retryable, summary) = match classified {
        // Vendors use invalid_request_error for token-window failures too.
        Some((Kind::InvalidRequest, _, "Provider rejected the request."))
            if fallback.0 == Kind::ContextOverflow =>
        {
            fallback
        }
        Some(classified) => classified,
        None => fallback,
    };
    let mut body = public_error_summary(summary, payload, message);
    for name in [
        "x-request-id",
        "request-id",
        "x-amzn-requestid",
        "x-amz-request-id",
        "cf-ray",
    ] {
        if let Some(value) = response_header_value(headers, name).filter(|value| {
            value.len() <= 128
                && value
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        }) {
            body.push_str(&format!(" [{name}={value}]"));
        }
    }
    ProviderError::HttpStatus {
        provider: provider.to_owned(),
        status,
        kind,
        body,
        retryable,
        retry_after,
        should_retry,
    }
}

fn public_error_summary(summary: &str, payload: &Value, message: &str) -> String {
    // The Responses compaction compatibility check needs this recognizable
    // path. Emit a fixed path marker after inspecting the original value.
    if summary == "array_above_max_length"
        && [
            payload.get("param").and_then(Value::as_str).unwrap_or(""),
            message,
        ]
        .iter()
        .any(|value| value.contains("input[") && value.contains(".content"))
    {
        return "array_above_max_length at input[...].content".to_owned();
    }
    summary.to_owned()
}

pub(super) fn stream_error_from_event(provider: &str, event: &Value) -> Option<ProviderError> {
    let hard_error = matches!(
        responses_event_type(event),
        Some("error" | "response.failed")
    );
    let nested = event
        .pointer("/response/error")
        .filter(|value| !value.is_null())
        .or_else(|| event.get("error").filter(|value| !value.is_null()));
    let payload = nested.unwrap_or(event);
    if !hard_error
        && !nested.is_some_and(|value| {
            value.as_object().is_some_and(|fields| !fields.is_empty())
                || value.as_str().is_some_and(|text| !text.trim().is_empty())
        })
    {
        return None;
    }
    let status = payload
        .get("status")
        .or_else(|| event.get("status"))
        .and_then(|value| value.as_u64().or_else(|| value.as_str()?.parse().ok()))
        .or_else(|| payload.get("code").and_then(Value::as_u64))
        .and_then(|status| u16::try_from(status).ok())
        .and_then(|status| StatusCode::from_u16(status).ok())
        .filter(|status| status.is_client_error() || status.is_server_error());
    let message = payload
        .get("message")
        .and_then(Value::as_str)
        .or_else(|| payload.as_str())
        .or_else(|| event.get("message").and_then(Value::as_str))
        .unwrap_or_default();
    let retry_after = retry_delay(payload);
    let should_retry = payload
        .get("should_retry")
        .or_else(|| event.get("should_retry"))
        .and_then(|value| {
            value
                .as_bool()
                .or_else(|| parse_should_retry(value.as_str()?))
        });
    let fallback = status.map(|status| http_fallback(status, message));
    let classified = payload_classification(payload, retry_after)
        .or_else(|| payload_classification(event, retry_after));
    let classified = match (classified, fallback) {
        (Some((Kind::InvalidRequest, _, "Provider rejected the request.")), Some(fallback))
            if fallback.0 == Kind::ContextOverflow =>
        {
            Some(fallback)
        }
        (classified, fallback) => classified.or(fallback),
    };
    let (kind, retryable, summary) = classified.unwrap_or_else(|| {
        let lowered = message.to_ascii_lowercase();
        let retryable = [
            "rate limit",
            "too many requests",
            "temporarily unavailable",
            "service unavailable",
            "server overloaded",
            "server is busy",
            "internal server error",
            "request timeout",
            "timed out",
            "connection reset",
        ]
        .iter()
        .any(|pattern| lowered.contains(pattern));
        (
            Kind::Unavailable,
            retryable,
            "Provider reported a stream error.",
        )
    });
    Some(classified_with_message(
        provider,
        kind,
        retryable,
        public_error_summary(summary, payload, message),
        retry_after,
        should_retry,
    ))
}

/// Normal logs and outward retry events can also receive free-form errors
/// constructed by individual adapters. Keep their diagnostics categorical.
pub(crate) fn provider_error_diagnostic(error: &ProviderError) -> String {
    match error {
        ProviderError::HttpStatus { status, kind, .. } => {
            format!("upstream HTTP {status} ({kind:?})")
        }
        ProviderError::Http(error) if error.is_timeout() => {
            "upstream HTTP request timed out".to_owned()
        }
        ProviderError::Http(error) if error.is_connect() => {
            "upstream HTTP connection failed".to_owned()
        }
        ProviderError::Http(_) => "upstream HTTP transport failed".to_owned(),
        ProviderError::Config(_) => "provider configuration error".to_owned(),
        error => error.provider_error_kind().map_or_else(
            || "provider operation failed".to_owned(),
            |kind| format!("provider operation failed ({kind:?})"),
        ),
    }
}
