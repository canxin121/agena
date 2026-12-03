use super::*;
use agena_plugin_sdk::PluginErrorKind;
use agena_provider::{
    AttributedCompletionUsage, CompletionUsage, PROVIDER_TOOL_USAGE_METADATA_KEY,
};
use sha2::{Digest, Sha256};
use std::{io, io::Write, path::PathBuf};

pub(super) struct UsageObservation {
    usage: AttributedCompletionUsage,
    marker: Option<PathBuf>,
}

// The same terminal resource observed through create, get or wait has the
// same marker. Compute usage before publication but claim only after artifacts.
pub(super) fn terminal_usage(
    service: &Service<'_>,
    family: Family,
    input: &ResourceInput,
    response: &Value,
    mut batch_usage: BatchUsage,
    request_duration_ms: Option<u64>,
) -> Result<Option<UsageObservation>> {
    if !matches!(
        family,
        Family::Inference
            | Family::Tasks
            | Family::Images
            | Family::Transcription
            | Family::Speech
            | Family::Video
            | Family::Music
            | Family::Embeddings
            | Family::Moderation
            | Family::Agents
            | Family::Batches
    ) || pending(response)
    {
        return Ok(None);
    }
    let action = input
        .action
        .unwrap_or_else(|| routes::default_action(family));
    let native = response.get("response").unwrap_or(response);
    let raw = if native.get("done").and_then(Value::as_bool) == Some(true) {
        native.get("response").unwrap_or(native)
    } else {
        native
    };
    let stream = stream_snapshot(service.provider, raw);
    if input.stream && stream.is_none() {
        return Ok(None);
    }
    let raw = stream.as_ref().unwrap_or(raw);
    let response_resource = |value: &Value| {
        value
            .get("id")
            .or_else(|| value.get("name"))
            .and_then(Value::as_str)
            .map(str::to_owned)
    };
    let mut resource = response_resource(raw)
        .or_else(|| response_resource(native))
        .or_else(|| input.id.clone());
    if family == Family::Batches {
        resource = resource.map(|id| id.strip_prefix("batches/").unwrap_or(&id).to_owned());
        if service.provider == "gemini" {
            batch_usage = gemini_batch_usage(raw)?;
        }
    }
    let request_id = resource.clone().or_else(|| {
        response
            .get("request_id")
            .and_then(Value::as_str)
            .map(str::to_owned)
    });
    let fallback_model = input
        .model
        .as_deref()
        .or_else(|| {
            matches!(action, Action::Create | Action::Compact)
                .then_some(service.connection.model.as_deref())
                .flatten()
        })
        .unwrap_or("");
    let normalize_model = |model: &str| {
        if service.provider == "gemini" {
            model.strip_prefix("models/").unwrap_or(model).to_owned()
        } else {
            model.to_owned()
        }
    };
    let usage = if !batch_usage.0.is_empty() {
        let mut attributed = Vec::with_capacity(batch_usage.0.len());
        for (model, usage) in batch_usage.0 {
            let model = normalize_model(if model.is_empty() {
                fallback_model
            } else {
                &model
            });
            let mut entry = official_service::attribute_usage(
                &service.connection,
                service.provider,
                "batches",
                &model,
                usage,
                true,
            );
            entry.request_id = request_id.clone();
            attributed.push(entry);
        }
        if attributed.len() == 1 {
            attributed.pop().unwrap()
        } else {
            AttributedCompletionUsage {
                provider_id: service.connection.provider_id.clone(),
                model_id: String::new(),
                operation: "batches".into(),
                request_id: input.id.clone(),
                usage: Box::new(CompletionUsage {
                    attributed_usage: attributed,
                    ..Default::default()
                }),
            }
        }
    } else {
        let has_usage = ["usage", "usageMetadata", "usage_metadata"]
            .iter()
            .any(|key| raw.get(key).is_some_and(Value::is_object));
        if !has_usage
            && (action != Action::Create
                || matches!(
                    family,
                    Family::Inference | Family::Tasks | Family::Batches | Family::Agents
                ))
        {
            return Ok(None);
        }
        let operation = if matches!(family, Family::Tasks | Family::Inference) {
            "inference".into()
        } else {
            format!("{family:?}").to_lowercase()
        };
        let model = normalize_model(
            raw.get("model")
                .and_then(Value::as_str)
                .unwrap_or(fallback_model),
        );
        let mut usage = official_service::resource_usage(
            &service.connection,
            service.provider,
            &operation,
            &model,
            raw,
            !matches!(
                family,
                Family::Inference | Family::Tasks | Family::Embeddings
            ),
        );
        if let Some(count) = raw
            .get("request_count")
            .or_else(|| raw.pointer("/request_counts/total"))
            .and_then(Value::as_u64)
        {
            usage.usage.requests = count;
        }
        if usage.usage.requests == 1 {
            official_service::record_request_performance(
                &mut usage.usage,
                raw,
                request_duration_ms,
            );
        }
        usage.request_id = request_id;
        usage
    };
    let namespace = if family == Family::Batches {
        "batch"
    } else {
        "inference"
    };
    let marker = resource.map(|id| marker_path(service, namespace, &id));
    Ok(Some(UsageObservation { usage, marker }))
}

pub(super) async fn publish(
    observation: UsageObservation,
) -> Result<(BTreeMap<String, String>, Option<String>)> {
    let encoded = encode(&observation.usage)?;
    if let Some(path) = observation.marker
        && let Err(error) = claim(path, encoded.clone()).await
    {
        if error.kind() == io::ErrorKind::AlreadyExists {
            return Ok((BTreeMap::new(), None));
        }
        if error.kind() == io::ErrorKind::Interrupted {
            return Err(PluginError::from_kind(PluginErrorKind::Cancelled, error));
        }
        return Ok((
            BTreeMap::new(),
            Some(format!(
                "Usage could not be deduplicated and was not attributed: {error}"
            )),
        ));
    }
    Ok((metadata(encoded), None))
}

pub(super) fn encode(usage: &AttributedCompletionUsage) -> Result<String> {
    serde_json::to_string(usage).map_err(|error| PluginError::internal_error(&error))
}

pub(super) fn metadata(encoded: String) -> BTreeMap<String, String> {
    BTreeMap::from([(PROVIDER_TOOL_USAGE_METADATA_KEY.into(), encoded)])
}

async fn claim(path: PathBuf, encoded: String) -> io::Result<()> {
    let cancellation = agena_plugin_host::current_plugin_call_completion()
        .map(|completion| completion.cancellation_token());
    let parent = path.parent().expect("usage marker directory").to_owned();
    let stage = tokio::task::spawn_blocking(move || {
        let (stage, mut file) = transfer::StagedFile::create(&parent, true)?;
        file.write_all(encoded.as_bytes())?;
        file.sync_all()?;
        Ok::<_, io::Error>(stage)
    })
    .await
    .map_err(io::Error::other)??;
    if cancellation.is_some_and(|token| token.is_cancelled()) {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "usage observation cancelled",
        ));
    }
    // Commit in the final poll. A cancelled future can leave at most an
    // unpublished temporary file for the blocking worker to clean up.
    stage.publish(&path)
}

fn marker_path(service: &Service<'_>, namespace: &str, id: &str) -> PathBuf {
    let mut hash = Sha256::new();
    for component in [
        &service.connection.receipt_key,
        &service.connection.provider_id,
        &service.connection.base_url,
        service.provider,
        namespace,
        id,
    ] {
        hash.update(component.as_bytes());
        hash.update([0]);
    }
    service
        .layout
        .artifacts_dir(service.root)
        .join("provider-tools/usage")
        .join(format!("{}.json", hex::encode(hash.finalize())))
}

fn stream_snapshot(provider: &str, response: &Value) -> Option<Value> {
    let events = response.get("events")?.as_array()?;
    if provider == "claude" {
        if !events
            .iter()
            .any(|event| event.get("type").and_then(Value::as_str) == Some("message_stop"))
        {
            return None;
        }
        let mut message = events.iter().find_map(|e| e.get("message")).cloned()?;
        for event in events {
            if let Some(usage) = event.get("usage").and_then(Value::as_object) {
                let target = message
                    .as_object_mut()?
                    .entry("usage")
                    .or_insert_with(|| json!({}))
                    .as_object_mut()?;
                target.extend(usage.clone());
            }
        }
        return Some(message);
    }
    events.iter().rev().find_map(|event| {
        let value = event.get("response").or_else(|| event.get("interaction"))?;
        (!pending(value) && (value.get("usage").is_some() || value.get("usage_metadata").is_some()))
            .then(|| value.clone())
    })
}

const MAX_JSONL_LINE: usize = 16 * 1024 * 1024;
const MAX_BATCH_MODELS: usize = 256;

#[derive(Default)]
pub(super) struct BatchUsage(BTreeMap<String, CompletionUsage>);

impl BatchUsage {
    fn add(&mut self, model: &str, mut usage: CompletionUsage) -> Result<()> {
        if model.len() > 200 || (self.0.len() >= MAX_BATCH_MODELS && !self.0.contains_key(model)) {
            return Err(invalid("batch results exceed the model attribution limit"));
        }
        let items = std::mem::take(&mut usage.billable_items);
        let group = self.0.entry(model.to_owned()).or_default();
        group.add_assign(&usage);
        for item in items {
            if let Some(total) = group.billable_items.iter_mut().find(|total| {
                total.kind == item.kind && total.unit_price_usd == item.unit_price_usd
            }) {
                total.quantity += item.quantity;
                total.cost_usd = total.cost_usd.zip(item.cost_usd).map(|(a, b)| a + b);
            } else {
                if group.billable_items.len() == 64 {
                    return Err(invalid(
                        "batch results exceed the billable item attribution limit",
                    ));
                }
                group.billable_items.push(item);
            }
        }
        Ok(())
    }
}

#[derive(Default)]
pub(super) struct BatchResults {
    line: Vec<u8>,
    usage: BatchUsage,
}

impl BatchResults {
    pub(super) fn push(&mut self, chunk: &[u8]) -> Result<()> {
        for piece in chunk.split_inclusive(|byte| *byte == b'\n') {
            let complete = piece.ends_with(b"\n");
            let piece = piece.strip_suffix(b"\n").unwrap_or(piece);
            if piece.len() > MAX_JSONL_LINE - self.line.len() {
                return Err(invalid("batch results exceed the 16 MiB JSONL line limit"));
            }
            if complete && self.line.is_empty() {
                Self::parse(piece, &mut self.usage)?;
                continue;
            }
            self.line.extend_from_slice(piece);
            if complete {
                Self::parse(&self.line, &mut self.usage)?;
                self.line.clear();
            }
        }
        Ok(())
    }

    pub(super) fn finish(mut self) -> Result<BatchUsage> {
        Self::parse(&self.line, &mut self.usage)?;
        Ok(self.usage)
    }

    fn parse(bytes: &[u8], usage: &mut BatchUsage) -> Result<()> {
        #[derive(Deserialize)]
        struct Row {
            result: Option<RowResult>,
        }
        #[derive(Deserialize)]
        struct RowResult {
            message: Option<BatchMessage>,
        }
        #[derive(Deserialize)]
        struct BatchMessage {
            model: Option<String>,
            usage: Option<Value>,
        }

        let line =
            std::str::from_utf8(bytes).map_err(|_| invalid("batch results are not UTF-8 JSONL"))?;
        if line.trim().is_empty() {
            return Ok(());
        }
        let row: Row = serde_json::from_str(line)
            .map_err(|_| invalid("batch results contain invalid JSONL"))?;
        if let Some(message) = row.result.and_then(|result| result.message)
            && let Some(value) = message.usage.filter(Value::is_object)
        {
            let model = message.model.as_deref().unwrap_or("");
            let normalized = official_service::parse_provider_usage(
                official_service::ProviderUsageKind::AnthropicMessages,
                "claude",
                "batches",
                model,
                &value,
            );
            usage.add(model, normalized)?;
        }
        Ok(())
    }
}

fn gemini_batch_usage(batch: &Value) -> Result<BatchUsage> {
    let mut usage = BatchUsage::default();
    // File-backed results remain explicit downloads. Only documented inline
    // results contain attributable response usage.
    let responses = batch
        .pointer("/output/inlinedResponses/inlinedResponses")
        .or_else(|| batch.pointer("/output/inlinedResponses"))
        .or_else(|| batch.pointer("/output/inlinedEmbedContentResponses/inlinedResponses"))
        .and_then(Value::as_array);
    for response in responses
        .into_iter()
        .flatten()
        .filter_map(|row| row.get("response"))
    {
        if response
            .get("usageMetadata")
            .or_else(|| response.get("usage_metadata"))
            .is_none()
        {
            continue;
        }
        let model = response
            .get("modelVersion")
            .or_else(|| batch.get("model"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let normalized = official_service::parse_provider_usage(
            official_service::ProviderUsageKind::GeminiGenerateContent,
            "gemini",
            "batches",
            model,
            response,
        );
        usage.add(model, normalized)?;
    }
    Ok(usage)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jsonl_usage_crosses_chunks_and_accepts_an_unterminated_last_row() {
        let first =
            r#"{"result":{"message":{"model":"a","usage":{"input_tokens":10,"output_tokens":4}}}}"#;
        let second =
            r#"{"result":{"message":{"model":"a","usage":{"input_tokens":2,"output_tokens":1}}}}"#;
        let mut results = BatchResults::default();
        for chunk in format!("{first}\r\n\n{second}").as_bytes().chunks(11) {
            results.push(chunk).unwrap();
        }
        let usage = results.finish().unwrap();
        assert_eq!(usage.0["a"].requests, 2);
        assert_eq!(usage.0["a"].input_tokens, 12);
        assert_eq!(usage.0["a"].output_tokens, 5);
    }
}
