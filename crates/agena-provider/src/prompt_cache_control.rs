use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
/// Cache-control directive for a prompt block.
pub struct PromptCacheControl {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl: Option<String>,
}

impl PromptCacheControl {
    /// Creates an `"ephemeral"` prompt cache-control directive.
    pub fn ephemeral() -> Self {
        Self {
            kind: "ephemeral".to_owned(),
            ttl: None,
        }
    }

    /// Creates an `"ephemeral"` prompt cache-control directive with an explicit TTL (e.g. `"5m"`, `"1h"`).
    pub fn ephemeral_with_ttl(ttl: impl Into<String>) -> Self {
        Self {
            kind: "ephemeral".to_owned(),
            ttl: Some(ttl.into()),
        }
    }

    /// Creates an `"ephemeral"` prompt cache-control directive with a 1-hour TTL.
    pub fn ephemeral_1h() -> Self {
        Self::ephemeral_with_ttl("1h")
    }
}

const COPILOT_STABLE_ANCHOR_STRIDE: usize = 16;

/// Selects up to two leading system-block indices plus a pinned stride-aligned
/// historical anchor and the trailing non-system message index as prompt-cache
/// breakpoints.
pub fn select_cache_target_indices(system_flags: &[bool]) -> Vec<usize> {
    let mut targets = system_flags
        .iter()
        .enumerate()
        .filter_map(|(index, is_system)| is_system.then_some(index))
        .take(2)
        .collect::<Vec<_>>();

    let non_system = system_flags
        .iter()
        .enumerate()
        .filter_map(|(index, is_system)| (!is_system).then_some(index))
        .collect::<Vec<_>>();

    match non_system.as_slice() {
        [] => {}
        [only] => {
            if !targets.contains(only) {
                targets.push(*only);
            }
        }
        [first, .., last] => {
            let prefix = &non_system[..non_system.len() - 1];
            let stable = prefix
                .iter()
                .enumerate()
                .rev()
                .find_map(|(ordinal, &index)| {
                    let pos = ordinal + 1;
                    (pos % COPILOT_STABLE_ANCHOR_STRIDE == 0).then_some(index)
                })
                .unwrap_or(*first);
            if !targets.contains(&stable) {
                targets.push(stable);
            }
            if !targets.contains(last) {
                targets.push(*last);
            }
        }
    }

    targets
}

#[cfg(test)]
mod tests {
    use super::PromptCacheControl;
    use serde_json::json;

    #[test]
    fn prompt_cache_control_serializes_optional_ttl() {
        assert_eq!(
            serde_json::to_value(PromptCacheControl::ephemeral()).unwrap(),
            json!({"type": "ephemeral"})
        );
        assert_eq!(
            serde_json::to_value(PromptCacheControl::ephemeral_1h()).unwrap(),
            json!({"type": "ephemeral", "ttl": "1h"})
        );
        assert_eq!(
            serde_json::to_value(PromptCacheControl::ephemeral_with_ttl("5m")).unwrap(),
            json!({"type": "ephemeral", "ttl": "5m"})
        );
        let decoded: PromptCacheControl =
            serde_json::from_value(json!({"type": "ephemeral"})).unwrap();
        assert_eq!(decoded, PromptCacheControl::ephemeral());
        assert_eq!(decoded.ttl, None);
    }

    #[test]
    fn select_cache_target_indices_pins_stable_stride_anchor_and_tail() {
        use super::select_cache_target_indices;

        // 1 system + 6 non-system messages: pins system(0), first non-system(1), and tail(6).
        let short = vec![true, false, false, false, false, false, false];
        assert_eq!(select_cache_target_indices(&short), vec![0, 1, 6]);

        // 1 system + 20 non-system messages (indices 1..=20):
        // stride-16 anchor is ordinal 15 (pos 16 -> index 16), plus tail(20).
        let mut long = vec![true];
        long.extend(std::iter::repeat_n(false, 20));
        assert_eq!(select_cache_target_indices(&long), vec![0, 16, 20]);

        // Growing to 25 non-system messages keeps the stride-16 anchor pinned at index 16.
        long.extend(std::iter::repeat_n(false, 5));
        assert_eq!(select_cache_target_indices(&long), vec![0, 16, 25]);
    }
}
