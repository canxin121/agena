//! Gemini generate-content response wire records.

use serde::Deserialize;
use serde_json::Value;

use crate::{GeminiContent, GeminiUsageMetadata};

#[derive(Debug, Deserialize)]
/// Wire shape of a Gemini generate response.
pub struct GeminiGenerateResponse {
    #[serde(
        default,
        deserialize_with = "crate::gemini_content_wire::deserialize_null_default"
    )]
    pub candidates: Vec<GeminiCandidate>,
    #[serde(default, rename = "usageMetadata")]
    pub usage_metadata: Option<GeminiUsageMetadata>,
    #[serde(default, rename = "promptFeedback")]
    pub prompt_feedback: Option<GeminiPromptFeedback>,
}

#[derive(Debug, Deserialize)]
/// Wire shape of a Gemini response candidate.
pub struct GeminiCandidate {
    #[serde(default)]
    pub content: Option<GeminiContent>,
    #[serde(default, rename = "finishReason")]
    pub finish_reason: Option<String>,
    #[serde(default, rename = "safetyRatings")]
    pub safety_ratings: Option<Value>,
    #[serde(default, rename = "groundingMetadata")]
    pub grounding_metadata: Option<Value>,
    #[serde(default)]
    pub index: Option<u32>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
/// Prompt-level safety feedback and optional block reason returned by Gemini.
pub struct GeminiPromptFeedback {
    #[serde(default)]
    pub block_reason: Option<String>,
    #[serde(default)]
    pub block_reason_message: Option<String>,
    #[serde(default)]
    pub safety_ratings: Option<Vec<serde_json::Value>>,
}
