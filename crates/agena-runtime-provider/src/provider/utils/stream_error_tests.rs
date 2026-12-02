//! Stream error classification covers the codes real gateways emit.

use super::*;
use agena_provider::ProviderErrorKind;
use serde_json::json;

fn classified(error: ProviderError) -> (ProviderErrorKind, bool) {
    match error {
        ProviderError::ProviderClassified {
            kind, retryable, ..
        } => (kind, retryable),
        other => panic!("expected a classified provider error, got {other:?}"),
    }
}

#[test]
fn gateway_internal_server_error_is_retryable() {
    // OpenAI-compatible gateways report their own failures with the OpenAI
    // style code. A corrupt terminal frame from one of them is a transient
    // transport/proxy condition, not a rejection of the request.
    let event = json!({
        "type": "response.failed",
        "response": {
            "status": "failed",
            "error": {
                "type": "server_error",
                "code": "internal_server_error",
                "message": "internal error"
            }
        }
    });
    let (kind, retryable) =
        classified(stream_error_from_event("local", &event).expect("failure event"));
    assert_eq!(kind, ProviderErrorKind::Unavailable);
    assert!(retryable, "internal_server_error must resample the request");
}

#[test]
fn request_scoped_stream_errors_stay_terminal() {
    // A malformed request is not a transport condition; retrying it only
    // repeats the rejection.
    let event = json!({
        "type": "error",
        "code": "invalid_prompt",
        "message": "unsupported instruction"
    });
    let (kind, retryable) =
        classified(stream_error_from_event("local", &event).expect("failure event"));
    assert_eq!(kind, ProviderErrorKind::InvalidRequest);
    assert!(!retryable);
}

#[test]
fn unknown_stream_error_codes_are_not_retried() {
    let event = json!({
        "type": "error",
        "code": "unrecognized_gateway_code",
        "message": "something the classifier does not know"
    });
    let (kind, retryable) =
        classified(stream_error_from_event("local", &event).expect("failure event"));
    assert_eq!(kind, ProviderErrorKind::Unavailable);
    assert!(!retryable);
}

#[test]
fn http_error_classification_uses_vendor_codes_and_safe_diagnostics() {
    use reqwest::{StatusCode, header::HeaderMap};
    let mut headers = HeaderMap::new();
    headers.insert("retry-after", "7".parse().unwrap());
    headers.insert("request-id", "req-anthropic".parse().unwrap());
    headers.insert("x-amzn-requestid", "req-aws".parse().unwrap());
    headers.insert("x-should-retry", "TrUe".parse().unwrap());
    let error = classify_http_response_error(
        "gateway",
        StatusCode::TOO_MANY_REQUESTS,
        &headers,
        r#"{"error":{"code":"insufficient_quota","message":"echoed-credential https://a:b@example.com/?key=private"}}"#,
    );
    assert_eq!(
        error.provider_error_kind(),
        Some(ProviderErrorKind::QuotaExceeded)
    );
    assert_eq!(error.retry_after(), Some(std::time::Duration::from_secs(7)));
    assert_eq!(error.should_retry(), Some(true));
    assert!(!error.retryable());
    let diagnostic = error.to_string();
    assert!(diagnostic.contains("req-anthropic"));
    assert!(diagnostic.contains("req-aws"));
    assert!(!diagnostic.contains("echoed-credential"));
    assert!(!diagnostic.contains("key=private"));

    headers.clear();
    headers.insert(
        "x-amzn-errortype",
        "com.amazonaws#ThrottlingException:bedrock".parse().unwrap(),
    );
    headers.insert("x-should-retry", "false".parse().unwrap());
    let error = classify_http_response_error("aws", StatusCode::BAD_REQUEST, &headers, "{}");
    assert_eq!(
        error.provider_error_kind(),
        Some(ProviderErrorKind::RateLimited)
    );
    assert!(!error.retryable());

    let error = classify_http_response_error(
        "gateway",
        StatusCode::PAYLOAD_TOO_LARGE,
        &HeaderMap::new(),
        "max body",
    );
    assert_eq!(
        error.provider_error_kind(),
        Some(ProviderErrorKind::InvalidRequest)
    );
    let error = classify_http_response_error(
        "gateway",
        StatusCode::BAD_GATEWAY,
        &HeaderMap::new(),
        "context length",
    );
    assert_eq!(
        error.provider_error_kind(),
        Some(ProviderErrorKind::Unavailable)
    );
}

#[test]
fn google_retry_info_and_http_dates_are_supported() {
    use reqwest::{StatusCode, header::HeaderMap};
    use std::time::Duration;

    let mut headers = HeaderMap::new();
    let date = chrono::Utc::now() + chrono::Duration::seconds(120);
    headers.insert(
        "retry-after",
        date.format("%a, %d %b %Y %T GMT")
            .to_string()
            .parse()
            .unwrap(),
    );
    let delay = retry_after_from_headers(&headers).unwrap();
    assert!((Duration::from_secs(118)..=Duration::from_secs(120)).contains(&delay));
    let payload = json!({"error":{"status":"RESOURCE_EXHAUSTED","details":[
        {"@type":"type.googleapis.com/google.rpc.RetryInfo","retryDelay":"3.25s"},
        {"@type":"type.googleapis.com/google.rpc.QuotaFailure","violations":[{"quotaId":"GenerateRequestsPerMinute"}]}
    ]}});
    let error = classify_http_response_error(
        "google",
        StatusCode::TOO_MANY_REQUESTS,
        &HeaderMap::new(),
        &payload.to_string(),
    );
    assert_eq!(
        error.provider_error_kind(),
        Some(ProviderErrorKind::RateLimited)
    );
    assert_eq!(error.retry_after(), Some(Duration::from_millis(3250)));

    let overload =
        json!({"type":"error","error":{"type":"overloaded_error","message":"private input"}});
    let error = stream_error_from_event("anthropic", &overload).unwrap();
    assert_eq!(
        error.provider_error_kind(),
        Some(ProviderErrorKind::Unavailable)
    );
    assert!(error.retryable());
    assert!(!error.to_string().contains("private input"));
}
