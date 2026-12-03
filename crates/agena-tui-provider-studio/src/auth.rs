use std::time::Duration;

use agena_provider::draft::ProviderConfigDraft;
use agena_provider::{AuthMethodDescriptor, CredentialId, CredentialSummary, PublicAuthFlowStep};

/// Empty protocol lists use the standard adapters defined by supports_protocol.
pub fn compatible_adapters(method: &AuthMethodDescriptor) -> Vec<String> {
    const STANDARD_ADAPTERS: &[&str] = &[
        "openai_responses",
        "openai_chat_completions",
        "anthropic",
        "gemini",
        "gemini_interactions",
        "ollama",
    ];

    let mut adapters = Vec::new();
    for id in STANDARD_ADAPTERS
        .iter()
        .copied()
        .chain(method.compatible_protocols.iter().map(String::as_str))
    {
        if method.supports_protocol(id) && !adapters.iter().any(|adapter| adapter == id) {
            adapters.push(id.to_owned());
        }
    }
    adapters
}

/// The device instructions remain visible if the next response is Pending.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceAuthorization {
    pub verification_uri: String,
    pub verification_uri_complete: Option<String>,
    pub user_code: String,
}

#[derive(Debug, Clone, Default)]
pub struct AuthFlowProgress {
    pub step: Option<PublicAuthFlowStep>,
    pub device: Option<DeviceAuthorization>,
    pub poll_interval: Option<Duration>,
}

impl AuthFlowProgress {
    pub fn advance(&mut self, step: PublicAuthFlowStep) {
        self.poll_interval = match &step {
            PublicAuthFlowStep::ShowDeviceCode {
                verification_uri,
                verification_uri_complete,
                user_code,
                interval_secs,
                ..
            } => {
                self.device = Some(DeviceAuthorization {
                    verification_uri: verification_uri.clone(),
                    verification_uri_complete: verification_uri_complete.clone(),
                    user_code: user_code.clone(),
                });
                Some(Duration::from_secs((*interval_secs).max(1)))
            }
            PublicAuthFlowStep::Pending { interval_secs, .. } => Some(
                interval_secs
                    .map(|seconds| Duration::from_secs(seconds.max(1)))
                    .or(self.poll_interval)
                    .unwrap_or(Duration::from_secs(5)),
            ),
            _ => {
                self.device = None;
                None
            }
        };
        self.step = Some(step);
    }
}

pub fn attach_credential(
    draft: &mut ProviderConfigDraft,
    credential_id: CredentialId,
    summary: CredentialSummary,
) {
    draft.auth.credential_id = Some(credential_id);
    draft.auth.credential_summary = Some(summary);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pending_steps_preserve_device_instructions_and_poll_interval() {
        let mut progress = AuthFlowProgress::default();
        progress.advance(PublicAuthFlowStep::ShowDeviceCode {
            verification_uri: "https://issuer.example/verify".to_owned(),
            verification_uri_complete: Some("https://issuer.example/verify?code=AB12".to_owned()),
            user_code: "AB12".to_owned(),
            interval_secs: 3,
            expires_in_secs: 60,
        });
        let device = progress.device.clone();
        progress.advance(PublicAuthFlowStep::Pending {
            interval_secs: None,
            message: None,
        });
        assert_eq!(progress.device, device);
        assert_eq!(progress.poll_interval, Some(Duration::from_secs(3)));

        progress.advance(PublicAuthFlowStep::Pending {
            interval_secs: Some(7),
            message: None,
        });
        assert_eq!(progress.device, device);
        assert_eq!(progress.poll_interval, Some(Duration::from_secs(7)));

        progress.advance(PublicAuthFlowStep::Failed {
            message: "Expired".to_owned(),
            retryable: false,
        });
        assert!(progress.device.is_none());
        assert!(progress.poll_interval.is_none());
    }
}
