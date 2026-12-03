use super::*;
use official_service::outcome::{self, Outcome};
use std::{borrow::Cow, io};

const MAX_PREVIEW: usize = 32 * 1024;
const MAX_PUBLIC_RESPONSE: usize = 128 * 1024;

pub(super) async fn publish(
    service: &Service<'_>,
    family: Family,
    input: &ResourceInput,
    target: &OutputTarget,
    mut response: ResourceResponse,
) -> Result<ToolInvokeOutput> {
    let ResourceResponse {
        value,
        request_duration_ms,
        attachments,
        batch_usage,
        persistence_warnings,
        accounting_warning,
    } = &mut response;
    let duration = synchronous_request_duration(family, input, value, *request_duration_ms);
    let mut candidates = Vec::new();
    collect_binary(value, &mut candidates);
    let managed_target = OutputTarget::managed(service);
    for (mime, encoded) in candidates {
        let destination = if attachments.is_empty() {
            target
        } else {
            &managed_target
        };
        let result = persist_binary_field(encoded, async |bytes| {
            downloads::save_binary(destination, &mime, &bytes).await
        })
        .await;
        match result {
            Ok(attachment) => attachments.push(attachment),
            Err(error) => persistence_warnings.push(error.failure.user.fallback),
        }
    }
    if let Some(warning) = &accounting_warning {
        value["accounting_warning"] = json!(warning);
    }
    let receipt_path = service
        .layout
        .artifacts_dir(service.root)
        .join("provider-tools")
        .join(service.provider)
        .join(format!("{}.json", uuid::Uuid::new_v4().simple()));
    let receipt_bytes =
        serde_json::to_vec_pretty(value).map_err(|error| PluginError::internal_error(&error))?;
    let response_size = receipt_bytes.len();
    let receipt_preview =
        String::from_utf8_lossy(&receipt_bytes[..response_size.min(MAX_PREVIEW)]).into_owned();
    let persisted = agena_plugin_support::artifact_file::persist_new(
        receipt_path.clone(),
        receipt_bytes,
        "provider API receipt",
    )
    .await;
    if let Err(error) = &persisted {
        persistence_warnings.push(error.failure.user.fallback.clone());
    }
    let observation = if persistence_warnings.is_empty() && accounting_warning.is_none() {
        match accounting::terminal_usage(
            service,
            family,
            input,
            value,
            std::mem::take(batch_usage),
            duration,
        ) {
            Ok(usage) => usage,
            Err(error) => {
                *accounting_warning = Some(error.failure.user.fallback);
                None
            }
        }
    } else {
        None
    };

    let urls_redacted = redact_public_urls(value);
    let action = input
        .action
        .unwrap_or_else(|| routes::default_action(family));
    let facts = Facts::from_response(service.provider, input, value);
    let warnings = std::mem::take(persistence_warnings);
    let outcome = if warnings.is_empty() || facts.outcome != "completed" {
        facts.outcome
    } else {
        "partial_success"
    };
    let summary = summary(family, action, outcome);
    let mut preview_header = summary.clone();
    if let Some(id) = facts.resource_id.as_deref() {
        preview_header.push_str(&format!(
            "\nResource ID: {}",
            official_service::clip_preview(id, 256)
        ));
    }
    if let Some(id) = value.get("request_id").and_then(Value::as_str) {
        preview_header.push_str(&format!("\nRequest ID: {id}"));
    }
    if let Some(status) = facts.provider_status.as_deref() {
        preview_header.push_str(&format!(
            "\nProvider status: {}",
            official_service::clip_preview(status, 128)
        ));
    }
    if let Some(warning) = value.get("poll_warning").and_then(Value::as_str) {
        preview_header.push_str(&format!("\n{warning}"));
    }
    if let Some(warning) = &accounting_warning {
        preview_header.push_str(&format!("\n{warning}"));
    }
    if !warnings.is_empty() {
        preview_header.push_str("\nSome local output could not be saved. Retain the provider or request ID and inspect the remote result before repeating the request.");
        for warning in warnings.iter().take(16) {
            preview_header.push_str(&format!(
                "\n{}",
                official_service::clip_preview(warning, 512)
            ));
        }
        if warnings.len() > 16 {
            preview_header.push_str("\nAdditional warnings are included in the receipt data.");
        }
    }
    let preview_budget = MAX_PREVIEW.saturating_sub(preview_header.len() + 1);
    let preview = if urls_redacted {
        json_preview(value, preview_budget)
    } else {
        official_service::clip_preview(&receipt_preview, preview_budget)
    };
    let request_id = value.get("request_id").cloned();
    let transcript = value.get("transcript_preview").cloned();
    let result_count = matches!(
        action,
        Action::List
            | Action::ListFiles
            | Action::ListVersions
            | Action::ListBatchFiles
            | Action::ListRuns
            | Action::Search
    )
    .then(|| result_count(value.get("response").unwrap_or(value)))
    .flatten();
    let small_response = if response_size <= MAX_PUBLIC_RESPONSE {
        std::mem::take(value)
    } else {
        json!({"truncated":true,"preview":preview})
    };
    let mut payload = json!({
        "provider_id":service.connection.provider_id,"provider":service.provider,"response":small_response,
        "execution_location":"vendor_cloud","local_workspace_automatically_available":false,
        "action":action,"outcome":outcome,"provider_outcome":facts.outcome,
        "pending":facts.pending,"resource_id":facts.resource_id,"provider_status":facts.provider_status,
        "request_id":request_id,"attachment_count":attachments.len(),"result_count":result_count,
        "response_received":true,
        "receipt_path":persisted.is_ok().then(||receipt_path.to_string_lossy().into_owned()),
        "persistence_warnings":warnings,"accounting_warning":accounting_warning,
        "safe_to_reexecute_automatically":false,"local_actions_executed":false
    });
    if let Some(transcript) = transcript {
        payload["transcript_preview"] = transcript;
    }
    let metadata = if let Some(observation) = observation {
        let (metadata, warning) = accounting::publish(observation).await?;
        if let Some(warning) = warning {
            preview_header.push_str(&format!("\n{warning}"));
            payload["accounting_warning"] = json!(warning);
        }
        metadata
    } else {
        BTreeMap::new()
    };
    Ok(ToolInvokeOutput::from_parts(
        format!("{} {family:?}", service.provider),
        summary,
        official_service::preview_with_header(&preview_header, &preview, MAX_PREVIEW),
        Some(payload),
        metadata,
        std::mem::take(attachments),
    ))
}

struct Facts {
    resource_id: Option<String>,
    provider_status: Option<String>,
    pending: bool,
    outcome: &'static str,
}

impl Facts {
    fn from_response(provider: &str, input: &ResourceInput, response: &Value) -> Self {
        let vendor = response.get("response").unwrap_or(response);
        let pending = pending(response);
        let done = vendor.get("done").and_then(Value::as_bool) == Some(true);
        let operation = if done {
            vendor.get("response").unwrap_or(vendor)
        } else {
            vendor
        };
        let terminal = terminal_event(vendor);
        let native = terminal
            .and_then(|event| event.get("response").or_else(|| event.get("interaction")))
            .unwrap_or(operation);
        let has_error = |value: &Value| value.get("error").is_some_and(|error| !error.is_null());
        let event_type = terminal
            .and_then(|event| event.get("type"))
            .and_then(Value::as_str);
        let status = if has_error(vendor)
            || has_error(native)
            || terminal.is_some_and(has_error)
            || matches!(
                event_type,
                Some("error" | "response.failed" | "interaction.failed")
            ) {
            Some("failed")
        } else if event_type == Some("response.incomplete") {
            Some("incomplete")
        } else {
            reported_status(native).or_else(|| done.then_some("completed"))
        };
        let resource_id = vendor
            .get("id")
            .or_else(|| vendor.get("name"))
            .or_else(|| native.get("id"))
            .or_else(|| native.get("name"))
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or_else(|| input.id.as_deref().map(|id| redact_urls(id).into_owned()));
        let outcome = match status {
            Some("failed" | "error" | "FAILED" | "JOB_STATE_FAILED" | "BATCH_STATE_FAILED") => {
                "failed"
            }
            Some("cancelled" | "canceled" | "JOB_STATE_CANCELLED" | "BATCH_STATE_CANCELLED") => {
                "cancelled"
            }
            Some("expired" | "JOB_STATE_EXPIRED" | "BATCH_STATE_EXPIRED") => "expired",
            Some("incomplete") => "incomplete",
            _ if pending => "pending",
            _ => match outcome::classify(provider, native, false) {
                Outcome::Failed => "failed",
                Outcome::Pending => "pending",
                Outcome::Refused => "refused",
                Outcome::Incomplete => "incomplete",
                _ if native.get("partial").and_then(Value::as_bool) == Some(true) => "incomplete",
                _ => "completed",
            },
        };
        Self {
            resource_id,
            provider_status: status.map(str::to_owned),
            pending: pending || outcome == "pending",
            outcome,
        }
    }
}

fn terminal_event(value: &Value) -> Option<&Value> {
    value.get("events")?.as_array()?.iter().rev().find(|event| {
        event.get("error").is_some_and(|error| !error.is_null())
            || matches!(
                event.get("type").and_then(Value::as_str),
                Some(
                    "error"
                        | "response.failed"
                        | "response.completed"
                        | "response.done"
                        | "response.incomplete"
                        | "interaction.failed"
                        | "interaction.completed"
                )
            )
    })
}

fn reported_status(value: &Value) -> Option<&str> {
    [
        value.get("status"),
        value.get("processing_status"),
        value.get("state"),
        value.pointer("/metadata/state"),
        value.get("stop_reason"),
    ]
    .into_iter()
    .flatten()
    .find_map(Value::as_str)
}

fn summary(family: Family, action: Action, outcome: &str) -> String {
    let operation = match action {
        Action::List
        | Action::ListBatchFiles
        | Action::ListFiles
        | Action::ListRuns
        | Action::ListVersions => "Resource listing",
        Action::Wait => "Provider task",
        Action::Upload | Action::AddPart => "File upload",
        Action::Download | Action::DownloadFile => "File download",
        Action::Results => "Batch results download",
        Action::Search => "Provider search",
        Action::Get
        | Action::GetFile
        | Action::GetItem
        | Action::GetBatch
        | Action::GetRun
        | Action::GetVersion
        | Action::Items => "Resource lookup",
        Action::Delete
        | Action::DeleteFile
        | Action::DeleteItem
        | Action::DeleteRun
        | Action::DeleteVersion => "Resource deletion",
        Action::Cancel | Action::CancelBatch | Action::CancelRun => "Cancellation",
        Action::Update | Action::UpdateFile => "Resource update",
        Action::Archive => "Resource archive",
        Action::AddFile => "File attachment",
        Action::ImportFile => "File import",
        Action::CreateBatch => "Batch creation",
        Action::CreateVersion => "Version creation",
        Action::CreateRun | Action::Run => "Run submission",
        Action::CreateEvent => "Event creation",
        Action::AddItems => "Item creation",
        Action::Complete => "Upload finalization",
        Action::Pause => "Pause request",
        Action::Unpause => "Resume request",
        Action::Validate => "Resource validation",
        Action::Create => match family {
            Family::Images => "Image generation",
            Family::Transcription => "Audio transcription",
            Family::Speech => "Speech generation",
            Family::Music => "Music generation",
            Family::Video => "Video generation",
            Family::Embeddings => "Embedding generation",
            Family::Moderation => "Moderation",
            Family::Tokens => "Token count",
            Family::Inference | Family::Tasks => "Inference",
            Family::Batches => "Batch creation",
            _ => "Resource creation",
        },
        Action::Events | Action::StreamEvents => "Event retrieval",
        Action::Compact => "Context compaction",
    };
    match outcome {
        "cancelled"
            if matches!(
                action,
                Action::Cancel | Action::CancelBatch | Action::CancelRun
            ) =>
        {
            "Provider operation cancelled".into()
        }
        "pending" => format!("{operation} pending. Retain the resource ID."),
        "partial_success" => format!("{operation} completed with local persistence warnings"),
        _ => format!("{operation} {outcome}"),
    }
}

fn result_count(value: &Value) -> Option<usize> {
    value.as_array().map(Vec::len).or_else(|| {
        [
            "data",
            "items",
            "results",
            "files",
            "batches",
            "fileSearchStores",
            "cachedContents",
        ]
        .into_iter()
        .find_map(|key| value.get(key)?.as_array().map(Vec::len))
    })
}

fn redact_public_urls(value: &mut Value) -> bool {
    match value {
        Value::Object(object) => {
            let mut redacted = false;
            for child in object.values_mut() {
                redacted |= redact_public_urls(child);
            }
            redacted
        }
        Value::Array(values) => {
            let mut redacted = false;
            for child in values {
                redacted |= redact_public_urls(child);
            }
            redacted
        }
        Value::String(text) => {
            if let Cow::Owned(redacted) = redact_urls(text) {
                *text = redacted;
                true
            } else {
                false
            }
        }
        _ => false,
    }
}

// Signed links can occur in structured URL fields or inside provider prose.
// Query and fragment credentials are retained only in the local receipt.
fn redact_urls(text: &str) -> Cow<'_, str> {
    let mut redacted = String::new();
    let mut start = 0;
    let mut cursor = 0;
    while let Some(offset) = text[cursor..].find("://") {
        let colon = cursor + offset;
        cursor = colon + 3;
        let Some(scheme) = ["https", "http"].into_iter().find_map(|scheme| {
            let index = colon.checked_sub(scheme.len())?;
            text.get(index..colon)?
                .eq_ignore_ascii_case(scheme)
                .then_some(index)
        }) else {
            continue;
        };
        let rest = &text[cursor..];
        let end = cursor
            + rest
                .find(|c: char| c.is_whitespace() || matches!(c, '<' | '>' | '"' | '\''))
                .unwrap_or(rest.len());
        let url = &text[cursor..end];
        if url.contains(['?', '#'])
            || url
                .split('/')
                .next()
                .is_some_and(|authority| authority.contains('@'))
        {
            redacted.push_str(&text[start..scheme]);
            redacted.push_str("[signed or credentialed URL omitted]");
            start = end;
        }
        cursor = end;
    }
    if start == 0 {
        Cow::Borrowed(text)
    } else {
        redacted.push_str(&text[start..]);
        Cow::Owned(redacted)
    }
}

fn json_preview(value: &Value, limit: usize) -> String {
    struct Preview {
        bytes: Vec<u8>,
        limit: usize,
    }
    impl io::Write for Preview {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            let count = bytes.len().min(self.limit - self.bytes.len());
            if count == 0 && !bytes.is_empty() {
                return Err(io::Error::other("preview reached its byte limit"));
            }
            self.bytes.extend_from_slice(&bytes[..count]);
            Ok(count)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut preview = Preview {
        bytes: Vec::new(),
        limit,
    };
    let clipped = serde_json::to_writer(&mut preview, value).is_err();
    let mut text = String::from_utf8_lossy(&preview.bytes).into_owned();
    if clipped {
        text.push_str("\n…[truncated]");
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gemini_completed_operation_with_error_has_failed_status_and_summary() {
        let value = json!({"response":{"name":"operations/video","done":true,"metadata":{"state":"JOB_STATE_RUNNING"},
            "error":{"code":13,"message":"render failed"}}});
        let facts = Facts::from_response("gemini", &ResourceInput::default(), &value);
        assert_eq!(facts.provider_status.as_deref(), Some("failed"));
        assert_eq!(facts.resource_id.as_deref(), Some("operations/video"));
        assert!(!facts.pending);
        assert_eq!(facts.outcome, "failed");
        assert_eq!(
            summary(Family::Operations, Action::Wait, facts.outcome),
            "Provider task failed"
        );
    }

    #[test]
    fn public_preview_strips_signed_urls_from_fields_and_text() {
        let mut value = json!({
            "url":"https://provider.example/file?X-Goog-Signature=private-query",
            "text":"See (HTTPS://provider.example/media?token=private-query) or https://provider.example/docs.",
        });
        redact_public_urls(&mut value);
        let preview = json_preview(&value, 4096);
        assert!(!preview.contains("private-query"));
        assert!(preview.contains("https://provider.example/docs."));
        assert!(preview.contains("[signed or credentialed URL omitted]"));
    }
}
