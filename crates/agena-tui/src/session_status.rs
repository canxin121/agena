//! Display-only session-status projection.
//!
//! Runtime and Application provide scalar token usage. This module owns the
//! terminal-facing context percentage, compact labels, and summary ordering;
//! it deliberately has no session, API, or Runtime dependency.

use agena_domain::format_usage_count;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Status of token usage in a session.
pub enum TokenUsageStatus {
    PercentUsed(u64),
    UsedTokens(u64),
}

impl TokenUsageStatus {
    /// Formats this token usage status into a compact display label.
    pub fn label(self) -> String {
        match self {
            Self::PercentUsed(percent_used) => format_token_progress_label(percent_used),
            Self::UsedTokens(tokens) => format!("{} used", format_usage_count(tokens)),
        }
    }
}

/// Projects raw usage scalars into the display status shown in the terminal.
pub fn token_usage_status(
    current_tokens: u64,
    input_limit_tokens: Option<u64>,
) -> TokenUsageStatus {
    input_limit_tokens
        .filter(|limit| *limit > 0)
        .map(|limit| {
            TokenUsageStatus::PercentUsed(context_usage_percent_used(current_tokens, limit))
        })
        .unwrap_or(TokenUsageStatus::UsedTokens(current_tokens))
}

/// Orders compact session status values for the terminal summary line.
pub fn session_summary_status_parts(
    model_part: Option<String>,
    agent: Option<String>,
    token_usage: Option<TokenUsageStatus>,
) -> Vec<String> {
    let mut parts = Vec::new();
    if let Some(agent) = agent
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
    {
        parts.push(agent);
    }
    if let Some(model_part) = model_part
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
    {
        parts.push(model_part);
    }
    if let Some(token_usage) = token_usage {
        parts.push(token_usage.label());
    }
    parts
}

/// Formats a percentage value (capped at 100%) as a token usage label.
pub fn format_token_progress_label(percent_used: u64) -> String {
    format!("{}%", percent_used.min(100))
}

fn context_usage_percent_used(current_tokens: u64, input_limit_tokens: u64) -> u64 {
    (((current_tokens as f64 / input_limit_tokens as f64) * 100.0)
        .clamp(0.0, 100.0)
        .round()) as u64
}
