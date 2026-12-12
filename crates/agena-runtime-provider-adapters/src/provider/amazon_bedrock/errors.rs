use agena_provider::ProviderErrorKind as Kind;
use agena_provider_bedrock_streaming::{BedrockStreamDecodeError, BedrockStreamServiceError};
use reqwest::{StatusCode, header::HeaderMap};
use serde_json::Value;

use crate::provider::utils;

use super::{ADAPTER_KIND, PROVIDER_ID, ProviderError};

const STREAMING_UNSUPPORTED: &str =
    "This Amazon Bedrock model does not support the requested streaming operation.";

#[derive(Debug, Clone, Copy)]
struct AwsError {
    kind: Kind,
    retryable: bool,
    summary: &'static str,
    credential_rejected: bool,
}

impl AwsError {
    fn new(kind: Kind, retryable: bool, summary: &'static str) -> Self {
        Self {
            kind,
            retryable,
            summary,
            credential_rejected: false,
        }
    }

    fn classification(
        code: &str,
        message: &str,
        original_status: Option<StatusCode>,
        static_credentials: bool,
    ) -> Option<Self> {
        use Kind::*;
        let code = code
            .rsplit('#')
            .next()?
            .split(':')
            .next()?
            .trim()
            .to_ascii_lowercase();
        let (kind, retryable, summary) = match code.as_str() {
            "expiredtokenexception" | "expiredtoken" => {
                let summary = if static_credentials {
                    "Amazon Bedrock rejected an expired AWS session token. Rotate the configured AWS access key, secret key, and session token together."
                } else {
                    "Amazon Bedrock rejected an expired AWS session token. Refresh or rotate the credentials supplied by the AWS credential chain."
                };
                return Some(Self {
                    credential_rejected: true,
                    ..Self::new(Authentication, false, summary)
                });
            }
            "requesttimetooskewed" | "requesttimetooskewedexception" | "requestexpired" => (
                Authentication,
                false,
                "Amazon Bedrock rejected the SigV4 timestamp. Synchronize the system clock with a trusted time source.",
            ),
            "unrecognizedclientexception"
            | "invalidclienttokenid"
            | "invalidsignatureexception" => {
                return Some(Self {
                    credential_rejected: true,
                    ..Self::new(
                        Authentication,
                        false,
                        "Amazon Bedrock rejected the AWS credentials or signature. Check the credentials and signing region.",
                    )
                });
            }
            "accessdenied"
            | "accessdeniedexception"
            | "unauthorizedexception"
            | "signaturedoesnotmatch"
            | "missingauthenticationtokenexception"
            | "incompletesignatureexception" => (
                Authentication,
                false,
                "Amazon Bedrock denied access. Check the AWS credentials, signing region, and IAM permissions.",
            ),
            "throttling"
            | "throttlingexception"
            | "toomanyrequestsexception"
            | "requestlimitexceeded"
            | "slowdown" => (RateLimited, true, "Amazon Bedrock throttled the request."),
            "servicequotaexceededexception" | "quotaexceededexception" => (
                QuotaExceeded,
                false,
                "Amazon Bedrock service quota exceeded.",
            ),
            "validationexception" | "unsupportedoperationexception"
                if streaming_unsupported(message) =>
            {
                (InvalidRequest, false, STREAMING_UNSUPPORTED)
            }
            "validationexception" if context_overflow(message) => (
                ContextOverflow,
                false,
                "Input exceeds the Amazon Bedrock model's context window.",
            ),
            "validationexception"
            | "resourcenotfoundexception"
            | "unsupportedoperationexception" => (
                InvalidRequest,
                false,
                "Amazon Bedrock rejected the request.",
            ),
            "modeltimeoutexception" | "requesttimeoutexception" | "requesttimeout" => {
                (Timeout, true, "Amazon Bedrock inference timed out.")
            }
            "modelnotreadyexception" => {
                (Unavailable, true, "The Amazon Bedrock model is not ready.")
            }
            "serviceunavailable"
            | "serviceunavailableexception"
            | "internalserverexception"
            | "internalerror"
            | "internalfailure" => (
                Unavailable,
                true,
                "Amazon Bedrock is temporarily unavailable.",
            ),
            "modelstreamerrorexception" | "modelerrorexception" => {
                match original_status.map(|status| status.as_u16()) {
                    Some(408 | 504) => (
                        Timeout,
                        true,
                        "The upstream Amazon Bedrock model timed out.",
                    ),
                    Some(429) => (
                        RateLimited,
                        true,
                        "The upstream Amazon Bedrock model throttled the request.",
                    ),
                    Some(401 | 403) => (
                        Authentication,
                        false,
                        "The upstream Amazon Bedrock model denied access.",
                    ),
                    Some(400..=499) if context_overflow(message) => (
                        ContextOverflow,
                        false,
                        "Input exceeds the Amazon Bedrock model's context window.",
                    ),
                    Some(400..=499) => (
                        InvalidRequest,
                        false,
                        "The upstream Amazon Bedrock model rejected the request.",
                    ),
                    _ => (
                        Unavailable,
                        true,
                        "The upstream Amazon Bedrock model failed.",
                    ),
                }
            }
            _ => return None,
        };
        Some(Self::new(kind, retryable, summary))
    }
}

pub(super) async fn classify_http_error(
    operation: &str,
    response: reqwest::Response,
    static_credentials: bool,
) -> Result<(ProviderError, bool), ProviderError> {
    let status = response.status();
    let headers = response.headers().clone();
    let body = utils::response_text_bounded(
        response,
        utils::MAX_PROVIDER_ERROR_RESPONSE_BYTES,
        "Bedrock error response",
    )
    .await
    .unwrap_or_default();
    utils::adapter_log_http_response_open(PROVIDER_ID, ADAPTER_KIND, operation, status, &headers);
    Ok(http_error(status, &headers, &body, static_credentials))
}

pub(super) fn http_error(
    status: StatusCode,
    headers: &HeaderMap,
    body: &str,
    static_credentials: bool,
) -> (ProviderError, bool) {
    let payload = serde_json::from_str::<Value>(body).unwrap_or(Value::Null);
    let error = payload.get("error").unwrap_or(&payload);
    let message = field(error, &["message", "originalMessage"])
        .and_then(Value::as_str)
        .unwrap_or_default();
    let original_status = field(error, &["originalStatusCode"])
        .and_then(|value| {
            value
                .as_u64()
                .and_then(|status| u16::try_from(status).ok())
                .or_else(|| value.as_str()?.parse().ok())
        })
        .and_then(|status| StatusCode::from_u16(status).ok());
    let codes = headers
        .get("x-amzn-errortype")
        .and_then(|value| value.to_str().ok())
        .into_iter()
        .chain([error, &payload].into_iter().filter_map(|value| {
            field(value, &["__type", "code", "errorCode", "type"]).and_then(Value::as_str)
        }));
    let aws = codes.into_iter().find_map(|code| {
        AwsError::classification(code, message, original_status, static_credentials)
    });
    let mut classified = utils::classify_http_response_error(PROVIDER_ID, status, headers, body);
    if let Some(aws) = aws {
        if let ProviderError::HttpStatus {
            kind,
            retryable,
            body,
            ..
        } = &mut classified
        {
            *kind = aws.kind;
            *retryable = aws.retryable;
            // Retain the bounded request identifiers from the shared HTTP diagnostic,
            // and keep a more specific safe summary (e.g. model-not-available or
            // media-rejection) instead of replacing it with a generic Bedrock rejection.
            let request_ids = body
                .find(" [")
                .map(|start| &body[start..])
                .unwrap_or_default();
            let base_summary = utils::strip_request_id_tags(body);
            let keep_specific = aws.kind == Kind::InvalidRequest
                && matches!(
                    aws.summary,
                    "Amazon Bedrock rejected the request."
                        | "The upstream Amazon Bedrock model rejected the request."
                )
                && matches!(
                    base_summary,
                    utils::MODEL_NOT_AVAILABLE_SUMMARY
                        | utils::MEDIA_REJECTED_SUMMARY
                        | utils::CONTENT_FILTERED_SUMMARY
                        | utils::TOOLS_UNSUPPORTED_SUMMARY
                        | utils::PAYLOAD_TOO_LARGE_SUMMARY
                );
            let chosen = if keep_specific {
                base_summary
            } else {
                aws.summary
            };
            *body = format!("{chosen}{request_ids}");
        }
        return (classified, aws.credential_rejected);
    }
    (classified, false)
}

pub(super) fn aws_stream_error(
    error: BedrockStreamDecodeError,
    static_credentials: bool,
) -> ProviderError {
    match error {
        BedrockStreamDecodeError::Transport(error) => error.into(),
        BedrockStreamDecodeError::Decode(error) => malformed_response(error),
        BedrockStreamDecodeError::Service(error) => {
            service_stream_error(&error, static_credentials)
        }
    }
}

pub(super) fn service_stream_error(
    error: &BedrockStreamServiceError,
    static_credentials: bool,
) -> ProviderError {
    let original_status = error
        .original_status_code
        .and_then(|code| StatusCode::from_u16(code).ok());
    let aws = AwsError::classification(
        &error.event_type,
        error.original_message.as_deref().unwrap_or(&error.message),
        original_status,
        static_credentials,
    );
    if let Some(aws) = aws {
        ProviderError::classified(PROVIDER_ID, aws.kind, aws.summary, aws.retryable)
    } else if let Some(status) = original_status {
        utils::classify_http_response_error(PROVIDER_ID, status, &HeaderMap::new(), "")
    } else {
        ProviderError::classified(
            PROVIDER_ID,
            Kind::Unavailable,
            "Amazon Bedrock reported a stream service error.",
            error.retryable,
        )
    }
}

pub(super) fn requires_nonstreaming(error: &ProviderError) -> bool {
    match error {
        ProviderError::HttpStatus {
            body,
            kind: Kind::InvalidRequest,
            ..
        } => body.starts_with(STREAMING_UNSUPPORTED),
        ProviderError::ProviderClassified {
            message,
            kind: Kind::InvalidRequest,
            ..
        } => message == STREAMING_UNSUPPORTED,
        _ => false,
    }
}

pub(super) fn malformed_response(message: impl Into<String>) -> ProviderError {
    ProviderError::classified(PROVIDER_ID, Kind::MalformedResponse, message, true)
}

fn field<'a>(value: &'a Value, names: &[&str]) -> Option<&'a Value> {
    let object = value.as_object()?;
    names.iter().find_map(|name| {
        object
            .iter()
            .find_map(|(key, value)| key.eq_ignore_ascii_case(name).then_some(value))
    })
}

fn streaming_unsupported(message: &str) -> bool {
    let message = message.to_ascii_lowercase();
    [
        "does not support stream",
        "doesn't support stream",
        "streaming is not supported",
        "streaming is unsupported",
        "does not support conversestream",
        "doesn't support conversestream",
        "conversestream is not supported",
    ]
    .iter()
    .any(|phrase| message.contains(phrase))
        || (message.contains("tool")
            && message.contains("stream")
            && [
                "does not support tool",
                "doesn't support tool",
                "not supported",
                "unsupported",
            ]
            .iter()
            .any(|phrase| message.contains(phrase)))
}

fn context_overflow(message: &str) -> bool {
    let message = message.to_ascii_lowercase();
    [
        "context window",
        "context length",
        "too many tokens",
        "input is too long",
        "prompt is too long",
        "maximum number of tokens",
        "maximum context length",
        "exceeds the context window",
        "token limit exceeded",
    ]
    .iter()
    .any(|phrase| message.contains(phrase))
}
