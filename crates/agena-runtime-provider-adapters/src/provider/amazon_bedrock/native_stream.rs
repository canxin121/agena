use std::collections::HashMap;

use agena_domain::{ModelId, ProviderId};
use agena_provider::CompletionStreamEvent;

use crate::provider::utils;

use super::{PROVIDER_ID, ProviderError, errors::malformed_response};

#[derive(Default)]
pub(super) struct NativeToolCalls {
    pending: HashMap<usize, ToolCall>,
    pub(super) seen: bool,
}

struct ToolCall {
    id: String,
    name: String,
    has_arguments: bool,
}

impl NativeToolCalls {
    pub(super) fn start(
        &mut self,
        model: &ModelId,
        index: usize,
        id: String,
        name: String,
        arguments: String,
    ) -> Result<CompletionStreamEvent, ProviderError> {
        let id = utils::normalize_optional_text(Some(id))
            .ok_or_else(|| malformed_response("Bedrock tool use is missing its ID"))?;
        let name = utils::optional_non_empty(Some(name))
            .ok_or_else(|| malformed_response("Bedrock tool use is missing its name"))?;
        let state = ToolCall {
            id,
            name,
            has_arguments: !arguments.trim().is_empty(),
        };
        let event = state.delta(model, index, arguments);
        if self.pending.insert(index, state).is_some() {
            return Err(malformed_response(
                "Bedrock repeated a tool use block index",
            ));
        }
        self.seen = true;
        Ok(event)
    }

    pub(super) fn delta(
        &mut self,
        model: &ModelId,
        index: usize,
        arguments: String,
    ) -> Result<CompletionStreamEvent, ProviderError> {
        let state = self.pending.get_mut(&index).ok_or_else(|| {
            malformed_response("Bedrock tool use arguments arrived without a tool use start")
        })?;
        state.has_arguments |= !arguments.trim().is_empty();
        Ok(state.delta(model, index, arguments))
    }

    pub(super) fn stop(&mut self, model: &ModelId, index: usize) -> Option<CompletionStreamEvent> {
        let state = self.pending.remove(&index)?;
        (!state.has_arguments).then(|| CompletionStreamEvent::ToolCallSnapshot {
            provider_id: ProviderId::new(PROVIDER_ID),
            model: model.clone(),
            stream_key: format!("idx:{index}"),
            id: Some(state.id),
            name: Some(state.name),
            arguments_json: "{}".to_owned(),
            authoritative: true,
        })
    }

    pub(super) fn require_closed(&self) -> Result<(), ProviderError> {
        if self.pending.is_empty() {
            Ok(())
        } else {
            Err(malformed_response(
                "Bedrock finished with an open tool use block",
            ))
        }
    }
}

impl ToolCall {
    fn delta(
        &self,
        model: &ModelId,
        index: usize,
        arguments_delta: String,
    ) -> CompletionStreamEvent {
        CompletionStreamEvent::ToolCallDelta {
            provider_id: ProviderId::new(PROVIDER_ID),
            model: model.clone(),
            stream_key: format!("idx:{index}"),
            id: Some(self.id.clone()),
            name: Some(self.name.clone()),
            arguments_delta,
        }
    }
}

pub(super) fn text_event(model: &ModelId, delta: String, thinking: bool) -> CompletionStreamEvent {
    let model = model.clone();
    let provider_id = ProviderId::new(PROVIDER_ID);
    if thinking {
        CompletionStreamEvent::ThinkingDelta {
            provider_id,
            model,
            delta,
        }
    } else {
        CompletionStreamEvent::TextDelta {
            provider_id,
            model,
            delta,
        }
    }
}
