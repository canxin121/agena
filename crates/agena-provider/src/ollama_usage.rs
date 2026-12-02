//! Ollama usage normalization.

use crate::{CompletionUsage, OllamaChatResponse};

/// Return usage only when Ollama reported at least one token counter.
pub fn ollama_usage_to_completion(response: &OllamaChatResponse) -> Option<CompletionUsage> {
    let cached = response.prompt_eval_cached_count.unwrap_or_default();
    let prompt_tokens = response.prompt_eval_count.unwrap_or(cached);
    let cache_read_tokens = cached.min(prompt_tokens);
    let output_tokens = response.eval_count.unwrap_or_default();
    (prompt_tokens > 0 || output_tokens > 0).then_some(CompletionUsage {
        requests: 1,
        input_tokens: prompt_tokens.saturating_sub(cache_read_tokens),
        output_tokens,
        cache_read_tokens,
        ..CompletionUsage::default()
    })
}
