//! Shared Gemini content and function-call wire records.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Gemini is known to send explicit `null` for optional fields, so response-side
/// vectors accept either a missing key or an explicit null.
pub(crate) fn deserialize_null_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

#[derive(Debug, Serialize, Deserialize)]
/// Content of a Gemini request or response.
pub struct GeminiContent {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub parts: Vec<GeminiPart>,
}

#[derive(Debug, Serialize, Deserialize, Default)]
/// A part inside Gemini content.
pub struct GeminiPart {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thought: Option<bool>,
    #[serde(
        default,
        rename = "thoughtSignature",
        skip_serializing_if = "Option::is_none"
    )]
    pub thought_signature: Option<String>,
    #[serde(
        default,
        rename = "inlineData",
        skip_serializing_if = "Option::is_none"
    )]
    pub inline_data: Option<GeminiInlineData>,
    #[serde(
        default,
        rename = "functionCall",
        skip_serializing_if = "Option::is_none"
    )]
    pub function_call: Option<GeminiFunctionCall>,
    #[serde(
        default,
        rename = "functionResponse",
        skip_serializing_if = "Option::is_none"
    )]
    pub function_response: Option<GeminiFunctionResponse>,
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "fileData")]
    pub file_data: Option<GeminiFileData>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "executableCode"
    )]
    pub executable_code: Option<GeminiExecutableCode>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "codeExecutionResult"
    )]
    pub code_execution_result: Option<GeminiCodeExecutionResult>,
}

impl GeminiPart {
    /// Creates a plain-text Gemini content part.
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            text: Some(text.into()),
            ..Self::default()
        }
    }

    /// Creates a Gemini content part containing inline base64-encoded binary data.
    pub fn inline_data(mime_type: impl Into<String>, data: impl Into<String>) -> Self {
        Self {
            inline_data: Some(GeminiInlineData {
                mime_type: mime_type.into(),
                data: data.into(),
            }),
            ..Self::default()
        }
    }

    /// Creates a Gemini `functionCall` content part.
    pub fn function_call(
        id: Option<String>,
        name: impl Into<String>,
        args: Value,
        thought_signature: Option<String>,
    ) -> Self {
        Self {
            function_call: Some(GeminiFunctionCall {
                id,
                name: name.into(),
                args,
            }),
            thought_signature,
            ..Self::default()
        }
    }

    /// Creates a Gemini `functionResponse` content part.
    pub fn function_response(id: Option<String>, name: impl Into<String>, response: Value) -> Self {
        Self {
            function_response: Some(GeminiFunctionResponse {
                id,
                name: name.into(),
                response,
                parts: Vec::new(),
            }),
            ..Self::default()
        }
    }
}

#[derive(Debug, Serialize, Deserialize, Clone)]
/// A function call part of a Gemini response.
pub struct GeminiFunctionCall {
    #[serde(default)]
    pub id: Option<String>,
    pub name: String,
    #[serde(default)]
    pub args: Value,
}

#[derive(Debug, Serialize, Deserialize)]
/// A function response part of a Gemini request.
pub struct GeminiFunctionResponse {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub name: String,
    #[serde(default)]
    pub response: Value,
    #[serde(
        default,
        deserialize_with = "deserialize_null_default",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub parts: Vec<GeminiFunctionResponsePart>,
}

#[derive(Debug, Serialize, Deserialize)]
/// Multimodal inline binary part attached to a Gemini function response.
pub struct GeminiFunctionResponsePart {
    #[serde(rename = "inlineData")]
    pub inline_data: GeminiInlineData,
}

#[derive(Debug, Serialize, Deserialize)]
/// Inline binary data part of Gemini content.
pub struct GeminiInlineData {
    #[serde(rename = "mimeType")]
    pub mime_type: String,
    pub data: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// Reference to an uploaded or external file in a Gemini content part.
pub struct GeminiFileData {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    pub file_uri: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// Model-generated executable code block returned in a Gemini content part.
pub struct GeminiExecutableCode {
    pub language: String,
    pub code: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// Execution outcome and output returned for a Gemini executable code block.
pub struct GeminiCodeExecutionResult {
    pub outcome: String,
    #[serde(default)]
    pub output: String,
}
