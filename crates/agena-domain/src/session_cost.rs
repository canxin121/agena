use serde::{Deserialize, Serialize};

use crate::{UsageBillableUnitTotal, format_usage_count};

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
/// Cost and token breakdown per model.
pub struct ModelCostBreakdown {
    pub provider_id: String,
    pub model_id: String,
    pub requests: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub reasoning_tokens: u64,
    pub cache_write_tokens: u64,
    pub cache_write_5m_tokens: u64,
    pub cache_write_1h_tokens: u64,
    pub cache_read_tokens: u64,
    pub tool_use_tokens: u64,
    pub other_tokens: u64,
    pub total_cost_usd: f64,
    pub recorded_cost_usd: f64,
    pub estimated_cost_usd: f64,
    pub unpriced_requests: u64,
    pub billable_units: Vec<UsageBillableUnitTotal>,
    /// Prompt tokens that could come from a cache: fresh input plus write/read.
    pub cache_input_tokens: u64,
    /// Share of `cache_input_tokens` served from cache (0.0–1.0).
    pub cache_hit_rate: f64,
    /// Sum of every token category above.
    pub total_tokens: u64,
}

impl ModelCostBreakdown {
    /// Recompute the reporting fields from the token counts. Aggregators call
    /// this once after folding so the serialized document and these accessors
    /// can never disagree.
    pub fn refresh_derived_totals(&mut self) {
        self.cache_input_tokens = self
            .input_tokens
            .saturating_add(self.cache_write_tokens)
            .saturating_add(self.cache_read_tokens);
        self.total_tokens = self
            .input_tokens
            .saturating_add(self.output_tokens)
            .saturating_add(self.reasoning_tokens)
            .saturating_add(self.cache_write_tokens)
            .saturating_add(self.cache_read_tokens)
            .saturating_add(self.other_tokens);
        self.cache_hit_rate = ratio(self.cache_read_tokens, self.cache_input_tokens);
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
/// Aggregated cost summary for a session.
pub struct SessionCostSummary {
    pub requests: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub reasoning_tokens: u64,
    pub cache_write_tokens: u64,
    pub cache_write_5m_tokens: u64,
    pub cache_write_1h_tokens: u64,
    pub cache_read_tokens: u64,
    pub tool_use_tokens: u64,
    pub other_tokens: u64,
    pub total_cost_usd: f64,
    pub recorded_cost_usd: f64,
    pub estimated_cost_usd: f64,
    pub unpriced_requests: u64,
    pub billable_units: Vec<UsageBillableUnitTotal>,
    pub by_model: Vec<ModelCostBreakdown>,
    /// Cumulative native-session price, in the Agent's own reported unit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_agent_cost: Option<crate::ExternalAgentCost>,
    /// Prompt tokens that could come from a cache: fresh input plus write/read.
    pub cache_input_tokens: u64,
    /// Share of `cache_input_tokens` served from cache (0.0–1.0).
    pub cache_hit_rate: f64,
    /// Sum of every token category above.
    pub total_tokens: u64,
}

impl SessionCostSummary {
    /// Recompute the reporting fields from the token counts.
    pub fn refresh_derived_totals(&mut self) {
        self.cache_input_tokens = self
            .input_tokens
            .saturating_add(self.cache_write_tokens)
            .saturating_add(self.cache_read_tokens);
        self.total_tokens = self
            .input_tokens
            .saturating_add(self.output_tokens)
            .saturating_add(self.reasoning_tokens)
            .saturating_add(self.cache_write_tokens)
            .saturating_add(self.cache_read_tokens)
            .saturating_add(self.other_tokens);
        self.cache_hit_rate = ratio(self.cache_read_tokens, self.cache_input_tokens);
    }

    /// Returns `true` when no requests or external agent costs have been recorded.
    pub fn is_empty(&self) -> bool {
        self.requests == 0 && self.external_agent_cost.is_none()
    }

    /// Formats a compact single-line human summary of tokens, cache hit rate, and cost.
    pub fn one_line(&self) -> String {
        if self.requests == 0 {
            return match &self.external_agent_cost {
                Some(cost) => format!("{} {} reported by Agent", cost.amount, cost.currency),
                None => "no usage recorded yet".into(),
            };
        }
        let cache_tokens = self
            .cache_write_tokens
            .saturating_add(self.cache_read_tokens);
        format!(
            "{} in{} + {} out{}{} = {} tokens{} · ${:.4} over {} request{}",
            format_usage_count(self.input_tokens),
            if cache_tokens > 0 {
                format!(" + {} cache", format_usage_count(cache_tokens))
            } else {
                String::new()
            },
            format_usage_count(self.output_tokens),
            if self.reasoning_tokens > 0 {
                format!(" + {} reasoning", format_usage_count(self.reasoning_tokens))
            } else {
                String::new()
            },
            if self.other_tokens > 0 {
                format!(" + {} other", format_usage_count(self.other_tokens))
            } else {
                String::new()
            },
            format_usage_count(self.total_tokens),
            if self.cache_input_tokens > 0 {
                format!(" · {:.1}% cache hit", self.cache_hit_rate * 100.0)
            } else {
                String::new()
            },
            self.total_cost_usd,
            format_usage_count(self.requests),
            if self.requests == 1 { "" } else { "s" },
        )
    }
}

fn ratio(numerator: u64, denominator: u64) -> f64 {
    if denominator == 0 {
        0.0
    } else {
        numerator as f64 / denominator as f64
    }
}
