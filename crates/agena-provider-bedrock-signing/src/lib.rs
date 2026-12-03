//! # agena-provider-bedrock-signing
//!
//! Concrete AWS SigV4 signing adapter for Amazon Bedrock requests.
//!
//! Computes the SigV4 signed headers ([`signed_headers`]) for Bedrock API
//! calls, with typed errors ([`BedrockSigningError`]).

use std::time::SystemTime;

use agena_provider_bedrock_auth::AwsCredentials;
use aws_sigv4::{
    http_request::{SignableBody, SignableRequest, SigningSettings, sign},
    sign::v4,
};

#[derive(Debug, thiserror::Error)]
/// Error signing an Amazon Bedrock request.
pub enum BedrockSigningError {
    #[error("signing parameters: {0}")]
    SigningParameters(String),
    #[error("signable request: {0}")]
    SignableRequest(String),
    #[error("request signing: {0}")]
    Signing(String),
    #[error("signing request construction: {0}")]
    RequestConstruction(String),
    #[error("invalid header name `{name}`: {error}")]
    HeaderName { name: String, error: String },
    #[error("invalid header value for `{name}`: {error}")]
    HeaderValue { name: String, error: String },
}

/// Apply Bedrock's AWS SigV4 signature to a request and return the complete
/// header map. The caller owns request dispatch and provider-specific logging.
pub fn signed_headers(
    method: &str,
    url: &str,
    body: &[u8],
    headers: &[(String, String)],
    credentials: &AwsCredentials,
    region: &str,
) -> Result<http::HeaderMap, BedrockSigningError> {
    signed_headers_at(
        method,
        url,
        body,
        headers,
        credentials,
        region,
        SystemTime::now(),
    )
}

/// Apply Bedrock's AWS SigV4 signature to a request using a precomputed
/// SHA-256 hex digest of the body and return the complete header map.
pub fn signed_headers_for_payload_hash(
    method: &str,
    url: &str,
    payload_sha256: &str,
    headers: &[(String, String)],
    credentials: &AwsCredentials,
    region: &str,
) -> Result<http::HeaderMap, BedrockSigningError> {
    signed_headers_at_for_payload_hash(
        method,
        url,
        payload_sha256,
        headers,
        credentials,
        region,
        SystemTime::now(),
    )
}

/// Sign a Bedrock request using a precomputed SHA-256 hex digest of the body
/// and an explicit timestamp.
pub fn signed_headers_at_for_payload_hash(
    method: &str,
    url: &str,
    payload_sha256: &str,
    headers: &[(String, String)],
    credentials: &AwsCredentials,
    region: &str,
    signing_time: SystemTime,
) -> Result<http::HeaderMap, BedrockSigningError> {
    signed_headers_with_body(
        method,
        url,
        SignableBody::Precomputed(payload_sha256.to_owned()),
        headers,
        credentials,
        region,
        signing_time,
    )
}

/// Sign a Bedrock request using an explicit timestamp. Header names are
/// case-insensitive and the last value wins. The signer supplies the
/// authorization, date and session token, and derives the host from the URI.
pub fn signed_headers_at(
    method: &str,
    url: &str,
    body: &[u8],
    headers: &[(String, String)],
    credentials: &AwsCredentials,
    region: &str,
    signing_time: SystemTime,
) -> Result<http::HeaderMap, BedrockSigningError> {
    signed_headers_with_body(
        method,
        url,
        SignableBody::Bytes(body),
        headers,
        credentials,
        region,
        signing_time,
    )
}

fn signed_headers_with_body(
    method: &str,
    url: &str,
    body: SignableBody<'_>,
    headers: &[(String, String)],
    credentials: &AwsCredentials,
    region: &str,
    signing_time: SystemTime,
) -> Result<http::HeaderMap, BedrockSigningError> {
    let mut canonical_headers = http::HeaderMap::with_capacity(headers.len());
    for (name, value) in headers {
        let header = http::header::HeaderName::from_bytes(name.as_bytes()).map_err(|error| {
            BedrockSigningError::HeaderName {
                name: name.clone(),
                error: error.to_string(),
            }
        })?;
        if matches!(
            header.as_str(),
            "authorization" | "x-amz-date" | "x-amz-security-token" | "host"
        ) {
            continue;
        }
        let value = http::header::HeaderValue::from_str(value).map_err(|error| {
            BedrockSigningError::HeaderValue {
                name: name.clone(),
                error: error.to_string(),
            }
        })?;
        canonical_headers.insert(header, value);
    }

    let identity = credentials.clone().into();
    let signing_params = v4::SigningParams::builder()
        .identity(&identity)
        .region(region)
        .name("bedrock")
        .time(signing_time)
        .settings(SigningSettings::default())
        .build()
        .map_err(|error| {
            BedrockSigningError::SigningParameters(
                agena_failure::diagnostic::format_error_chain_with_context(
                    "failed to build Amazon Bedrock SigV4 signing parameters",
                    &error,
                ),
            )
        })?;
    let signable_request = SignableRequest::new(
        method,
        url,
        canonical_headers.iter().map(|(name, value)| {
            let value = std::str::from_utf8(value.as_bytes()).expect("header came from a string");
            (name.as_str(), value)
        }),
        body,
    )
    .map_err(|error| {
        BedrockSigningError::SignableRequest(
            agena_failure::diagnostic::format_error_chain_with_context(
                "failed to build the Amazon Bedrock signable request",
                &error,
            ),
        )
    })?;
    let mut request = http::Request::builder()
        .method(method)
        .uri(url)
        .body(())
        .map_err(|error| {
            BedrockSigningError::RequestConstruction(
                agena_failure::diagnostic::format_error_chain_with_context(
                    "failed to construct the signed Amazon Bedrock request",
                    &error,
                ),
            )
        })?;
    if request.uri().scheme().is_none() || request.uri().host().is_none() {
        return Err(BedrockSigningError::SignableRequest(
            "Amazon Bedrock signing requires an absolute URI with a host".to_owned(),
        ));
    }
    let (instructions, _) = sign(signable_request, &signing_params.into())
        .map_err(|error| {
            BedrockSigningError::Signing(
                agena_failure::diagnostic::format_error_chain_with_context(
                    "failed to sign the Amazon Bedrock request",
                    &error,
                ),
            )
        })?
        .into_parts();
    *request.headers_mut() = canonical_headers;
    instructions.apply_to_request_http1x(&mut request);
    let (parts, ()) = request.into_parts();
    Ok(parts.headers)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, UNIX_EPOCH};

    const ENDPOINT: &str = "https://bedrock-runtime.us-west-2.amazonaws.com";

    fn sign_at_fixed_time(
        path: &str,
        headers: &[(&str, &str)],
        session_token: Option<&str>,
    ) -> http::HeaderMap {
        let credentials = AwsCredentials::new(
            "AKIDEXAMPLE",
            "example-secret-key",
            session_token.map(str::to_owned),
            None,
            "test",
        );
        let headers: Vec<_> = headers
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect();
        signed_headers_at(
            "POST",
            &format!("{ENDPOINT}{path}"),
            b"{}",
            &headers,
            &credentials,
            "us-west-2",
            UNIX_EPOCH + Duration::from_secs(1_704_164_645),
        )
        .unwrap()
    }

    #[test]
    fn arn_model_path_is_double_encoded_in_the_canonical_uri() {
        let headers = sign_at_fixed_time(
            concat!(
                "/model/arn:aws:bedrock:us-west-2:123456789012:inference-profile%2F",
                "us.anthropic.claude-3-5-sonnet-20241022-v2:0/invoke-with-response-stream"
            ),
            &[("content-type", "application/json")],
            None,
        );
        // Independent HMAC-SHA256 vector with %3A for raw colons and %252F
        // for the already encoded ARN resource separator in the canonical URI.
        assert_eq!(headers["x-amz-date"], "20240102T030405Z");
        assert_eq!(
            headers["authorization"],
            concat!(
                "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20240102/us-west-2/bedrock/aws4_request, ",
                "SignedHeaders=content-type;host;x-amz-date, ",
                "Signature=ad21363dddbbd0b4d21c13332f7914614dac0ec22b23e066d72e76d389c5a980"
            )
        );
    }

    #[test]
    fn temporary_credentials_sign_the_real_session_token_and_replace_signer_headers() {
        let headers = sign_at_fixed_time(
            "/model/example/converse-stream",
            &[
                ("content-type", "application/json"),
                ("HOST", "wrong.host"),
                ("X-Amz-Date", "20000101T000000Z"),
                ("X-AMZ-SECURITY-Token", "wrong-token"),
                ("Authorization", "wrong-auth"),
            ],
            Some("example-session-token"),
        );
        assert_eq!(headers["x-amz-date"], "20240102T030405Z");
        assert_eq!(headers["x-amz-security-token"], "example-session-token");
        assert!(headers["x-amz-security-token"].is_sensitive());
        assert!(!headers.contains_key("host"));
        assert_eq!(
            headers["authorization"],
            concat!(
                "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20240102/us-west-2/bedrock/aws4_request, ",
                "SignedHeaders=content-type;host;x-amz-date;x-amz-security-token, ",
                "Signature=9956be53128fbebc94a93cf355d20e3458a851f9a3f65d2a7cf92ddf8cc02c19"
            )
        );
    }

    #[test]
    fn mixed_case_content_type_override_matches_the_signature_for_the_final_headers() {
        let path = "/model/example/invoke-with-response-stream";
        let overridden = sign_at_fixed_time(
            path,
            &[
                ("Content-Type", "application/octet-stream"),
                ("cOnTeNt-TyPe", "application/json"),
                (
                    "X-AMZ-SECURITY-TOKEN",
                    "caller-token-with-static-credentials",
                ),
            ],
            None,
        );
        let expected = sign_at_fixed_time(path, &[("content-type", "application/json")], None);
        assert_eq!(overridden.get_all("content-type").iter().count(), 1);
        assert_eq!(overridden["content-type"], "application/json");
        assert_eq!(overridden, expected);
    }

    #[test]
    fn signing_requires_a_host_in_the_uri() {
        let credentials = AwsCredentials::new("test-key", "test-secret", None, None, "test");
        let error = signed_headers_at(
            "POST",
            "/model/example/converse-stream",
            b"{}",
            &[("Host".into(), "caller.example".into())],
            &credentials,
            "us-west-2",
            UNIX_EPOCH,
        )
        .unwrap_err();
        assert!(matches!(
            error,
            BedrockSigningError::SignableRequest(detail) if detail.contains("absolute URI")
        ));
    }
}
