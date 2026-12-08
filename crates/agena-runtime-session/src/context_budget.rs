/// Conservative prompt-size threshold used when a model does not expose a
/// usable context-window limit. This contains no session/message state and is
/// therefore Runtime-owned.
pub fn estimate_prompt_budget_threshold_tokens(
    context_window_tokens: Option<u32>,
    max_output_tokens: Option<u32>,
) -> u64 {
    let policy = agena_domain::ContextPolicy::default();
    let minimum_prompt_chars =
        crate::APPROX_CHARS_PER_TOKEN * crate::MIN_PROMPT_BUDGET_TOKENS as usize;
    let max_prompt_chars =
        crate::prompt_token_budget(context_window_tokens, None, max_output_tokens)
            .map(|tokens| tokens as usize * crate::APPROX_CHARS_PER_TOKEN)
            .unwrap_or(policy.max_prompt_chars)
            .max(minimum_prompt_chars);
    crate::estimate_prompt_tokens_from_chars(policy.proactive_char_threshold(max_prompt_chars))
}

/// Estimates the token reserve kept free for model output and compaction headroom.
pub fn estimate_auto_compaction_reserve_tokens(
    context_window_tokens: Option<u32>,
    max_input_tokens: Option<u32>,
    max_output_tokens: Option<u32>,
    configured_reserved_tokens: Option<u32>,
) -> Option<u32> {
    let context_window_tokens = context_window_tokens.filter(|value| *value > 0)?;
    let limit = estimate_auto_compaction_limit_tokens(
        Some(context_window_tokens),
        max_input_tokens,
        max_output_tokens,
        configured_reserved_tokens,
    )?;
    Some(context_window_tokens.saturating_sub(limit.min(u32::MAX as u64) as u32))
}

/// Estimates the usable input token budget for a session given model window and output limits.
pub fn estimate_session_context_usable_tokens(
    context_window_tokens: Option<u32>,
    max_input_tokens: Option<u32>,
    max_output_tokens: Option<u32>,
    reserved_tokens: Option<u32>,
) -> Option<u64> {
    let base_tokens =
        crate::prompt_token_budget(context_window_tokens, max_input_tokens, max_output_tokens)?;
    Some(base_tokens.saturating_sub(reserved_tokens.unwrap_or_default()) as u64)
}

/// Estimates the token threshold at which automatic compaction triggers using default policy settings.
pub fn estimate_auto_compaction_limit_tokens(
    context_window_tokens: Option<u32>,
    max_input_tokens: Option<u32>,
    max_output_tokens: Option<u32>,
    configured_reserved_tokens: Option<u32>,
) -> Option<u64> {
    estimate_auto_compaction_limit_tokens_for_policy(
        context_window_tokens,
        max_input_tokens,
        max_output_tokens,
        agena_domain::ResolvedAutoCompactionPolicy {
            enabled: true,
            threshold_percent: None,
            threshold_tokens: None,
            reserved_tokens: configured_reserved_tokens,
        },
    )
}

/// Estimates the automatic compaction token limit using an explicit `CompactionPolicy`.
pub fn estimate_auto_compaction_limit_tokens_for_policy(
    context_window_tokens: Option<u32>,
    max_input_tokens: Option<u32>,
    max_output_tokens: Option<u32>,
    policy: agena_domain::ResolvedAutoCompactionPolicy,
) -> Option<u64> {
    let hard_limit = estimate_session_context_usable_tokens(
        context_window_tokens,
        max_input_tokens,
        max_output_tokens,
        None,
    )?;
    let headroom = policy.reserved_tokens.map(u64::from).unwrap_or_else(|| {
        let proportional = context_window_tokens
            .filter(|tokens| *tokens > 0)
            .map(|tokens| u64::from(tokens) * 5 / 100)
            .unwrap_or(hard_limit * 5 / 100);
        proportional.clamp(4_096, 20_000).min(hard_limit / 8)
    });
    let safe_limit = hard_limit.saturating_sub(headroom).max(512.min(hard_limit));
    let mut target = safe_limit;
    if let Some(percent) = policy
        .threshold_percent
        .filter(|pct| (1..=100).contains(pct))
    {
        let percent_limit = hard_limit.saturating_mul(u64::from(percent)) / 100;
        target = target.min(percent_limit);
    }
    if let Some(tokens) = policy.threshold_tokens.filter(|tokens| *tokens > 0) {
        target = target.min(u64::from(tokens));
    }
    Some(target.max(512.min(hard_limit)))
}

#[cfg(test)]
mod tests {
    use super::estimate_auto_compaction_limit_tokens_for_policy;
    use agena_domain::ResolvedAutoCompactionPolicy;

    #[test]
    fn percentage_threshold_scales_with_usable_input_budget() {
        // 200k context with 20k output => 180k usable input budget.
        // 70% of 180k = 126k.
        let limit = estimate_auto_compaction_limit_tokens_for_policy(
            Some(200_000),
            None,
            Some(20_000),
            ResolvedAutoCompactionPolicy {
                enabled: true,
                threshold_percent: Some(70),
                threshold_tokens: None,
                reserved_tokens: None,
            },
        );
        assert_eq!(limit, Some(126_000));
    }

    #[test]
    fn token_and_percent_thresholds_take_stricter_limit_capped_by_safe_ceiling() {
        // 1M context with 64k output => 936k usable input; default headroom = 20k => safe ceiling = 916k.
        let limit = estimate_auto_compaction_limit_tokens_for_policy(
            Some(1_000_000),
            None,
            Some(64_000),
            ResolvedAutoCompactionPolicy {
                enabled: true,
                threshold_percent: Some(50),
                threshold_tokens: Some(200_000),
                reserved_tokens: None,
            },
        );
        assert_eq!(limit, Some(200_000));

        // 100% still respects the safety headroom ceiling.
        let capped = estimate_auto_compaction_limit_tokens_for_policy(
            Some(1_000_000),
            None,
            Some(64_000),
            ResolvedAutoCompactionPolicy {
                enabled: true,
                threshold_percent: Some(100),
                threshold_tokens: Some(999_999),
                reserved_tokens: None,
            },
        );
        assert_eq!(capped, Some(916_000));
    }
}
