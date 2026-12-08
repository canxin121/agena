use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
/// Cache-control directive for a prompt block.
pub struct PromptCacheControl {
    #[serde(rename = "type")]
    kind: String,
}

impl PromptCacheControl {
    /// Creates an `"ephemeral"` prompt cache-control directive.
    pub fn ephemeral() -> Self {
        Self {
            kind: "ephemeral".to_owned(),
        }
    }
}

/// Selects up to two leading system-block indices and up to two trailing
/// non-system message indices as prompt-cache breakpoints.
pub fn select_cache_target_indices(system_flags: &[bool]) -> Vec<usize> {
    let mut targets = system_flags
        .iter()
        .enumerate()
        .filter_map(|(index, is_system)| is_system.then_some(index))
        .take(2)
        .collect::<Vec<_>>();

    let mut tail = system_flags
        .iter()
        .enumerate()
        .filter_map(|(index, is_system)| (!is_system).then_some(index))
        .collect::<Vec<_>>();
    let keep = tail.len().saturating_sub(2);
    tail.drain(..keep);

    for index in tail {
        if !targets.contains(&index) {
            targets.push(index);
        }
    }

    targets
}
