use std::collections::BTreeMap;

use crate::{CompletionStreamEvent, ModelToolCallId, ProviderItemId, ProviderStreamKey};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Kind of a tool stream input event.
pub enum ToolStreamInputKind {
    Start,
    Delta,
    Finish,
    AuthoritativeSnapshot,
}

#[derive(Debug, Clone)]
/// Input event for provider tool streaming.
pub struct ToolStreamInput {
    pub kind: ToolStreamInputKind,
    pub stream_key_candidates: Vec<ProviderStreamKey>,
    pub provider_item_id: Option<ProviderItemId>,
    pub model_call_id: Option<ModelToolCallId>,
    pub name: Option<String>,
    pub arguments: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
/// Update emitted by the tool stream accumulator.
pub enum ToolStreamUpdate {
    Registered {
        stream_key: String,
        id: Option<String>,
        name: Option<String>,
    },
    ArgumentsDelta {
        stream_key: String,
        id: Option<String>,
        name: Option<String>,
        arguments_delta: String,
    },
    ArgumentsSnapshot {
        stream_key: String,
        id: Option<String>,
        name: Option<String>,
        arguments_json: String,
        authoritative: bool,
    },
}

#[derive(Debug)]
/// Accumulates provider tool stream events into tool calls.
pub struct ToolStreamAccumulator {
    aliases: BTreeMap<String, ProviderStreamKey>,
    pending: BTreeMap<ProviderStreamKey, ToolStreamState>,
    order: Vec<ProviderStreamKey>,
}

#[derive(Debug, Default)]
struct ToolStreamState {
    provider_item_id: Option<ProviderItemId>,
    model_call_id: Option<ModelToolCallId>,
    name: Option<String>,
    arguments: String,
    registered: bool,
}

#[derive(Debug, thiserror::Error)]
/// Error from provider tool streaming.
pub enum ToolStreamError {
    #[error("{provider_id} returned tool event without stream key candidates")]
    MissingStreamKey { provider_id: String },
    #[error("{provider_id} changed the function name for a tool call")]
    ChangedFunction { provider_id: String },
}

impl ToolStreamAccumulator {
    /// Creates an empty tool stream accumulator.
    pub fn new() -> Self {
        Self {
            aliases: BTreeMap::new(),
            pending: BTreeMap::new(),
            order: Vec::new(),
        }
    }

    /// Ingests one raw vendor tool-stream input event and returns the
    /// normalized `ToolStreamUpdate` notifications to emit.
    pub fn ingest(
        &mut self,
        provider_id: &str,
        input: ToolStreamInput,
    ) -> Result<Vec<ToolStreamUpdate>, ToolStreamError> {
        let stream_key = self.resolve_stream_key(provider_id, &input)?;
        let was_new = !self.pending.contains_key(&stream_key);
        if was_new {
            self.order.push(stream_key.clone());
        }
        let state = self.pending.entry(stream_key.clone()).or_default();

        let previous_model_call_id = state.model_call_id.clone();
        let prior_name = state.name.clone();
        if let Some(provider_item_id) = input.provider_item_id {
            state.provider_item_id = Some(provider_item_id);
        }
        if let Some(model_call_id) = input.model_call_id {
            state.model_call_id = Some(model_call_id);
        }
        if let Some(name) = input.name.filter(|value| !value.trim().is_empty()) {
            state.name = Some(name);
        }

        let mut updates = Vec::new();
        if matches!(
            input.kind,
            ToolStreamInputKind::Start
                | ToolStreamInputKind::Finish
                | ToolStreamInputKind::AuthoritativeSnapshot
        ) && (was_new || !state.registered)
        {
            state.registered = true;
            updates.push(state.registered_update(stream_key.as_ref()));
        }

        match input.kind {
            ToolStreamInputKind::Delta => {
                if let Some(arguments_delta) = input.arguments.filter(|value| !value.is_empty()) {
                    state.arguments.push_str(arguments_delta.as_str());
                    if !state.registered {
                        state.registered = true;
                    }
                    updates
                        .push(state.arguments_delta_update(stream_key.as_ref(), arguments_delta));
                }
            }
            ToolStreamInputKind::AuthoritativeSnapshot => {
                if let Some(arguments) = input.arguments.filter(|value| !value.trim().is_empty()) {
                    state.arguments.clone_from(&arguments);
                    updates.push(state.arguments_snapshot_update(
                        stream_key.as_ref(),
                        arguments,
                        true,
                    ));
                }
            }
            ToolStreamInputKind::Finish
                if state.arguments.trim().is_empty()
                    && input
                        .arguments
                        .as_deref()
                        .is_some_and(|arguments| arguments.trim() == "{}") =>
            {
                let arguments = "{}".to_owned();
                state.arguments.clone_from(&arguments);
                updates.push(state.arguments_snapshot_update(stream_key.as_ref(), arguments, true));
            }
            ToolStreamInputKind::Start | ToolStreamInputKind::Finish => {
                if let Some(arguments) =
                    input.arguments.filter(|value| !placeholder_snapshot(value))
                    && let Some(effect) = snapshot_delta(&mut state.arguments, &arguments)
                {
                    updates.push(match effect {
                        SnapshotEffect::Append(delta) => {
                            state.arguments_delta_update(stream_key.as_ref(), delta)
                        }
                        SnapshotEffect::Replace(snapshot) => {
                            state.arguments_snapshot_update(stream_key.as_ref(), snapshot, false)
                        }
                    });
                }
            }
        }

        let metadata_changed =
            previous_model_call_id != state.model_call_id || prior_name != state.name;
        if updates.is_empty() && state.registered && metadata_changed {
            updates.push(state.registered_update(stream_key.as_ref()));
        }

        Ok(updates)
    }

    /// Accumulate normalized tool events using the same call identity and
    /// placeholder rules as the vendor event adapters.
    pub fn ingest_completion_event(
        &mut self,
        provider_id: &str,
        event: &CompletionStreamEvent,
    ) -> Result<(), ToolStreamError> {
        let (stream_key, id, name, arguments, kind) = match event {
            CompletionStreamEvent::ToolCallDelta {
                stream_key,
                id,
                name,
                arguments_delta,
                ..
            } => (
                stream_key,
                id,
                name,
                arguments_delta,
                ToolStreamInputKind::Delta,
            ),
            CompletionStreamEvent::ToolCallSnapshot {
                stream_key,
                id,
                name,
                arguments_json,
                authoritative,
                ..
            } => (
                stream_key,
                id,
                name,
                arguments_json,
                if *authoritative {
                    ToolStreamInputKind::AuthoritativeSnapshot
                } else {
                    ToolStreamInputKind::Finish
                },
            ),
            _ => return Ok(()),
        };
        let model_call_id = id.as_deref().and_then(|id| id.trim().parse().ok());
        let mut candidates = Vec::with_capacity(2);
        if let Some(id) = &model_call_id
            && let Ok(key) = format!("id:{id}").parse()
        {
            candidates.push(key);
        }
        if let Ok(key) = stream_key.trim().parse() {
            candidates.push(key);
        }
        let input = ToolStreamInput {
            kind,
            stream_key_candidates: candidates,
            provider_item_id: None,
            model_call_id,
            name: None,
            arguments: None,
        };
        let key = self.resolve_stream_key(provider_id, &input)?;
        let state = self.pending.entry(key.clone()).or_insert_with(|| {
            self.order.push(key);
            ToolStreamState::default()
        });
        if let Some(id) = input.model_call_id {
            state.model_call_id = Some(id);
        }
        if let Some(name) = name
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
        {
            if state.name.as_deref().is_some_and(|prior| prior != name) {
                return Err(ToolStreamError::ChangedFunction {
                    provider_id: provider_id.to_owned(),
                });
            }
            if state.name.is_none() {
                state.name = Some(name.to_owned());
            }
        }
        match kind {
            ToolStreamInputKind::Delta => state.arguments.push_str(arguments),
            ToolStreamInputKind::AuthoritativeSnapshot if !arguments.trim().is_empty() => {
                state.arguments.clone_from(arguments);
            }
            ToolStreamInputKind::Finish if !placeholder_snapshot(arguments) => {
                state.arguments.clone_from(arguments);
            }
            _ => {}
        }
        Ok(())
    }

    /// Iterates over accumulated tool calls in the order they first appeared.
    pub fn calls(&self) -> impl Iterator<Item = ToolStreamCall<'_>> {
        self.order.iter().map(|key| {
            let state = &self.pending[key];
            ToolStreamCall {
                stream_key: key.as_ref(),
                id: state.model_call_id.as_ref().map(AsRef::as_ref),
                name: state.name.as_deref(),
                arguments_json: &state.arguments,
            }
        })
    }

    fn resolve_stream_key(
        &mut self,
        provider_id: &str,
        input: &ToolStreamInput,
    ) -> Result<ProviderStreamKey, ToolStreamError> {
        let candidates = input.stream_key_candidates.as_slice();
        if candidates.is_empty() {
            return Err(ToolStreamError::MissingStreamKey {
                provider_id: provider_id.to_owned(),
            });
        }

        // A model call id is authoritative. Do not let a reused positional
        // index alias a different call id into an earlier call; OpenAI-style
        // providers may legitimately reuse an index across separate calls.
        let authoritative = input.model_call_id.as_ref().and_then(|model_call_id| {
            candidates.iter().find(|candidate| {
                candidate
                    .as_ref()
                    .split_once(':')
                    .is_some_and(|(_, value)| value == model_call_id.as_ref())
            })
        });
        let provider_item = input
            .provider_item_id
            .as_ref()
            .and_then(|provider_item_id| {
                let expected = format!("item:{provider_item_id}");
                candidates
                    .iter()
                    .find(|candidate| candidate.as_ref() == expected)
            });
        let resolve_existing = |candidate: &ProviderStreamKey| {
            self.aliases.get(candidate.as_ref()).cloned().or_else(|| {
                self.pending
                    .contains_key(candidate)
                    .then(|| candidate.clone())
            })
        };
        let matches_call = |key: &ProviderStreamKey| {
            self.pending.get(key).is_none_or(|state| {
                input.model_call_id.as_ref().is_none_or(|id| {
                    state
                        .model_call_id
                        .as_ref()
                        .is_none_or(|existing| existing == id)
                })
            })
        };
        let key = authoritative
            .and_then(&resolve_existing).filter(&matches_call)
            // A delta can arrive before output_item.added and therefore before
            // call_id is known. When the final item supplies call_id, promote
            // the state already keyed by the same provider item rather than
            // creating a second call. Positional indices are intentionally not
            // used for this promotion because providers may reuse them.
            .or_else(|| provider_item.and_then(resolve_existing).filter(&matches_call))
            .or_else(|| {
                // A `call_id`-only Finish/Start event (no item id) must not
                // open a second accumulator key when the same logical call
                // already has a live stream reachable through another candidate
                // (for example a positional index that a prior item-based delta
                // aliased). Adopt that live stream only when it carries no
                // conflicting call id: distinct call ids must stay independent
                // even when an adapter reuses a positional index.
                let authoritative_id = authoritative.as_ref().and_then(|candidate| {
                    candidate
                        .as_ref()
                        .split_once(':')
                        .map(|(_, value)| value.to_owned())
                });
                candidates.iter().find_map(|candidate| {
                    let existing = resolve_existing(candidate)?;
                    let conflicts = self.pending.get(&existing).is_some_and(|state| {
                        authoritative_id.as_deref().is_some_and(|id| {
                            state
                                .model_call_id
                                .as_ref()
                                .is_some_and(|existing_id| existing_id.as_ref() != id)
                        })
                    });
                    if conflicts {
                        None
                    } else {
                        Some(existing)
                    }
                })
            })
            .or_else(|| authoritative.cloned())
            .or_else(|| {
                candidates
                    .iter()
                    .find_map(|candidate| self.aliases.get(candidate.as_ref()).cloned())
            })
            .or_else(|| {
                candidates
                    .iter()
                    .find(|candidate| self.pending.contains_key(*candidate))
                    .cloned()
            })
            .unwrap_or_else(|| candidates[0].clone());

        for candidate in candidates {
            self.aliases
                .insert(candidate.as_ref().to_owned(), key.clone());
        }

        Ok(key)
    }
}

impl Default for ToolStreamAccumulator {
    fn default() -> Self {
        Self::new()
    }
}

impl ToolStreamState {
    fn registered_update(&self, stream_key: &str) -> ToolStreamUpdate {
        ToolStreamUpdate::Registered {
            stream_key: stream_key.to_owned(),
            id: self.model_call_id.as_ref().map(|id| id.as_ref().to_owned()),
            name: self.name.clone(),
        }
    }

    fn arguments_delta_update(
        &self,
        stream_key: &str,
        arguments_delta: String,
    ) -> ToolStreamUpdate {
        ToolStreamUpdate::ArgumentsDelta {
            stream_key: stream_key.to_owned(),
            id: self.model_call_id.as_ref().map(|id| id.as_ref().to_owned()),
            name: self.name.clone(),
            arguments_delta,
        }
    }

    fn arguments_snapshot_update(
        &self,
        stream_key: &str,
        arguments_json: String,
        authoritative: bool,
    ) -> ToolStreamUpdate {
        ToolStreamUpdate::ArgumentsSnapshot {
            stream_key: stream_key.to_owned(),
            id: self.model_call_id.as_ref().map(|id| id.as_ref().to_owned()),
            name: self.name.clone(),
            arguments_json,
            authoritative,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum SnapshotEffect {
    Append(String),
    Replace(String),
}

fn snapshot_delta(current: &mut String, snapshot: &str) -> Option<SnapshotEffect> {
    if snapshot.starts_with(current.as_str()) {
        let delta = snapshot[current.len()..].to_owned();
        if delta.is_empty() {
            return None;
        }
        current.push_str(delta.as_str());
        return Some(SnapshotEffect::Append(delta));
    }

    current.clear();
    current.push_str(snapshot);
    Some(SnapshotEffect::Replace(snapshot.to_owned()))
}

fn placeholder_snapshot(value: &str) -> bool {
    matches!(value.trim(), "" | "{}")
}

/// One call in the order it first appeared in the provider stream.
#[derive(Clone, Copy, Debug)]
pub struct ToolStreamCall<'a> {
    pub stream_key: &'a str,
    pub id: Option<&'a str>,
    pub name: Option<&'a str>,
    pub arguments_json: &'a str,
}

impl ToolStreamCall<'_> {
    /// Returns `true` when the call has a function name and its accumulated
    /// arguments parse as a JSON object.
    pub fn is_complete(&self) -> bool {
        self.name.is_some()
            && serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(
                self.arguments_json,
            )
            .is_ok()
    }
}
