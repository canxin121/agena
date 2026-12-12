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

#[test]
fn model_not_found_errors_produce_safe_actionable_diagnostics() {
    use reqwest::{StatusCode, header::HeaderMap};

    let by_code = classify_http_response_error(
        "local",
        StatusCode::BAD_REQUEST,
        &HeaderMap::new(),
        r#"{"error":{"code":"model_not_found","message":"unknown provider for model gpt-6.3-astra secret=private","param":"model","type":"invalid_request_error"}}"#,
    );
    assert_eq!(
        by_code.provider_error_kind(),
        Some(ProviderErrorKind::InvalidRequest)
    );
    assert!(!by_code.retryable());
    assert!(
        by_code
            .to_string()
            .contains("selected model is not available on this provider")
    );
    assert!(!by_code.to_string().contains("secret=private"));
    let diag = provider_error_diagnostic(&by_code);
    assert!(diag.contains("400 Bad Request"));
    assert!(diag.contains("selected model is not available on this provider"));
    assert!(!diag.contains("secret=private"));

    let by_message = classify_http_response_error(
        "local",
        StatusCode::BAD_REQUEST,
        &HeaderMap::new(),
        r#"{"error":{"type":"invalid_request_error","param":"model","message":"unknown provider for model custom-model secret=private"}}"#,
    );
    assert_eq!(
        by_message.provider_error_kind(),
        Some(ProviderErrorKind::InvalidRequest)
    );
    assert!(!by_message.retryable());
    assert!(
        by_message
            .to_string()
            .contains("selected model is not available on this provider")
    );
    assert!(!by_message.to_string().contains("secret=private"));
}

#[test]
fn http_402_501_409_413_504_billing_google_array_and_media_are_classified_accurately() {
    use reqwest::{StatusCode, header::HeaderMap};

    // HTTP 402 Payment Required -> QuotaExceeded (not InvalidRequest)
    let payment = classify_http_response_error(
        "openrouter",
        StatusCode::PAYMENT_REQUIRED,
        &HeaderMap::new(),
        r#"{"error":{"message":"insufficient credits"}}"#,
    );
    assert_eq!(
        payment.provider_error_kind(),
        Some(ProviderErrorKind::QuotaExceeded)
    );
    assert!(!payment.retryable());

    // Anthropic HTTP 400 low credit balance -> QuotaExceeded
    let anthropic_billing = classify_http_response_error(
        "anthropic",
        StatusCode::BAD_REQUEST,
        &HeaderMap::new(),
        r#"{"error":{"type":"invalid_request_error","message":"Your credit balance is too low to access the Anthropic API."}}"#,
    );
    assert_eq!(
        anthropic_billing.provider_error_kind(),
        Some(ProviderErrorKind::QuotaExceeded)
    );
    assert!(!anthropic_billing.retryable());

    // HTTP 501 Not Implemented -> non-retryable InvalidRequest
    let unimplemented = classify_http_response_error(
        "gateway",
        StatusCode::NOT_IMPLEMENTED,
        &HeaderMap::new(),
        "not implemented",
    );
    assert_eq!(
        unimplemented.provider_error_kind(),
        Some(ProviderErrorKind::InvalidRequest)
    );
    assert!(!unimplemented.retryable());

    // HTTP 409 Conflict -> non-retryable InvalidRequest
    let conflict =
        classify_http_response_error("gateway", StatusCode::CONFLICT, &HeaderMap::new(), "{}");
    assert_eq!(
        conflict.provider_error_kind(),
        Some(ProviderErrorKind::InvalidRequest)
    );
    assert!(!conflict.retryable());

    // HTTP 413 with Anthropic request_too_large preserves payload-too-large summary
    let too_large = classify_http_response_error(
        "anthropic",
        StatusCode::PAYLOAD_TOO_LARGE,
        &HeaderMap::new(),
        r#"{"error":{"type":"request_too_large","message":"Request exceeds maximum size"}}"#,
    );
    assert!(too_large.to_string().contains(PAYLOAD_TOO_LARGE_SUMMARY));

    // HTTP 504 with generic server_error preserves Timeout
    let timeout = classify_http_response_error(
        "gateway",
        StatusCode::GATEWAY_TIMEOUT,
        &HeaderMap::new(),
        r#"{"error":{"type":"server_error","message":"upstream timed out"}}"#,
    );
    assert_eq!(
        timeout.provider_error_kind(),
        Some(ProviderErrorKind::Timeout)
    );
    assert!(timeout.retryable());

    // Google JSON array error body [{"error": ...}] is unwrapped cleanly
    let google_array = classify_http_response_error(
        "google",
        StatusCode::TOO_MANY_REQUESTS,
        &HeaderMap::new(),
        r#"[{"error":{"code":429,"status":"RESOURCE_EXHAUSTED","details":[{"@type":"type.googleapis.com/google.rpc.QuotaFailure","violations":[{"quotaId":"GenerateRequestsPerMinute"}]}]}}]"#,
    );
    assert_eq!(
        google_array.provider_error_kind(),
        Some(ProviderErrorKind::RateLimited)
    );
    assert!(google_array.retryable());

    // HTTP 400 media rejection produces MEDIA_REJECTED_SUMMARY (so auto-recovery detects it)
    let media = classify_http_response_error(
        "openai",
        StatusCode::BAD_REQUEST,
        &HeaderMap::new(),
        r#"{"error":{"type":"invalid_request_error","message":"Unsupported image format in attachment"}}"#,
    );
    assert_eq!(
        media.provider_error_kind(),
        Some(ProviderErrorKind::InvalidRequest)
    );
    assert!(media.to_string().contains(MEDIA_REJECTED_SUMMARY));

    // x-should-retry: true must not force retries on InvalidRequest
    let mut headers = HeaderMap::new();
    headers.insert("x-should-retry", "true".parse().unwrap());
    let bad_req = classify_http_response_error("openai", StatusCode::BAD_REQUEST, &headers, "{}");
    assert!(!bad_req.retryable());
}

#[test]
fn stream_errors_classify_context_overflow_ollama_strings_and_rate_limits() {
    // OpenAI/Anthropic in-band context overflow without numeric HTTP status
    let overflow = json!({
        "type": "error",
        "error": {
            "type": "invalid_request_error",
            "message": "prompt is too long: 210000 tokens > 200000 maximum"
        }
    });
    let err = stream_error_from_event("anthropic", &overflow).expect("overflow event");
    assert_eq!(
        err.provider_error_kind(),
        Some(ProviderErrorKind::ContextOverflow)
    );
    assert!(!err.retryable());

    // Ollama flat string model-not-found error
    let ollama_missing = json!({"error": "model 'llama99' not found"});
    let err = stream_error_from_event("ollama", &ollama_missing).expect("ollama error");
    assert_eq!(
        err.provider_error_kind(),
        Some(ProviderErrorKind::InvalidRequest)
    );
    assert!(!err.retryable());
    assert!(err.to_string().contains(MODEL_NOT_AVAILABLE_SUMMARY));

    // Ollama tools unsupported error
    let ollama_tools = json!({"error": "registry.ollama.ai/library/gemma does not support tools"});
    let err = stream_error_from_event("ollama", &ollama_tools).expect("ollama tools error");
    assert_eq!(
        err.provider_error_kind(),
        Some(ProviderErrorKind::InvalidRequest)
    );
    assert!(err.to_string().contains(TOOLS_UNSUPPORTED_SUMMARY));

    // Message-matched rate-limit stream error maps to RateLimited (not Unavailable)
    let rate_limit = json!({"type": "error", "message": "Rate limit exceeded, please slow down"});
    let err = stream_error_from_event("gateway", &rate_limit).expect("rate limit event");
    assert_eq!(
        err.provider_error_kind(),
        Some(ProviderErrorKind::RateLimited)
    );
    assert!(err.retryable());

    // provider_error_diagnostic preserves safe summary for ProviderClassified
    let diag = provider_error_diagnostic(&err);
    assert!(diag.contains("RateLimited"));
    assert!(diag.contains("Provider rate limit exceeded."));
}

#[test]
fn strip_request_id_tags_and_semantic_keys_align() {
    let tagged = format!("{MODEL_NOT_AVAILABLE_SUMMARY} [x-request-id=req_123] [cf-ray=abc-1]");
    assert_eq!(strip_request_id_tags(&tagged), MODEL_NOT_AVAILABLE_SUMMARY);
    assert_eq!(
        user_presentation_key_for_provider_summary(&tagged),
        Some("provider.model_not_available")
    );
    assert_eq!(
        user_presentation_key_for_provider_summary(MEDIA_REJECTED_SUMMARY),
        Some("provider.media_rejected")
    );
}
