/// Runtime policy for deciding whether an already-measured prompt payload
/// should be compacted before provider execution.
#[derive(Debug, Clone)]
/// Governor enforcing context window limits.
pub struct ContextGovernor {
    policy: agena_domain::ContextPolicy,
}

impl ContextGovernor {
    /// Creates a `ContextGovernor` enforcing the given `ContextPolicy`.
    pub fn new(policy: agena_domain::ContextPolicy) -> Self {
        Self { policy }
    }

    /// Returns `true` if `payload_chars` exceeds either `max_prompt_chars` or the proactive threshold.
    pub fn prompt_exceeds_budget(&self, payload_chars: usize, max_prompt_chars: usize) -> bool {
        let proactive = self.policy.proactive_char_threshold(max_prompt_chars);
        payload_chars > max_prompt_chars || payload_chars > proactive
    }

    /// Returns the configured maximum prompt character limit.
    pub fn max_prompt_chars(&self) -> usize {
        self.policy.max_prompt_chars
    }
}
