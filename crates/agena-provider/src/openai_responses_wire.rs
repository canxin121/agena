use serde::Deserialize;

#[derive(Debug, Deserialize)]
/// Wire shape of an OpenAI Responses API response.
pub struct OpenAiResponsesResponse {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub output_text: Option<String>,
    #[serde(default)]
    pub refusal: Option<String>,
    #[serde(default)]
    pub output: Option<Vec<OpenAiOutputItem>>,
    #[serde(default)]
    pub stop_reason: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub error: Option<serde_json::Value>,
    #[serde(default)]
    pub incomplete_details: Option<OpenAiIncompleteDetails>,
    #[serde(default)]
    pub usage: Option<OpenAiUsage>,
}

impl OpenAiResponsesResponse {
    /// Returns a JSON failure payload when this response has an error or a failed/cancelled status.
    pub fn failure_event(&self) -> Option<serde_json::Value> {
        let status = self.status.as_deref();
        if self.error.is_none() && !matches!(status, Some("failed" | "cancelled")) {
            return None;
        }
        Some(serde_json::json!({
            "type": "response.failed",
            "response": {
                "status": status.unwrap_or("failed"),
                "error": self.error.as_ref(),
            }
        }))
    }

    /// Returns the terminal stop or incomplete reason reported by this response, if any.
    pub fn terminal_reason(&self) -> Option<&str> {
        self.stop_reason
            .as_deref()
            .or_else(|| {
                self.incomplete_details
                    .as_ref()
                    .and_then(|details| details.reason.as_deref())
            })
            .or_else(|| {
                let refused = self
                    .refusal
                    .as_deref()
                    .is_some_and(|text| !text.trim().is_empty())
                    || self
                        .output
                        .iter()
                        .flatten()
                        .flat_map(|item| item.content.iter().flatten())
                        .any(|content| {
                            content.kind.as_deref() == Some("refusal")
                                || content
                                    .refusal
                                    .as_deref()
                                    .is_some_and(|text| !text.trim().is_empty())
                        });
                refused.then_some("refusal")
            })
            .or_else(|| {
                self.status
                    .as_deref()
                    .filter(|status| matches!(*status, "completed" | "incomplete"))
            })
    }

    /// Returns the response status if it is not a recognized terminal non-streaming status.
    pub fn unexpected_nonstream_status(&self) -> Option<&str> {
        self.status.as_deref().filter(|status| {
            !matches!(*status, "completed" | "incomplete" | "failed" | "cancelled")
        })
    }
}

#[derive(Debug, Deserialize)]
/// Wire shape of OpenAI incomplete details.
pub struct OpenAiIncompleteDetails {
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Debug, Deserialize)]
/// Wire shape of an OpenAI output item.
pub struct OpenAiOutputItem {
    #[serde(default, rename = "type")]
    pub kind: Option<String>,
    #[serde(default)]
    pub call_id: Option<String>,
    #[serde(default)]
    pub namespace: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub arguments: Option<String>,
    #[serde(default)]
    pub content: Option<Vec<OpenAiOutputContent>>,
    #[serde(default)]
    pub summary: Option<Vec<OpenAiReasoningSummaryContent>>,
    #[serde(default)]
    pub encrypted_content: Option<String>,
    /// Terminal base64 payload returned by an `image_generation_call` item.
    #[serde(default)]
    pub result: Option<String>,
    #[serde(default)]
    pub mime_type: Option<String>,
    #[serde(default)]
    pub revised_prompt: Option<String>,
}

#[derive(Debug, Deserialize)]
/// Wire shape of OpenAI output content.
pub struct OpenAiOutputContent {
    #[serde(default)]
    pub refusal: Option<String>,
    #[serde(default)]
    pub annotations: Option<Vec<serde_json::Value>>,
    #[serde(default, rename = "type")]
    pub kind: Option<String>,
    #[serde(default)]
    pub text: Option<String>,
}

#[derive(Debug, Deserialize)]
/// Wire shape of OpenAI reasoning summary content.
pub struct OpenAiReasoningSummaryContent {
    #[serde(default)]
    pub text: Option<String>,
}

#[derive(Debug, Deserialize)]
/// Wire shape of OpenAI usage counters.
pub struct OpenAiUsage {
    #[serde(default)]
    pub input_tokens: Option<u64>,
    #[serde(default)]
    pub total_tokens: Option<u64>,
    #[serde(default)]
    pub output_tokens: Option<u64>,
    #[serde(default)]
    pub reasoning_tokens: Option<u64>,
    #[serde(default)]
    pub output_tokens_details: Option<OpenAiOutputTokenDetails>,
    #[serde(default)]
    pub input_tokens_details: Option<OpenAiInputTokenDetails>,
    /// xAI reports exact request cost in 10^-10 USD ticks.
    #[serde(default)]
    pub cost_in_usd_ticks: Option<u64>,
}

/// Alias for OpenAI Responses API output token detail counters.
pub type OpenAiOutputTokenDetails = crate::ChatOutputTokensDetails;

/// Alias for OpenAI Responses API input token detail counters.
pub type OpenAiInputTokenDetails = crate::ChatInputTokensDetails;

/// Converts an `OpenAiUsage` payload into a provider-agnostic `CompletionUsage`.
pub fn openai_responses_usage_to_completion(usage: OpenAiUsage) -> crate::CompletionUsage {
    crate::chat_usage_to_completion(crate::ChatUsage {
        input_tokens: usage.input_tokens,
        output_tokens: usage.output_tokens,
        total_tokens: usage.total_tokens,
        reasoning_tokens: usage.reasoning_tokens,
        input_tokens_details: usage.input_tokens_details,
        output_tokens_details: usage.output_tokens_details,
        cost_in_usd_ticks: usage.cost_in_usd_ticks,
        ..Default::default()
    })
}

/// Extracts a reasoning text delta from an OpenAI Responses streaming event, if present.
pub fn openai_responses_reasoning_delta(event: &serde_json::Value) -> Option<String> {
    let event_type = event.get("type")?.as_str()?;
    if event_type == "response.reasoning_summary_text.delta"
        || event_type == "response.reasoning_text.delta"
        || event_type == "response.reasoning.delta"
    {
        return event
            .get("delta")
            .and_then(|value| value.as_str())
            .filter(|value| !value.is_empty())
            .map(ToOwned::to_owned);
    }
    None
}
