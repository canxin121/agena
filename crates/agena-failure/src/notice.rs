//! Encoding and decoding of structured `Failure` records inside notice text.

use crate::Failure;

/// Prefix of a stored notice carrying a structured execution failure.
pub const FAILURE_NOTICE_PREFIX: &str = "\u{1f}agena.failure:";

/// Encodes a `Failure` into a prefixed JSON string suitable for storage in a
/// notice part.
pub fn failure_notice_text(failure: &Failure) -> serde_json::Result<String> {
    Ok(format!(
        "{FAILURE_NOTICE_PREFIX}{}",
        serde_json::to_string(failure)?
    ))
}

/// Decodes a prefixed failure notice back into a `Failure`.
///
/// Returns `None` for ordinary notices that do not start with
/// `FAILURE_NOTICE_PREFIX`. Returns `Some(Err(_))` when the prefix is present
/// but the JSON payload is malformed, allowing callers to report or recover
/// from corrupted failure data.
pub fn decode_failure_notice(text: &str) -> Option<serde_json::Result<Failure>> {
    let payload = text.strip_prefix(FAILURE_NOTICE_PREFIX)?;
    Some(serde_json::from_str(payload))
}
