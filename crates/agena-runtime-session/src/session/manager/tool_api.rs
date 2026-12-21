//! Model protocol dispatch. Discovery reads a catalog projection and bypasses
//! execution dispatch, invocation hooks, effect checks, and plugin rendering.

use super::*;
use crate::session::kernel::KernelToolApiCall;
use crate::session::kernel::input::{
    TOOL_PREVIEW_BYTES,
    tool_result::{complete_preview, protocol_source},
};
use agena_domain::mcp_app_tools::CALL_MCP_APP_TOOL;
use agena_domain::{ContentId, StructuredField, StructuredObject, StructuredValue, ToolInvocation};
use agena_storage::kernel::{KernelReader, PromptEntry};
use agena_tool_api::{
    CatalogPlugin, CatalogTool, ToolApiAction, ToolApiCatalog, ToolApiError, ToolApiResponse,
};
use serde::Deserialize as _;
use serde_json::{Value, json};

const HELP_PAGE_BYTES: usize = 64 * 1024;
const HELP_REQUIRED: &str = "tool.help_required";

pub(super) async fn catalog(executor: &ToolExecutor) -> ToolApiCatalog {
    let tools = executor.available_execution_tools_async().await;
    let names = agena_runtime_tools::tool::execution_tool_names(&tools);
    let mut entries = tools
        .iter()
        .zip(names)
        .filter(|(tool, _)| tool.canonical_name() != CALL_MCP_APP_TOOL)
        .map(|(tool, name)| {
            let input_schema = tool.input_schema();
            CatalogTool {
                name,
                canonical_name: tool.canonical_name(),
                plugin_id: tool.plugin_full_name(),
                summary: tool.summary_text().unwrap_or_default().to_owned(),
                help: [
                    tool.before_help_text(),
                    tool.help_text(),
                    tool.after_help_text(),
                ]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join("\n\n"),
                tags: tool
                    .effective_tags()
                    .iter()
                    .map(ToString::to_string)
                    .collect(),
                input_usage: agena_runtime_tools::tool::definition::schema_usage_text(
                    &input_schema,
                ),
                input_examples: agena_runtime_tools::tool::definition::schema_example_texts(
                    &input_schema,
                ),
                input_schema,
                output_schema: tool.output_schema(),
            }
        })
        .collect::<Vec<_>>();
    entries.sort_by(|left, right| left.name.cmp(&right.name));
    let mut plugins = executor
        .plugin_manager()
        .plugins()
        .iter()
        .filter(|plugin| executor.plugin_is_enabled(&plugin.key()))
        .map(|plugin| {
            let id = plugin.key().to_string();
            CatalogPlugin {
                tool_count: entries.iter().filter(|tool| tool.plugin_id == id).count(),
                id,
                version: plugin.manifest.version.clone(),
                summary: plugin.manifest.summary.clone().unwrap_or_default(),
                help: plugin.manifest.help.clone().unwrap_or_default(),
                tags: plugin
                    .manifest
                    .tags
                    .iter()
                    .map(ToString::to_string)
                    .collect(),
            }
        })
        .collect::<Vec<_>>();
    plugins.sort_by(|left, right| left.id.cmp(&right.id));
    ToolApiCatalog {
        tools: entries,
        plugins,
    }
}

impl SessionManager {
    fn project_mcp_app_tools(
        &self,
        session: SessionId,
        executor: &ToolExecutor,
        catalog: &mut ToolApiCatalog,
    ) -> HashMap<String, uuid::Uuid> {
        let mut routes = HashMap::new();
        if !executor.mcp_tool_available(CALL_MCP_APP_TOOL) {
            return routes;
        }
        let mut used = catalog
            .tools
            .iter()
            .flat_map(|tool| [tool.name.clone(), tool.canonical_name.clone()])
            .collect::<std::collections::HashSet<_>>();
        for (part, app, tool) in self.mcp_app_views.tools(session.get()) {
            let alias = tool.alias(part);
            if !used.insert(alias.clone()) {
                continue;
            }
            let definition = &tool.definition;
            let name = definition.title.as_deref().unwrap_or(&definition.name);
            let input_schema = &definition.input_schema;
            catalog.tools.push(CatalogTool {
                name: alias.clone(),
                canonical_name: alias.clone(),
                plugin_id: "agena.mcp".into(),
                summary: format!("{name} (MCP App: {app})"),
                help: definition.description.clone().unwrap_or_default(),
                tags: vec!["mcp".into(), "execute".into(), "mutate".into()],
                input_usage: agena_runtime_tools::tool::definition::schema_usage_text(input_schema),
                input_examples: agena_runtime_tools::tool::definition::schema_example_texts(
                    input_schema,
                ),
                input_schema: input_schema.clone(),
                output_schema: definition.output_schema.clone().unwrap_or_default(),
            });
            routes.insert(alias, tool.id);
        }
        if !routes.is_empty() {
            catalog
                .tools
                .sort_by(|left, right| left.name.cmp(&right.name));
            if let Some(plugin) = catalog
                .plugins
                .iter_mut()
                .find(|plugin| plugin.id == "agena.mcp")
            {
                plugin.tool_count += routes.len();
            }
        }
        routes
    }

    pub(super) fn mcp_app_catalog_reminder(
        &self,
        executor: &ToolExecutor,
        control: &RunControl,
    ) -> Option<String> {
        (self.mcp_app_views.has_tools(control.session.get())
            && executor.mcp_tool_available(CALL_MCP_APP_TOOL))
        .then(|| {
            "<system-reminder>\nOpen MCP Apps in this session provide tools. Use `tools_list` with `plugin: \"mcp\"` to discover them and `tools_help` to read their inputs.\n</system-reminder>".to_owned()
        })
    }

    pub(super) async fn dispatch_tool_api(
        &self,
        protocol: KernelToolApiCall,
        executor: ToolExecutor,
        control: Arc<RunControl>,
        state: Arc<ExecutionState>,
        model: ModelRef,
    ) -> Result<super::runaway_guard::ToolStepOutcome, AppError> {
        let protocol_fn_name =
            super::runaway_guard::protocol_fn_label(protocol.call.function).to_owned();
        if control.cancel.is_cancelled() {
            return Err(AppError::Cancelled);
        }
        let action = match protocol.error {
            Some(error) => Err(error),
            None => {
                let catalog = if protocol.call.function == agena_domain::ToolApiFunction::Call {
                    ToolApiCatalog::default()
                } else {
                    let mut catalog = catalog(&executor).await;
                    self.project_mcp_app_tools(control.session, &executor, &mut catalog);
                    catalog
                };
                if protocol.call.function == agena_domain::ToolApiFunction::Help {
                    help_page(&catalog, &protocol.call).map(ToolApiAction::Respond)
                } else {
                    catalog.dispatch(&protocol.call)
                }
            }
        };
        let response = match action {
            Ok(ToolApiAction::Execute(request)) => {
                let mut catalog = catalog(&executor).await;
                let app_routes =
                    self.project_mcp_app_tools(control.session, &executor, &mut catalog);
                // The model may run a tool only after its complete live
                // contract entered the current context through tools_help.
                // A context that lost that help (compaction) must re-read it,
                // so the rejection teaches the contract instead of running a
                // tool whose input the model can only guess at.
                if self
                    .tool_help_required(
                        &request.tool,
                        protocol.tool.session_id(),
                        protocol.tool.round_id(),
                        &catalog,
                    )
                    .await
                {
                    // The rejection itself carries the live contract, so the
                    // model leaves this result knowing how to call the tool.
                    let help = single_help(&catalog, &request.tool).ok();
                    let (response, failure) = tool_help_required_response(&request.tool, help);
                    let fp = super::runaway_guard::fingerprint_json(
                        &serde_json::json!({"tool": &request.tool, "code": "tool_help_required"}),
                    );
                    complete_protocol_response_with_failure(protocol.tool, response, failure)
                        .await?;
                    return Ok(
                        super::runaway_guard::ToolStepOutcome::from_protocol_outcome(
                            request.tool,
                            true,
                            Some("tool_help_required"),
                            fp,
                        ),
                    );
                }
                // This is the only crossing into plugin execution. From here
                // on, the executor sees solely the target and its own input.
                let executed_tool_name = request.tool.clone();
                let invocation = match app_routes.get(&request.tool) {
                    Some(target) => ToolInvocation::new(
                        CALL_MCP_APP_TOOL,
                        StructuredObject {
                            fields: vec![
                                StructuredField {
                                    name: "target".into(),
                                    value: StructuredValue::Text {
                                        value: target.to_string(),
                                    },
                                },
                                StructuredField {
                                    name: "arguments".into(),
                                    value: StructuredValue::Object {
                                        fields: request.input.fields,
                                    },
                                },
                            ],
                        },
                    ),
                    None => ToolInvocation::new(request.tool, request.input),
                };
                let result = self
                    .execute_tool(
                        protocol.tool,
                        invocation,
                        executor,
                        control,
                        state,
                        super::media::MediaTarget::Provider(model),
                        None,
                    )
                    .await?;
                return Ok(super::runaway_guard::ToolStepOutcome::from_tool_result(
                    executed_tool_name,
                    &result,
                ));
            }
            Ok(ToolApiAction::Respond(response)) => Ok(response),
            Err(error) => Err(error),
        };
        let outcome = match &response {
            Ok(resp) => super::runaway_guard::ToolStepOutcome::from_protocol_outcome(
                protocol_fn_name,
                false,
                None,
                super::runaway_guard::fingerprint_json(&serde_json::Value::String(
                    resp.output_text.clone(),
                )),
            ),
            Err(error) => super::runaway_guard::ToolStepOutcome::from_protocol_outcome(
                protocol_fn_name,
                true,
                Some("tool_api.invalid_request"),
                super::runaway_guard::fingerprint_json(&serde_json::Value::String(error.0.clone())),
            ),
        };
        complete_protocol_response(protocol.tool, response).await?;
        Ok(outcome)
    }

    /// Execution tools whose complete help is inside the context the model
    /// held when it produced this round's calls.
    ///
    /// Context, not transcript history, decides "the model knows this tool":
    /// the round's frozen input is exactly what the model could still see, so
    /// a compaction checkpoint that cut an earlier `tools_help` response also
    /// removes it here. Both a help response and a help-gate rejection can
    /// teach a tool when its whole contract fits in the frozen projection.
    pub(super) async fn helped_tools_in_context(
        &self,
        session: SessionId,
        round: agena_storage::kernel::RoundId,
    ) -> Vec<String> {
        let facts = match self.kernel().reader.prompt_of(round).await {
            Ok(facts) => facts,
            Err(error) => {
                tracing::warn!(
                    session = session.get(),
                    diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                        "read the current prompt window for tool help state",
                        &error,
                    ),
                    "tool help gate cannot read the current context; treating no help as established"
                );
                return Vec::new();
            }
        };
        if facts.metadata.id != session {
            return Vec::new();
        }
        // A response records the compact and canonical spelling of every tool
        // it rendered; both resolve to one taught tool here. A name that has
        // since disappeared from the catalog cannot be executed anyway.
        let mut helped = std::collections::BTreeSet::<String>::new();
        for entry in &facts.entries {
            let Some(tool) = entry.tool.as_ref() else {
                continue;
            };
            let Some(result) = tool.result.as_ref() else {
                continue;
            };
            let function = agena_domain::ToolApiFunction::from_function_name(&tool.call.name);
            let taught = match (tool.phase, function) {
                (ToolPhase::Succeeded, Some(agena_domain::ToolApiFunction::Help)) => true,
                (ToolPhase::Failed, Some(agena_domain::ToolApiFunction::Call)) => {
                    result["failure"]["code"].as_str() == Some(HELP_REQUIRED)
                }
                _ => false,
            };
            let response = &result["tool_api_response"];
            let Some(names) = response.get("helped_tools").and_then(Value::as_array) else {
                continue;
            };
            if taught
                && (contract_delivered(result, entry.entry.id, &facts.sources)
                    || (entry.entry.origin_session_id == session
                        && paged_contract_delivered(
                            &self.kernel().reader,
                            session,
                            entry.entry.id,
                            result,
                            &facts.entries,
                            &facts.sources,
                        )
                        .await))
            {
                helped.extend(names.iter().filter_map(Value::as_str).map(str::to_owned));
            }
        }
        helped.into_iter().collect()
    }

    /// Why `tool` must not run yet, or `None` when its help is established or
    /// the gate does not apply.
    ///
    /// The gate only covers tools that exist in this session's catalog: an
    /// unknown name keeps its ordinary `tools_call` failure, and a tool that
    /// cannot be taught (no help response for it) keeps whatever error it
    /// produces on its own.
    async fn tool_help_required(
        &self,
        tool: &str,
        session: SessionId,
        round: agena_storage::kernel::RoundId,
        catalog: &ToolApiCatalog,
    ) -> bool {
        catalog.resolve_tool(tool).is_some()
            && !self
                .helped_tools_in_context(session, round)
                .await
                .iter()
                .any(|name| name == tool)
    }
}

fn contract_delivered(result: &Value, entry: EntryId, sources: &[ContentStreamView]) -> bool {
    match result["tool_api_response"]["output_text"].as_str() {
        Some(text) if !text.trim().is_empty() => text.len() <= TOOL_PREVIEW_BYTES,
        _ => {
            let sources = sources
                .iter()
                .filter(|head| head.entry == entry)
                .collect::<Vec<_>>();
            protocol_source(result, &sources).is_some_and(complete_preview)
        }
    }
}

async fn paged_contract_delivered(
    reader: &KernelReader,
    session: SessionId,
    entry: EntryId,
    result: &Value,
    entries: &[PromptEntry],
    sources: &[ContentStreamView],
) -> bool {
    let Some(content) = result
        .get("tool_api_content")
        .and_then(|id| ContentId::deserialize(id).ok())
    else {
        return false;
    };
    let Some(head) = sources.iter().find(|head| {
        head.id == content
            && head.entry == entry
            && head.kind == agena_domain::ContentKind::Text
            && head.state == agena_storage::kernel::CaptureState::Complete
            && head.capture_error.is_none()
            && head.capture_loss.committed_packets == 0
            && head.retained_start == 0
            && head.committed > TOOL_PREVIEW_BYTES as u64
    }) else {
        return false;
    };
    let mut pages = entries
        .iter()
        .filter(|candidate| {
            candidate.entry.origin_session_id == session && candidate.entry.id > entry
        })
        .filter_map(|candidate| contract_page(candidate, session, head))
        .collect::<Vec<_>>();
    if head
        .committed
        .div_ceil(super::transcript::READ_ENTRY_BYTES as u64)
        > pages.len() as u64
    {
        return false;
    }
    pages.sort_unstable_by_key(|(start, _)| *start);
    let mut covered = 0;
    for (start, text) in pages {
        if start > covered {
            return false;
        }
        let end = start + text.len() as u64;
        if end <= covered {
            continue;
        }
        let cursor = TextCursor {
            content,
            epoch: head.epoch,
            offset: start,
        };
        if reader
            .text_range_at(session, head, Some(cursor), text.len())
            .await
            .is_ok_and(|range| range.start == start && range.bytes == text.as_bytes())
        {
            covered = end;
            if covered == head.committed {
                return true;
            }
        }
    }
    false
}

fn contract_page<'a>(
    candidate: &'a PromptEntry,
    session: SessionId,
    head: &ContentStreamView,
) -> Option<(u64, &'a str)> {
    let tool = candidate.tool.as_ref()?;
    let result = tool.result.as_ref()?;
    if tool.execution_kind != ToolExecutionKind::Runtime
        || tool.phase != ToolPhase::Succeeded
        || result.pointer("/invocation/plugin_name")?.as_str()? != "agena.session"
        || !matches!(
            result.pointer("/invocation/name")?.as_str()?,
            "read" | "session.read" | "agena.session.read" | "agena_session_read"
        )
    {
        return None;
    }
    let payload = result.pointer("/raw_output/payload")?;
    let [page] = payload.get("entries")?.as_array()?.as_slice() else {
        return None;
    };
    if payload["session_id"].as_i64()? != session.get()
        || payload["anchor_entry_id"].as_i64()? != head.entry.get()
        || page["entry_id"].as_i64()? != head.entry.get()
        || ContentId::deserialize(&page["content_id"]).ok()? != head.id
        || page["format"].as_str()? != "plain"
    {
        return None;
    }
    let start = page["byte_offset"].as_u64()?;
    let text = page["text"].as_str()?;
    if text.is_empty() || text.len() > super::transcript::READ_ENTRY_BYTES {
        return None;
    }
    let end = start.checked_add(text.len() as u64)?;
    let more = end < head.committed;
    (end <= head.committed
        && page["has_more"].as_bool()? == more
        && page["next_byte_offset"] == json!(more.then_some(end)))
    .then_some((start, text))
}

fn single_help(catalog: &ToolApiCatalog, name: &str) -> Result<ToolApiResponse, ToolApiError> {
    let call = agena_domain::ToolApiCall {
        function: agena_domain::ToolApiFunction::Help,
        arguments: StructuredObject {
            fields: vec![StructuredField {
                name: "tool".into(),
                value: StructuredValue::Text {
                    value: name.to_owned(),
                },
            }],
        },
    };
    match catalog.dispatch(&call)? {
        ToolApiAction::Respond(response) => Ok(response),
        ToolApiAction::Execute(_) => unreachable!("help always returns a contract"),
    }
}

fn help_page(
    catalog: &ToolApiCatalog,
    call: &agena_domain::ToolApiCall,
) -> Result<ToolApiResponse, ToolApiError> {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Request {
        tool: Names,
    }
    #[derive(serde::Deserialize)]
    #[serde(untagged)]
    enum Names {
        One(String),
        Batch(Vec<String>),
    }
    let input: Request = serde_json::from_value(Value::from(&call.arguments))
        .map_err(|error| ToolApiError(format!("invalid tools_help arguments: {error}")))?;
    let names = match input.tool {
        Names::One(name) => return single_help(catalog, &name),
        Names::Batch(names) => names,
    };
    if names.is_empty() || names.iter().any(|name| name.trim().is_empty()) {
        return Err(ToolApiError(
            "selectors must contain at least one non-empty name".into(),
        ));
    }
    if names.len() == 1 {
        return single_help(catalog, &names[0]);
    }

    let mut response = ToolApiResponse {
        title: format!("Inspect {} tools", names.len()),
        summary: String::new(),
        output_text: String::new(),
        helped_tools: Vec::new(),
    };
    let separator = "\n\n---\n\n";
    let mut delivered = 0;
    let mut unavailable = 0;
    let mut next = names.len();
    for (index, name) in names.iter().enumerate() {
        let (text, taught) = match single_help(catalog, name) {
            Ok(help) if help.output_text.len() <= TOOL_PREVIEW_BYTES - 512 => {
                (help.output_text, help.helped_tools)
            }
            Ok(_) => (
                format!(
                    "The contract for `{}` exceeds this page's budget. Request it by itself with tools_help.",
                    agena_domain::text::truncate_utf8_prefix(name, 160).text
                ),
                Vec::new(),
            ),
            Err(error) => (error.to_string(), Vec::new()),
        };
        if !response.output_text.is_empty() {
            // Leave space for the request needed to continue. A contract
            // larger than the inline page can be delivered whole on its own.
            if response.output_text.len() + separator.len() + text.len() > HELP_PAGE_BYTES - 512 {
                next = index;
                break;
            }
            response.output_text.push_str(separator);
        }
        if taught.is_empty() {
            unavailable += 1;
        } else {
            delivered += 1;
        }
        response.output_text.push_str(&text);
        response.helped_tools.extend(taught);
    }
    if next < names.len() {
        let first = agena_domain::text::truncate_utf8_prefix(&names[next], 160).text;
        response.output_text.push_str(&format!(
            "\n\nMore contracts are available. Call tools_help again with the remaining names from the original tool list starting at item {} (`{first}`).", next + 1,
        ));
    }
    response.summary =
        format!("{delivered} tool contracts returned · {unavailable} unavailable on this page");
    response.helped_tools.sort_unstable();
    response.helped_tools.dedup();
    Ok(response)
}

/// Teach the live contract in the same result as the gate rejection.
fn tool_help_required_response(
    tool: &str,
    help: Option<ToolApiResponse>,
) -> (ToolApiResponse, agena_failure::Failure) {
    let reason = format!(
        "The tool `{tool}` has not been read in the current context, so the call was blocked."
    );
    let (output_text, helped_tools) = help
        .map(|help| (help.output_text, help.helped_tools))
        .unwrap_or_default();
    let failure = agena_failure::Failure::new(
        agena_failure::FailureCode::new(HELP_REQUIRED),
        agena_failure::FailureCategory::InvalidInput,
        agena_failure::FailureResponsibility::Caller,
        agena_failure::RetryDirective::CorrectInput,
        agena_failure::RecoveryDirective::None,
        agena_failure::FailureImpact::RequestRejected,
        agena_failure::UserPresentation::validated(HELP_REQUIRED, &reason),
    )
    .with_model_feedback(agena_failure::ModelFeedback::invalid_input().with_text(&reason));
    (
        ToolApiResponse {
            title: format!("Tool help required · {tool}"),
            summary: format!("`{tool}` was blocked until its help is read in the current context."),
            output_text,
            // This rejection teaches a contract without a tools_help call, so
            // the taught name counts exactly like a real help response.
            helped_tools,
        },
        failure,
    )
}

pub(super) async fn complete_protocol_response(
    tool: ToolHandle,
    response: Result<ToolApiResponse, ToolApiError>,
) -> Result<(), AppError> {
    match response {
        Ok(response) => complete_taught_response(tool, response, None).await,
        Err(error) => {
            let failure = error.failure();
            let result = ToolResult {
                phase: ToolPhase::Failed,
                value: json!({
                    "failure": failure, "error": agena_failure::UserProblem::from(&failure),
                    "model_failure": crate::error::tool_model_failure(&failure, false, None),
                }),
            };
            let command = RequestId::new();
            persist(|| tool.complete(command, result.clone()))
                .await
                .map_err(kernel_error)?;
            Ok(())
        }
    }
}

/// Complete a tools_call rejected by the help gate: the response text is the
/// model's correction, and the structured failure keeps the transcript honest.
async fn complete_protocol_response_with_failure(
    tool: ToolHandle,
    response: ToolApiResponse,
    failure: agena_failure::Failure,
) -> Result<(), AppError> {
    complete_taught_response(tool, response, Some(failure)).await
}

async fn complete_taught_response(
    tool: ToolHandle,
    mut response: ToolApiResponse,
    failure: Option<agena_failure::Failure>,
) -> Result<(), AppError> {
    let mut content = None;
    let pageable = response.output_text.len() > TOOL_PREVIEW_BYTES;
    if response.output_text.len() > HELP_PAGE_BYTES {
        let id = tool.id().get().to_string();
        let command = request_key("tool-api-response", &id);
        let source = persist(|| tool.begin_text(command))
            .await
            .map_err(kernel_error)?
            .value;
        super::results::append_text_chunks(&source, &response.output_text)
            .await
            .map_err(kernel_error)?;
        let seal = request_key("tool-api-response-sealed", &id);
        persist(|| source.finish(seal))
            .await
            .map_err(kernel_error)?;
        content = Some(source.id());
        response.output_text.clear();
    }
    let (phase, mut value) = match failure {
        Some(failure) => {
            let mut model = crate::error::tool_model_failure(&failure, false, None);
            model["next_step"] = if response.helped_tools.is_empty() {
                json!("Request the live contract with tools_help before retrying.")
            } else if pageable {
                json!("Read the saved contract with session.read before retrying.")
            } else {
                json!(
                    "Use the live contract included with this result to correct or retry the call."
                )
            };
            (
                ToolPhase::Failed,
                json!({
                    "title": response.title,
                    "summary": response.summary,
                    "tool_api_response": response,
                    "failure": failure,
                    "error": agena_failure::UserProblem::from(&failure),
                    "model_failure": model,
                }),
            )
        }
        None => (
            ToolPhase::Succeeded,
            json!({"title": response.title, "summary": response.summary, "tool_api_response": response}),
        ),
    };
    if let Some(content) = content {
        value["tool_api_content"] = json!(content);
    }
    let result = ToolResult { phase, value };
    let command = RequestId::new();
    persist(|| tool.complete(command, result.clone()))
        .await
        .map_err(kernel_error)?;
    Ok(())
}

#[cfg(test)]
mod tests;
