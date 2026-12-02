use crate::{
    CredentialIssuer, OpenAiResponsesBackendConfig, ProviderCapabilityFamilyConfig,
    ProviderClientIdentityProfile,
};

/// Validate a nonempty User-Agent value after the caller trims it.
pub fn is_valid_user_agent(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|byte| matches!(byte, b'\t' | 0x20..=0x7e))
}

/// Presets for the route, with its default first. An empty slice means the
/// adapter does not accept client identity settings.
pub fn supported_client_identities_for_adapter(
    adapter_id: &str,
    issuer: Option<CredentialIssuer>,
    backend: Option<OpenAiResponsesBackendConfig>,
    capability_family: Option<ProviderCapabilityFamilyConfig>,
) -> &'static [ProviderClientIdentityProfile] {
    use ProviderClientIdentityProfile::{Agena, ClaudeCode, Codex, GeminiCli};

    match adapter_id.trim() {
        "openai_responses"
            if backend == Some(OpenAiResponsesBackendConfig::ChatgptCodex)
                || issuer == Some(CredentialIssuer::OpenaiChatgpt) =>
        {
            &[Codex]
        }
        "openai_chat_completions"
            if issuer == Some(CredentialIssuer::GoogleAdc)
                || capability_family == Some(ProviderCapabilityFamilyConfig::Gemini) =>
        {
            &[Agena, Codex, GeminiCli]
        }
        "openai_responses" | "openai_chat_completions" => &[Agena, Codex],
        "anthropic" => &[Agena, ClaudeCode],
        "gemini" => &[Agena, GeminiCli],
        "gemini_interactions" => &[Agena],
        _ => &[],
    }
}
