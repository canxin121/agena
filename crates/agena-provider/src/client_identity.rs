/// Validate a nonempty User-Agent value after the caller trims it.
pub fn is_valid_user_agent(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|byte| matches!(byte, b'\t' | 0x20..=0x7e))
}

/// Whether an adapter accepts a configured User-Agent.
pub fn adapter_supports_user_agent(adapter_id: &str) -> bool {
    matches!(
        adapter_id.trim(),
        "openai_responses"
            | "openai_chat_completions"
            | "anthropic"
            | "gemini"
            | "gemini_interactions"
    )
}
