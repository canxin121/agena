//! Per-model rejected-media fingerprint memory and automatic outbound omission.
//!
//! If persisted conversation history contains an image/video/audio attachment that
//! a provider rejects with a 400 media-parameter error, every subsequent turn
//! would otherwise fail identically. This module remembers rejected attachment
//! fingerprints per `provider/model` in-process and replaces only the outbound
//! request copy with an explanatory text placeholder, never mutating history.

use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock};

use agena_provider::{
    CompletionInputAttachment, CompletionInputAttachmentSource, CompletionInputPart,
    CompletionRequest, ProviderErrorKind,
};
use crate::ProviderError;
use sha2::{Digest, Sha256};

pub(crate) const MAX_MEDIA_REJECTION_RETRIES: usize = 2;
const MAX_MODELS_TRACKED: usize = 64;
const MAX_FINGERPRINTS_PER_MODEL: usize = 256;

static REJECTED_MEDIA_REGISTRY: OnceLock<Mutex<HashMap<String, HashSet<String>>>> = OnceLock::new();

fn registry() -> &'static Mutex<HashMap<String, HashSet<String>>> {
    REJECTED_MEDIA_REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(crate) fn attachment_fingerprint(attachment: &CompletionInputAttachment) -> String {
    if let Some(sha256) = attachment
        .sha256
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        return format!("{}:sha256:{}", attachment.mime, sha256.trim());
    }
    let mut hasher = Sha256::new();
    hasher.update(attachment.mime.as_bytes());
    hasher.update(b":");
    match &attachment.source {
        CompletionInputAttachmentSource::Url { url } => {
            hasher.update(b"url:");
            hasher.update(url.as_bytes());
        }
        CompletionInputAttachmentSource::DataUrl { url } => {
            hasher.update(b"data_url:");
            hasher.update(url.as_bytes());
        }
        CompletionInputAttachmentSource::Base64 { data } => {
            hasher.update(b"base64:");
            hasher.update(data.as_bytes());
        }
        CompletionInputAttachmentSource::ProviderData { route, data } => {
            hasher.update(b"provider:");
            hasher.update(route.as_bytes());
            hasher.update(b":");
            hasher.update(data.as_bytes());
        }
        CompletionInputAttachmentSource::FileId { id } => {
            hasher.update(b"file_id:");
            hasher.update(id.as_bytes());
        }
        CompletionInputAttachmentSource::LocalPath { path } => {
            hasher.update(b"local:");
            hasher.update(path.as_bytes());
        }
        CompletionInputAttachmentSource::Unavailable { reason } => {
            hasher.update(b"unavailable:");
            hasher.update(reason.as_bytes());
        }
    }
    {
        let digest = hasher.finalize();
        let mut hex = String::with_capacity(digest.len() * 2);
        for byte in digest {
            use std::fmt::Write;
            let _ = write!(&mut hex, "{byte:02x}");
        }
        format!("{}:h:{hex}", attachment.mime)
    }
}

pub(crate) fn is_media_rejection_error(error: &ProviderError) -> bool {
    if !matches!(
        error.provider_error_kind(),
        Some(ProviderErrorKind::InvalidRequest)
    ) {
        return false;
    }
    let lower = error.to_string().to_ascii_lowercase();
    let mentions_media = lower.contains("image")
        || lower.contains("video")
        || lower.contains("audio")
        || lower.contains("media")
        || lower.contains("multimodal")
        || lower.contains("2013");
    let mentions_rejection = lower.contains("invalid")
        || lower.contains("unsupported")
        || lower.contains("could not process")
        || lower.contains("unable to decode")
        || lower.contains("corrupt")
        || lower.contains("too large")
        || lower.contains("format")
        || lower.contains("bad request")
        || lower.contains("400");
    mentions_media && mentions_rejection
}

fn remember_rejected(model_key: &str, fingerprint: String) {
    let mut guard = registry().lock().unwrap_or_else(|p| p.into_inner());
    if !guard.contains_key(model_key) && guard.len() >= MAX_MODELS_TRACKED {
        if let Some(evict) = guard.keys().next().cloned() {
            guard.remove(&evict);
        }
    }
    let set = guard.entry(model_key.to_owned()).or_default();
    if set.len() >= MAX_FINGERPRINTS_PER_MODEL {
        set.clear();
    }
    set.insert(fingerprint);
}

fn is_remembered(model_key: &str, fingerprint: &str) -> bool {
    let guard = registry().lock().unwrap_or_else(|p| p.into_inner());
    guard
        .get(model_key)
        .is_some_and(|set| set.contains(fingerprint))
}

fn omitted_placeholder(attachment: &CompletionInputAttachment, reason: &str) -> CompletionInputPart {
    let label = attachment
        .filename
        .as_deref()
        .or(attachment.title.as_deref())
        .unwrap_or(&attachment.mime);
    CompletionInputPart::Text {
        text: format!("[Media attachment `{label}` ({}) omitted: {reason}]", attachment.mime),
    }
}

/// Proactively replaces attachments previously rejected by `model_key` in the
/// outbound request copy.
pub(crate) fn sanitize_remembered_media(model_key: &str, request: &mut CompletionRequest) -> usize {
    let mut replaced = 0usize;
    for turn in &mut request.turns {
        for part in &mut turn.parts {
            let replacement = match part {
                CompletionInputPart::Attachment { attachment } => {
                    let fp = attachment_fingerprint(attachment);
                    is_remembered(model_key, &fp).then(|| {
                        omitted_placeholder(attachment, "previously rejected by this model")
                    })
                }
                _ => None,
            };
            if let Some(placeholder) = replacement {
                *part = placeholder;
                replaced += 1;
            }
        }
    }
    replaced
}

/// Omits the newest remaining media attachment from `request`, remembers its
/// fingerprint for `model_key`, and returns the omitted fingerprint if one was found.
pub(crate) fn omit_newest_media(model_key: &str, request: &mut CompletionRequest) -> Option<String> {
    for turn in request.turns.iter_mut().rev() {
        for part in turn.parts.iter_mut().rev() {
            if let CompletionInputPart::Attachment { attachment } = part {
                let fp = attachment_fingerprint(attachment);
                let placeholder =
                    omitted_placeholder(attachment, "provider rejected this media attachment");
                *part = placeholder;
                remember_rejected(model_key, fp.clone());
                return Some(fp);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use agena_domain::Role;
    use agena_provider::{CompletionInputAttachmentKind, CompletionInputRun};

    fn sample_request_with_images(count: usize) -> CompletionRequest {
        let mut req: CompletionRequest = serde_json::from_value(serde_json::json!({"model": "test-model", "messages": []})).unwrap();
        let mut parts = Vec::new();
        for i in 0..count {
            parts.push(CompletionInputPart::Attachment {
                attachment: CompletionInputAttachment {
                    kind: CompletionInputAttachmentKind::Image,
                    mime: "image/png".into(),
                    source: CompletionInputAttachmentSource::Base64 {
                        data: format!("img-payload-{i}"),
                    },
                    filename: Some(format!("pic-{i}.png")),
                    title: None,
                    size_bytes: None,
                    sha256: None,
                    width: None,
                    height: None,
                    duration_ms: None,
                    page_count: None,
                },
            });
        }
        req.turns.push(CompletionInputRun {
            role: Role::User,
            parts,
            provider_state: Default::default(),
        });
        req
    }

    #[test]
    fn omits_newest_media_and_remembers_for_future_requests() {
        let key = "test-provider/media-retry-unit-model";
        let mut req = sample_request_with_images(2);
        let omitted = omit_newest_media(key, &mut req);
        assert!(omitted.is_some());
        // First image still intact, second replaced with placeholder
        assert!(matches!(
            req.turns[0].parts[0],
            CompletionInputPart::Attachment { .. }
        ));
        assert!(matches!(
            req.turns[0].parts[1],
            CompletionInputPart::Text { .. }
        ));

        // A fresh request with the same images proactively strips the remembered one
        let mut next = sample_request_with_images(2);
        let replaced = sanitize_remembered_media(key, &mut next);
        assert_eq!(replaced, 1);
        assert!(matches!(
            next.turns[0].parts[0],
            CompletionInputPart::Attachment { .. }
        ));
        assert!(matches!(
            next.turns[0].parts[1],
            CompletionInputPart::Text { .. }
        ));
    }

    #[test]
    fn detects_media_rejection_errors_conservatively() {
        let media_err = ProviderError::classified(
            "p",
            ProviderErrorKind::InvalidRequest,
            "400 invalid image format in request",
            false,
        );
        assert!(is_media_rejection_error(&media_err));

        let non_media_err = ProviderError::classified(
            "p",
            ProviderErrorKind::InvalidRequest,
            "400 unknown parameter temperature_foo",
            false,
        );
        assert!(!is_media_rejection_error(&non_media_err));
    }
}
