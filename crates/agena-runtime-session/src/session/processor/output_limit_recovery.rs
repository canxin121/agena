//! Recovery guidance when a model response is cut off by `max_tokens` (`FinishReason::MaxTokens`).
//!
//! Distinguishes normal text/reasoning truncation (keep output and ask the model
//! to continue from where it stopped) from mid-tool-call truncation (ask the
//! model to retry with smaller, incremental steps).

pub(crate) const MAX_OUTPUT_LIMIT_CONTINUATIONS: usize = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OutputLimitDecision {
    /// Continue with a concise nudge injected as a turn notice.
    Continue(&'static str),
    /// Retry budget exhausted; let the turn fail visibly.
    Exhausted,
}

const CONTINUE_TEXT_PROMPT: &str = "Your previous response was cut off at the output token limit. Continue directly from where you stopped without repeating what you already wrote.";

const RETRY_TRUNCATED_TOOL_PROMPT: &str = "Your previous response was cut off at the output token limit while generating a tool call. Split the operation into smaller steps or smaller file edits and retry.";

/// Decide how to recover from a `FinishReason::MaxTokens` round.
///
/// `attempts_so_far` is the number of output-limit continuations already made
/// in the current turn (0 on the first truncation).
pub(crate) fn decide_output_limit_recovery(
    attempts_so_far: usize,
    truncated_tool_call: bool,
) -> OutputLimitDecision {
    if attempts_so_far >= MAX_OUTPUT_LIMIT_CONTINUATIONS {
        return OutputLimitDecision::Exhausted;
    }
    if truncated_tool_call {
        OutputLimitDecision::Continue(RETRY_TRUNCATED_TOOL_PROMPT)
    } else {
        OutputLimitDecision::Continue(CONTINUE_TEXT_PROMPT)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distinguishes_text_and_tool_truncation_within_budget() {
        let OutputLimitDecision::Continue(text_hint) = decide_output_limit_recovery(0, false)
        else {
            panic!("expected continuation");
        };
        assert!(text_hint.contains("Continue directly"));

        let OutputLimitDecision::Continue(tool_hint) = decide_output_limit_recovery(1, true)
        else {
            panic!("expected tool retry hint");
        };
        assert!(tool_hint.contains("smaller"));

        assert_eq!(
            decide_output_limit_recovery(MAX_OUTPUT_LIMIT_CONTINUATIONS, false),
            OutputLimitDecision::Exhausted
        );
    }
}
