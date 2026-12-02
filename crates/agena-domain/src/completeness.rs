//! Serializable metadata for a result that retains only part of its source.

use serde::{Deserialize, Serialize};

/// The unit in which source and retained sizes are measured.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TruncationUnit {
    Bytes,
    /// Unicode scalar values.
    Scalars,
    Lines,
    Records,
}

/// Which portion of the source was retained.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TruncationStrategy {
    Prefix,
    Suffix,
    HeadTail,
}

/// Counts in [`Self::unit`] describing an incomplete result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct TruncationInfo {
    pub unit: TruncationUnit,
    pub strategy: TruncationStrategy,
    /// Size of the complete source.
    pub original: usize,
    /// Size of the retained source, excluding any added marker.
    pub retained: usize,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncation_info_round_trips_with_snake_case_names() {
        let info = TruncationInfo {
            unit: TruncationUnit::Bytes,
            strategy: TruncationStrategy::HeadTail,
            original: 240,
            retained: 90,
        };
        let json = serde_json::json!({
            "unit": "bytes",
            "strategy": "head_tail",
            "original": 240,
            "retained": 90,
        });
        assert_eq!(serde_json::to_value(info).unwrap(), json);
        assert_eq!(
            serde_json::from_value::<TruncationInfo>(json).unwrap(),
            info
        );
    }
}
