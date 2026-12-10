//! Provider orchestration contains no transcript accumulator or mutable session.
use crate::{AppError, provider_state::PartProviderState};
use agena_domain::{
    AssistantReasoningField, FinishReason, ModelRef, StructuredObject, ToolInvocation,
};
use agena_provider::{CompletionFinishReason, CompletionRequest};
use std::{collections::BTreeMap, sync::Arc};

#[derive(Clone)]
/// Coordinates model completion streaming, plugin model hooks, and tool-call execution for a session turn.
pub struct SessionProcessor {
    plugins: Arc<agena_plugin_host::PluginHost>,
}

mod helpers;
mod model_hooks;
mod output_limit_recovery;
mod tool_call_helpers;
pub(crate) use helpers::*;
pub(crate) use output_limit_recovery::{OutputLimitDecision, decide_output_limit_recovery};
pub(crate) use tool_call_helpers::*;

impl SessionProcessor {
    /// Creates a `SessionProcessor` wired to the given `PluginHost`.
    pub fn new(plugins: Arc<agena_plugin_host::PluginHost>) -> Self {
        Self { plugins }
    }

    /// Apply the `chat.params` plugin hook chain to a [`CompletionRequest`]
    /// before sending it to the provider.
    pub(crate) async fn apply_chat_params_hook(
        &self,
        model: &ModelRef,
        session_id: i64,
        request: &mut CompletionRequest,
        model_max_output_tokens: Option<u32>,
        cancellation: Option<tokio_util::sync::CancellationToken>,
    ) {
        let plugins = &self.plugins;
        if plugins.is_empty() {
            return;
        }
        let mut params = serde_json::Map::new();
        if let Some(t) = request.temperature {
            params.insert("temperature".into(), serde_json::json!(t));
        }
        if let Some(m) = request.max_output_tokens {
            params.insert("max_output_tokens".into(), serde_json::json!(m));
        }
        let input = agena_plugin_host::ChatParamsInput {
            provider: model.provider_id.to_string(),
            model: model.model_id.to_string(),
            params: serde_json::Value::Object(params),
            session_id: Some(session_id),
        };
        match plugins
            .dispatch_chat_params_cancellable(input, cancellation)
            .await
        {
            Ok(updated) => apply_chat_params(request, &updated.params, model_max_output_tokens),
            Err(err) => {
                tracing::warn!(
                    target: "agena_plugin_host::chat_params",
                    "chat.params hook failed: {err}"
                );
            }
        }
    }
}

fn apply_chat_params(
    request: &mut CompletionRequest,
    params: &serde_json::Value,
    model_max_output_tokens: Option<u32>,
) {
    if let Some(temperature) = params.get("temperature").and_then(|value| value.as_f64()) {
        request.temperature = Some(temperature as f32);
    }
    if let Some(tokens) = params
        .get("max_output_tokens")
        .and_then(|value| value.as_u64())
    {
        // Prompt and delegated-run admission already reserved this request's
        // output budget. A hook may reduce it within the model's limit.
        let admitted = request.max_output_tokens.unwrap_or(u32::MAX);
        let model_limit = model_max_output_tokens
            .filter(|&limit| limit > 0)
            .unwrap_or(u32::MAX);
        let output = u32::try_from(tokens)
            .unwrap_or(u32::MAX)
            .min(admitted)
            .min(model_limit);
        request.max_output_tokens = Some(output);
        crate::prompt_budget::align_output_token_overrides(&mut request.request_override, output);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn chat_params_saturates_overflow_and_respects_model_and_admission_limits() {
        for (requested, admitted, model_limit, expected) in [
            (u64::MAX, None, None, u32::MAX),
            (u64::from(u32::MAX) + 4, None, Some(4_096), 4_096),
            (u64::MAX, Some(2_048), Some(4_096), 2_048),
            (1_024, Some(2_048), Some(4_096), 1_024),
        ] {
            let mut request: CompletionRequest = serde_json::from_value(json!({
                "model": "test",
                "messages": [],
                "max_output_tokens": admitted,
                "request_override": {"body_patch":{"max_tokens": 8192}}
            }))
            .unwrap();
            apply_chat_params(
                &mut request,
                &json!({"max_output_tokens": requested}),
                model_limit,
            );
            assert_eq!(request.max_output_tokens, Some(expected));
            assert_eq!(request.request_override.body_patch["max_tokens"], expected);
        }
    }
}
