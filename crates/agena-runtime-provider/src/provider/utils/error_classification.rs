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

/// Safe user-facing summary emitted when a provider reports an unknown or unavailable model.
pub const MODEL_NOT_AVAILABLE_SUMMARY: &str =
    "The selected model is not available on this provider. Refresh models or choose another model.";
/// Safe user-facing summary emitted when a provider rejects an unsupported/invalid media attachment.
pub const MEDIA_REJECTED_SUMMARY: &str =
    "The provider rejected an unsupported or invalid media attachment.";
/// Safe user-facing summary emitted when a provider blocks a request under a content/safety policy.
pub const CONTENT_FILTERED_SUMMARY: &str =
    "The provider blocked this request under its content or safety policy.";
/// Safe user-facing summary emitted when the selected model or provider does not support tools.
pub const TOOLS_UNSUPPORTED_SUMMARY: &str =
    "The selected model or provider does not support tool calling.";
/// Safe user-facing summary emitted when an upstream endpoint does not implement the operation.
pub const UNSUPPORTED_OPERATION_SUMMARY: &str =
    "This provider endpoint does not support the requested operation.";
/// Safe user-facing summary emitted when an upstream provider rejects a request for billing/balance.
pub const BILLING_REQUIRED_SUMMARY: &str = "Provider account balance or billing is insufficient. Check your billing settings or choose another provider.";
/// Safe user-facing summary emitted when an HTTP request exceeds the provider's payload size limit.
pub const PAYLOAD_TOO_LARGE_SUMMARY: &str = "The request exceeds the provider's payload size limit. Remove or reduce large attachments, or shorten the request.";
/// Safe user-facing summary emitted when OpenAI Responses rejects a reasoning `input[...].content` field.
pub const REASONING_CONTENT_TOO_LONG_SUMMARY: &str = "The provider rejected the request because a reasoning content field exceeded its maximum length.";
/// Safe user-facing summary emitted when a provider rejects an oversized array/field.
pub const FIELD_TOO_LONG_SUMMARY: &str =
    "The provider rejected the request because a request field exceeded its maximum length.";

const CONTEXT_OVERFLOW_SUMMARY: &str = "Input exceeds the model context window.";
const QUOTA_EXCEEDED_SUMMARY: &str =
    "Provider quota exceeded. Check the plan and billing settings.";
const QUOTA_SETTINGS_SUMMARY: &str = "Provider quota exceeded. Check the quota settings.";
const RATE_LIMITED_SUMMARY: &str = "Provider rate limit exceeded.";
const TEMPORARY_QUOTA_SUMMARY: &str = "Provider is temporarily enforcing a quota.";
const AUTH_REJECTED_SUMMARY: &str = "Provider rejected authentication.";
const TIMEOUT_SUMMARY: &str = "Provider request timed out.";
const CONNECTION_FAILED_SUMMARY: &str = "Provider connection failed.";
const UNAVAILABLE_SUMMARY: &str = "Provider service is unavailable.";
const STREAM_ERROR_SUMMARY: &str = "Provider reported a stream error.";
const GENERIC_REJECTED_SUMMARY: &str = "Provider rejected the request.";

/// Normalized classification of a transport-level [`reqwest::Error`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReqwestErrorClassification {
    pub kind: Kind,
    pub retryable: bool,
    pub key: &'static str,
    pub summary: &'static str,
}

/// Classifies a transport-level [`reqwest::Error`] into a normalized
/// [`ProviderErrorKind`], retryability flag, localization key, and safe summary
/// without leaking raw internal URLs or client internals.
pub fn classify_reqwest_error(error: &reqwest::Error) -> ReqwestErrorClassification {
    let mut source_is_timeout = false;
    let mut source_is_tls_cert = false;
    let mut current: Option<&(dyn std::error::Error + 'static)> = Some(error);
    while let Some(err) = current {
        if let Some(io_err) = err.downcast_ref::<std::io::Error>()
            && io_err.kind() == std::io::ErrorKind::TimedOut
        {
            source_is_timeout = true;
        }
        let lowered = err.to_string().to_ascii_lowercase();
        if lowered.contains("timed out") || lowered.contains("operation timed out") {
            source_is_timeout = true;
        }
        if [
            "invalid peer certificate",
            "unknown issuer",
            "certificate verify failed",
            "self signed certificate",
            "certificate has expired",
            "certificate is not valid",
            "bad certificate",
            "unknown ca",
            "invalid certificate",
        ]
        .iter()
        .any(|needle| lowered.contains(needle))
        {
            source_is_tls_cert = true;
        }
        current = err.source();
    }

    if error.is_timeout() || source_is_timeout {
        ReqwestErrorClassification {
            kind: Kind::Timeout,
            retryable: true,
            key: "provider.timeout",
            summary: "The provider timed out before completing the response. Check the connection and try again.",
        }
    } else if source_is_tls_cert {
        ReqwestErrorClassification {
            kind: Kind::Connection,
            retryable: false,
            key: "provider.tls_error",
            summary: "Could not verify the provider's TLS certificate. Check the endpoint URL and certificate settings.",
        }
    } else if error.is_builder() {
        ReqwestErrorClassification {
            kind: Kind::Misconfiguration,
            retryable: false,
            key: "provider.misconfigured",
            summary: "The provider request could not be constructed. Review the provider endpoint settings.",
        }
    } else if error.is_redirect() {
        ReqwestErrorClassification {
            kind: Kind::Connection,
            retryable: false,
            key: "provider.connection_failed",
            summary: "The provider endpoint returned too many redirects. Review the endpoint URL.",
        }
    } else if error.is_connect() {
        ReqwestErrorClassification {
            kind: Kind::Connection,
            retryable: true,
            key: "provider.connection_failed",
            summary: "Could not connect to the provider. Check the endpoint URL and network connection.",
        }
    } else if error.is_body() {
        ReqwestErrorClassification {
            kind: Kind::Connection,
            retryable: true,
            key: "provider.stream_interrupted",
            summary: "The connection to the provider was interrupted before the response completed. Try again.",
        }
    } else if error.is_decode() {
        ReqwestErrorClassification {
            kind: Kind::MalformedResponse,
            retryable: true,
            key: "provider.invalid_response",
            summary: "The provider returned an incomplete or unreadable response. Try again.",
        }
    } else if error.is_request() {
        ReqwestErrorClassification {
            kind: Kind::Connection,
            retryable: true,
            key: "provider.connection_failed",
            summary: "The request to the provider failed due to a network error. Try again.",
        }
    } else {
        ReqwestErrorClassification {
            kind: Kind::Unavailable,
            retryable: true,
            key: "provider.request_failed",
            summary: "The provider request failed due to a network error. Try again.",
        }
    }
}

/// Removes trailing bounded request-reference tags (` [x-request-id=...]`) from
/// a provider summary so user-facing copy stays clean while logs retain IDs.
pub fn strip_request_id_tags(summary: &str) -> &str {
    let mut text = summary.trim();
    while let Some(without_bracket) = text.strip_suffix(']') {
        let Some(open) = without_bracket.rfind(" [") else {
            break;
        };
        let tag = &without_bracket[open + 2..];
        let Some((name, _value)) = tag.split_once('=') else {
            break;
        };
        if matches!(
            name,
            "x-request-id"
                | "request-id"
                | "openai-request-id"
                | "x-goog-request-id"
                | "x-amzn-requestid"
                | "x-amz-request-id"
                | "cf-ray"
        ) {
            text = without_bracket[..open].trim_end();
        } else {
            break;
        }
    }
    text
}

/// Maps a known safe provider summary back to a stable self-contained
/// localization key so Web and TUI clients can localize common provider errors
/// without losing custom per-instance messages.
pub fn user_presentation_key_for_provider_summary(summary: &str) -> Option<&'static str> {
    match strip_request_id_tags(summary) {
        MODEL_NOT_AVAILABLE_SUMMARY => Some("provider.model_not_available"),
        MEDIA_REJECTED_SUMMARY => Some("provider.media_rejected"),
        CONTENT_FILTERED_SUMMARY => Some("provider.content_filtered"),
        TOOLS_UNSUPPORTED_SUMMARY => Some("provider.tools_unsupported"),
        UNSUPPORTED_OPERATION_SUMMARY => Some("provider.unsupported_operation"),
        BILLING_REQUIRED_SUMMARY => Some("provider.billing_required"),
        PAYLOAD_TOO_LARGE_SUMMARY => Some("provider.request_too_large"),
        REASONING_CONTENT_TOO_LONG_SUMMARY | FIELD_TOO_LONG_SUMMARY => {
            Some("provider.invalid_request")
        }
        CONTEXT_OVERFLOW_SUMMARY => Some("provider.context_overflow"),
        QUOTA_EXCEEDED_SUMMARY | QUOTA_SETTINGS_SUMMARY => Some("provider.quota_exceeded"),
        RATE_LIMITED_SUMMARY | TEMPORARY_QUOTA_SUMMARY => Some("provider.rate_limited"),
        AUTH_REJECTED_SUMMARY => Some("provider.authentication_required"),
        TIMEOUT_SUMMARY => Some("provider.timeout"),
        CONNECTION_FAILED_SUMMARY => Some("provider.connection_failed"),
        UNAVAILABLE_SUMMARY => Some("provider.service_unavailable"),
        STREAM_ERROR_SUMMARY => Some("provider.stream_interrupted"),
        GENERIC_REJECTED_SUMMARY => Some("provider.invalid_request"),
        _ => None,
    }
}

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
        "context_length_exceeded" | "context_window_exceeded" | "max_tokens_exceeded" => {
            (Kind::ContextOverflow, false, CONTEXT_OVERFLOW_SUMMARY)
        }
        "billing_not_active"
        | "insufficient_balance"
        | "insufficient_credits"
        | "insufficient_funds"
        | "payment_required"
        | "billing_disabled"
        | "credit_balance_too_low"
        | "consumer_suspended"
        | "account_deactivated" => (Kind::QuotaExceeded, false, BILLING_REQUIRED_SUMMARY),
        "insufficient_quota"
        | "quota_exceeded"
        | "billing_hard_limit_reached"
        | "servicequotaexceededexception"
        | "usage_not_included"
        | "quota_limit_exceeded"
        | "daily_limit_exceeded"
        | "dailylimitexceeded" => (Kind::QuotaExceeded, false, QUOTA_EXCEEDED_SUMMARY),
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
        | "userratelimitexceeded" => (Kind::RateLimited, true, RATE_LIMITED_SUMMARY),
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
        | "refresh_token_revoked" => (Kind::Authentication, false, AUTH_REJECTED_SUMMARY),
        "request_timeout"
        | "timeout"
        | "deadline_exceeded"
        | "modeltimeoutexception"
        | "requesttimeoutexception" => (Kind::Timeout, true, TIMEOUT_SUMMARY),
        "connection_error" => (Kind::Connection, true, CONNECTION_FAILED_SUMMARY),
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
        | "temporarily_unavailable_error" => (Kind::Unavailable, true, UNAVAILABLE_SUMMARY),
        "array_above_max_length" => (Kind::InvalidRequest, false, FIELD_TOO_LONG_SUMMARY),
        "request_too_large" | "payload_too_large" => {
            (Kind::InvalidRequest, false, PAYLOAD_TOO_LARGE_SUMMARY)
        }
        "content_policy_violation" | "content_filter" | "moderation_blocked" | "safety_blocked" => {
            (Kind::InvalidRequest, false, CONTENT_FILTERED_SUMMARY)
        }
        "tools_not_supported" | "tool_use_not_supported" => {
            (Kind::InvalidRequest, false, TOOLS_UNSUPPORTED_SUMMARY)
        }
        "unimplemented" | "not_implemented" => {
            (Kind::InvalidRequest, false, UNSUPPORTED_OPERATION_SUMMARY)
        }
        "model_not_found"
        | "model_not_available"
        | "model_unavailable"
        | "unknown_model"
        | "no_such_model"
        | "unsupported_model"
        | "invalid_model"
        | "deploymentnotfound"
        | "modelnotfoundexception" => (Kind::InvalidRequest, false, MODEL_NOT_AVAILABLE_SUMMARY),
        "invalid_prompt"
        | "invalid_request_error"
        | "invalid_argument"
        | "failed_precondition"
        | "bad_request"
        | "validationexception"
        | "not_found_error"
        | "not_found"
        | "resourcenotfoundexception" => (Kind::InvalidRequest, false, GENERIC_REJECTED_SUMMARY),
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
        let violations = quota
            .get("violations")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let hard_limit = violations.iter().any(|violation| {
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
        let clearly_short_window = violations.iter().any(|violation| {
            violation
                .get("quotaId")
                .or_else(|| violation.get("quota_id"))
                .and_then(Value::as_str)
                .is_some_and(|id| {
                    let id = id.to_ascii_lowercase();
                    id.contains("perminute")
                        || id.contains("per_minute")
                        || id.contains("persecond")
                        || id.contains("per_second")
                        || id.contains("rpm")
                        || id.contains("tpm")
                })
        });
        return Some(
            if !hard_limit && (retry_after.is_some() || clearly_short_window) {
                (Kind::RateLimited, true, TEMPORARY_QUOTA_SUMMARY)
            } else {
                (Kind::QuotaExceeded, false, QUOTA_SETTINGS_SUMMARY)
            },
        );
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
        "context_length_exceeded",
        "too many tokens",
        "prompt is too long",
        "prompt exceeds",
        "input is too long",
        "input token count exceeds",
        "token count exceeds",
        "reduce the length of the messages",
        "exceeded model token limit",
        "token limit exceeded",
        "maximum number of tokens",
        "maximum allowed tokens",
        "exceeds the maximum number of input tokens",
        "context window",
    ]
    .iter()
    .any(|pattern| message.contains(pattern))
}

fn billing_or_credits_exhausted(message: &str) -> bool {
    let lowered = message.to_ascii_lowercase();
    [
        "credit balance is too low",
        "insufficient balance",
        "insufficient credits",
        "insufficient funds",
        "out of credits",
        "billing hard limit",
        "billing is not active",
        "billing has not been enabled",
        "please add credits",
        "top up your account",
        "payment required",
    ]
    .iter()
    .any(|pattern| lowered.contains(pattern))
}

fn media_rejected(message: &str) -> bool {
    let lowered = message.to_ascii_lowercase();
    let mentions_media = [
        "image",
        "video",
        "audio",
        "media",
        "multimodal",
        "vision",
        "pdf",
        "2013",
    ]
    .iter()
    .any(|needle| lowered.contains(needle));
    let mentions_rejection = [
        "invalid",
        "unsupported",
        "not support",
        "does not support",
        "cannot process",
        "could not process",
        "failed to process",
        "unable to decode",
        "corrupt",
        "too large",
        "format",
    ]
    .iter()
    .any(|needle| lowered.contains(needle));
    mentions_media && mentions_rejection
}

fn content_filtered(message: &str) -> bool {
    let lowered = message.to_ascii_lowercase();
    [
        "content policy",
        "safety policy",
        "usage policy",
        "content filter",
        "content management policy",
        "output blocked by content filtering",
        "moderation",
        "violates our safety",
    ]
    .iter()
    .any(|pattern| lowered.contains(pattern))
}

fn tools_unsupported(message: &str) -> bool {
    let lowered = message.to_ascii_lowercase();
    [
        "does not support tools",
        "does not support tool",
        "does not support function calling",
        "tools are not supported",
        "tool use is not supported",
        "function calling is not supported",
    ]
    .iter()
    .any(|pattern| lowered.contains(pattern))
}

fn model_not_found(payload: &Value, message: &str) -> bool {
    let lowered = message.to_ascii_lowercase();
    let param_is_model = payload
        .get("param")
        .and_then(Value::as_str)
        .is_some_and(|param| param.eq_ignore_ascii_case("model"));
    if [
        "unknown provider for model",
        "model not found",
        "no such model",
        "unknown model",
        "model is not available",
        "model is not supported",
        "model unavailable",
    ]
    .iter()
    .any(|pattern| lowered.contains(pattern))
    {
        return true;
    }
    (param_is_model || lowered.contains("model"))
        && [
            "does not exist",
            "not found",
            "unknown provider",
            "not available",
            "not supported",
        ]
        .iter()
        .any(|pattern| lowered.contains(pattern))
}

fn refine_invalid_request(
    status: Option<StatusCode>,
    payload: &Value,
    message: &str,
    summary: &'static str,
) -> Classification {
    if summary != GENERIC_REJECTED_SUMMARY {
        return (Kind::InvalidRequest, false, summary);
    }
    if context_overflow(message) {
        return (Kind::ContextOverflow, false, CONTEXT_OVERFLOW_SUMMARY);
    }
    if billing_or_credits_exhausted(message) {
        return (Kind::QuotaExceeded, false, BILLING_REQUIRED_SUMMARY);
    }
    let allows_model_check = status.is_none_or(|status| {
        matches!(
            status,
            StatusCode::BAD_REQUEST | StatusCode::NOT_FOUND | StatusCode::UNPROCESSABLE_ENTITY
        )
    });
    if allows_model_check && model_not_found(payload, message) {
        return (Kind::InvalidRequest, false, MODEL_NOT_AVAILABLE_SUMMARY);
    }
    if content_filtered(message) {
        return (Kind::InvalidRequest, false, CONTENT_FILTERED_SUMMARY);
    }
    if tools_unsupported(message) {
        return (Kind::InvalidRequest, false, TOOLS_UNSUPPORTED_SUMMARY);
    }
    if media_rejected(message) {
        return (Kind::InvalidRequest, false, MEDIA_REJECTED_SUMMARY);
    }
    (Kind::InvalidRequest, false, summary)
}

fn http_fallback(status: StatusCode, message: &str) -> Classification {
    match status {
        StatusCode::BAD_REQUEST
        | StatusCode::PAYLOAD_TOO_LARGE
        | StatusCode::UNPROCESSABLE_ENTITY
            if context_overflow(message) =>
        {
            (Kind::ContextOverflow, false, CONTEXT_OVERFLOW_SUMMARY)
        }
        StatusCode::PAYMENT_REQUIRED => (Kind::QuotaExceeded, false, BILLING_REQUIRED_SUMMARY),
        StatusCode::PAYLOAD_TOO_LARGE => (Kind::InvalidRequest, false, PAYLOAD_TOO_LARGE_SUMMARY),
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
            (Kind::Authentication, false, AUTH_REJECTED_SUMMARY)
        }
        StatusCode::TOO_MANY_REQUESTS if billing_or_credits_exhausted(message) => {
            (Kind::QuotaExceeded, false, BILLING_REQUIRED_SUMMARY)
        }
        StatusCode::TOO_MANY_REQUESTS => (Kind::RateLimited, true, RATE_LIMITED_SUMMARY),
        StatusCode::REQUEST_TIMEOUT | StatusCode::GATEWAY_TIMEOUT => {
            (Kind::Timeout, true, TIMEOUT_SUMMARY)
        }
        StatusCode::NOT_IMPLEMENTED | StatusCode::HTTP_VERSION_NOT_SUPPORTED => {
            (Kind::InvalidRequest, false, UNSUPPORTED_OPERATION_SUMMARY)
        }
        _ if status.is_server_error() => (Kind::Unavailable, true, UNAVAILABLE_SUMMARY),
        _ => (Kind::InvalidRequest, false, GENERIC_REJECTED_SUMMARY),
    }
}

fn unwrap_error_root(parsed: &Value) -> &Value {
    // Google's streaming endpoints often wrap error responses in a single-element JSON array.
    if let Some(first) = parsed.as_array().and_then(|items| items.first()) {
        first
    } else {
        parsed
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
    let root = unwrap_error_root(&parsed);
    let payload = root
        .get("error")
        .filter(|value| !value.is_null())
        .unwrap_or(root);
    let retry_after = retry_after_from_headers(headers).or_else(|| retry_delay(payload));
    let should_retry = response_header_value(headers, "x-should-retry")
        .as_deref()
        .and_then(parse_should_retry);
    let message = payload
        .get("message")
        .or_else(|| root.get("message"))
        .and_then(Value::as_str)
        .unwrap_or(raw_body);
    let fallback = http_fallback(status, message);
    let classified = payload_classification(payload, retry_after)
        .or_else(|| payload_classification(root, retry_after))
        .or_else(|| {
            response_header_value(headers, "x-amzn-errortype")
                .as_deref()
                .and_then(structured_error)
        });
    let (kind, retryable, summary) = match classified {
        // Vendors use invalid_request_error for token-window failures too.
        Some((Kind::InvalidRequest, _, GENERIC_REJECTED_SUMMARY))
            if fallback.0 == Kind::ContextOverflow =>
        {
            fallback
        }
        // Preserve HTTP 408/504 timeout classification even when body says generic server_error.
        Some((Kind::Unavailable, _, UNAVAILABLE_SUMMARY)) if fallback.0 == Kind::Timeout => {
            fallback
        }
        // Preserve HTTP 402 billing/payment classification over generic invalid_request_error.
        Some((Kind::InvalidRequest, _, GENERIC_REJECTED_SUMMARY))
            if status == StatusCode::PAYMENT_REQUIRED =>
        {
            fallback
        }
        // Gateways sometimes return 429 with rate_limit_error when balance is exhausted.
        Some((Kind::RateLimited, _, _)) if billing_or_credits_exhausted(message) => {
            (Kind::QuotaExceeded, false, BILLING_REQUIRED_SUMMARY)
        }
        Some(classified) => classified,
        None => fallback,
    };
    let (kind, retryable, summary) = if kind == Kind::InvalidRequest {
        refine_invalid_request(Some(status), payload, message, summary)
    } else {
        (kind, retryable, summary)
    };
    let mut body = public_error_summary(summary, payload, message);
    for name in [
        "x-request-id",
        "request-id",
        "openai-request-id",
        "x-goog-request-id",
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
    // Recognize OpenAI Responses reasoning-content array-length errors so the
    // compatibility retry can strip plaintext reasoning content while still
    // presenting readable prose if the retry is exhausted.
    if summary == FIELD_TOO_LONG_SUMMARY
        && [
            payload.get("param").and_then(Value::as_str).unwrap_or(""),
            message,
        ]
        .iter()
        .any(|value| value.contains("input[") && value.contains(".content"))
    {
        return REASONING_CONTENT_TOO_LONG_SUMMARY.to_owned();
    }
    summary.to_owned()
}

fn classify_stream_message_fallback(payload: &Value, message: &str) -> Classification {
    if context_overflow(message) {
        return (Kind::ContextOverflow, false, CONTEXT_OVERFLOW_SUMMARY);
    }
    if billing_or_credits_exhausted(message) {
        return (Kind::QuotaExceeded, false, BILLING_REQUIRED_SUMMARY);
    }
    if model_not_found(payload, message) {
        return (Kind::InvalidRequest, false, MODEL_NOT_AVAILABLE_SUMMARY);
    }
    if content_filtered(message) {
        return (Kind::InvalidRequest, false, CONTENT_FILTERED_SUMMARY);
    }
    if tools_unsupported(message) {
        return (Kind::InvalidRequest, false, TOOLS_UNSUPPORTED_SUMMARY);
    }
    if media_rejected(message) {
        return (Kind::InvalidRequest, false, MEDIA_REJECTED_SUMMARY);
    }
    let lowered = message.to_ascii_lowercase();
    if ["rate limit", "too many requests", "throttl"]
        .iter()
        .any(|pattern| lowered.contains(pattern))
    {
        return (Kind::RateLimited, true, RATE_LIMITED_SUMMARY);
    }
    if ["request timeout", "timed out", "deadline exceeded"]
        .iter()
        .any(|pattern| lowered.contains(pattern))
    {
        return (Kind::Timeout, true, TIMEOUT_SUMMARY);
    }
    if ["connection reset", "connection refused", "broken pipe"]
        .iter()
        .any(|pattern| lowered.contains(pattern))
    {
        return (Kind::Connection, true, CONNECTION_FAILED_SUMMARY);
    }
    if [
        "unauthorized",
        "unauthenticated",
        "invalid api key",
        "authentication failed",
    ]
    .iter()
    .any(|pattern| lowered.contains(pattern))
    {
        return (Kind::Authentication, false, AUTH_REJECTED_SUMMARY);
    }
    let retryable = [
        "temporarily unavailable",
        "service unavailable",
        "server overloaded",
        "server is busy",
        "overloaded",
        "internal server error",
    ]
    .iter()
    .any(|pattern| lowered.contains(pattern));
    (
        Kind::Unavailable,
        retryable,
        if retryable {
            UNAVAILABLE_SUMMARY
        } else {
            STREAM_ERROR_SUMMARY
        },
    )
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
        (Some((Kind::InvalidRequest, _, GENERIC_REJECTED_SUMMARY)), Some(fallback))
            if fallback.0 == Kind::ContextOverflow =>
        {
            Some(fallback)
        }
        (Some((Kind::Unavailable, _, UNAVAILABLE_SUMMARY)), Some(fallback))
            if fallback.0 == Kind::Timeout =>
        {
            Some(fallback)
        }
        (Some((Kind::RateLimited, _, _)), _) if billing_or_credits_exhausted(message) => {
            Some((Kind::QuotaExceeded, false, BILLING_REQUIRED_SUMMARY))
        }
        (classified, fallback) => classified.or(fallback),
    };
    let (kind, retryable, summary) =
        classified.unwrap_or_else(|| classify_stream_message_fallback(payload, message));
    let (kind, retryable, summary) = if kind == Kind::InvalidRequest {
        refine_invalid_request(status, payload, message, summary)
    } else {
        (kind, retryable, summary)
    };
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
        ProviderError::HttpStatus {
            status, kind, body, ..
        } => {
            let body = body.trim();
            if body.is_empty() {
                format!("upstream HTTP {status} ({kind:?})")
            } else {
                format!("upstream HTTP {status} ({kind:?}): {body}")
            }
        }
        ProviderError::ProviderClassified { kind, message, .. } => {
            let safe = agena_failure::diagnostic::scrubbed_preserve(message, 200);
            if safe.is_empty() {
                format!("provider error ({kind:?})")
            } else {
                format!("provider error ({kind:?}): {safe}")
            }
        }
        ProviderError::Http(error) => {
            let classified = classify_reqwest_error(error);
            format!(
                "upstream HTTP transport failed ({:?}): {}",
                classified.kind, classified.summary
            )
        }
        ProviderError::MediaBudgetExceeded { protocol, limit } => {
            format!("{protocol} inline media exceeds the {limit}-byte payload budget")
        }
        ProviderError::Config(_) => "provider configuration error".to_owned(),
        error => error.provider_error_kind().map_or_else(
            || "provider operation failed".to_owned(),
            |kind| format!("provider operation failed ({kind:?})"),
        ),
    }
}
