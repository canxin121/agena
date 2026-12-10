use agena_domain::{StructuredObject, ToolApiCall, ToolApiFunction};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;

use crate::{CatalogTool, ToolApiCatalog, render_compact_idl};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ToolApiResponse {
    pub title: String,
    pub summary: String,
    pub output_text: String,
    /// Execution tools whose complete live contract this response delivered.
    /// The session keeps these names while the response stays inside the
    /// current context, so compaction forgets them with the rest of the
    /// prefix. An empty list means the response taught no tool contract.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub helped_tools: Vec<String>,
}

/// The sole output that can cross from the protocol into execution. It has
/// no plugin identity, execution handle, permission verdict, or hook state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutionRequest {
    pub tool: String,
    pub input: StructuredObject,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolApiAction {
    Respond(ToolApiResponse),
    Execute(ExecutionRequest),
}

#[derive(Debug, Clone, thiserror::Error, PartialEq, Eq)]
#[error("{0}")]
pub struct ToolApiError(pub String);

impl ToolApiError {
    pub fn failure(&self) -> agena_failure::Failure {
        use agena_failure::*;
        Failure::new(
            FailureCode::new("tool_api.invalid_request"),
            FailureCategory::InvalidInput,
            FailureResponsibility::Caller,
            RetryDirective::CorrectInput,
            RecoveryDirective::None,
            FailureImpact::RequestRejected,
            UserPresentation::validated("tool_api.invalid_request", self.0.clone()),
        )
        .with_model_feedback(ModelFeedback::invalid_input().with_text(self.0.clone()))
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(untagged)]
pub(crate) enum StringBatch {
    One(#[schemars(length(min = 1))] String),
    Many(#[schemars(length(min = 1))] Vec<String>),
}

impl StringBatch {
    fn values(&self) -> Result<&[String], ToolApiError> {
        let values = match self {
            Self::One(value) => std::slice::from_ref(value),
            Self::Many(values) => values,
        };
        if values.is_empty() || values.iter().any(|value| value.trim().is_empty()) {
            return Err(ToolApiError(
                "selectors must contain at least one non-empty name".into(),
            ));
        }
        Ok(values)
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ListInput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    offset: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    limit: Option<u32>,
    /// One plugin id or a non-empty array of plugin ids, with OR semantics.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    plugin: Option<StringBatch>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct HelpInput {
    /// One exact execution-tool name or a non-empty array of exact names.
    tool: StringBatch,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(untagged)]
pub(crate) enum ToolCallInput {
    Object(serde_json::Map<String, Value>),
    JsonString(String),
}

impl ToolCallInput {
    fn into_value(self) -> Value {
        match self {
            Self::Object(input) => Value::Object(input),
            Self::JsonString(input) => Value::String(input),
        }
    }
}

/// Normalize the two supported wire representations of execution-tool arguments.
/// The resulting object still needs the selected tool's normal schema validation.
pub fn normalize_tool_call_input(
    tool: &str,
    input: Value,
) -> Result<serde_json::Map<String, Value>, ToolApiError> {
    let (input, encoded) = match input {
        Value::String(input) => (
            serde_json::from_str::<Value>(&input).map_err(|error| {
                ToolApiError(format!(
                    "tools_call `input` for tool `{tool}` contains invalid JSON in its string: {error}"
                ))
            })?,
            true,
        ),
        input => (input, false),
    };
    match input {
        Value::Object(input) => Ok(input),
        input => {
            let type_name = match input {
                Value::Null => "null",
                Value::Bool(_) => "boolean",
                Value::Number(_) => "number",
                Value::String(_) => "string",
                Value::Array(_) => "array",
                Value::Object(_) => unreachable!("object handled above"),
            };
            let requirement = if encoded {
                "when supplied as a JSON string, must decode to a JSON object"
            } else {
                "must be a JSON object or a JSON string encoding an object"
            };
            Err(ToolApiError(format!(
                "tools_call `input` for tool `{tool}` {requirement}; received a JSON {type_name}"
            )))
        }
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct CallInput {
    /// Exact execution-tool name from the live catalog; never a protocol function.
    #[schemars(length(min = 1))]
    tool: String,
    /// One complete JSON object, or a JSON string encoding that object, matching
    /// the execution tool's input contract after decoding.
    input: ToolCallInput,
}

fn parse<T: DeserializeOwned>(call: &ToolApiCall) -> Result<T, ToolApiError> {
    serde_json::from_value(Value::from(call.arguments.clone()))
        .map_err(|error| ToolApiError(format!("invalid {} arguments: {error}", call.function)))
}

fn page_rows<T>(
    rows: impl Iterator<Item = T>,
    offset: usize,
    limit: usize,
    render: impl Fn(T) -> String,
) -> (usize, Vec<String>) {
    let mut total = 0;
    let mut page = Vec::new();
    for row in rows {
        if total >= offset && page.len() < limit {
            page.push(render(row));
        }
        total += 1;
    }
    (total, page)
}

impl ToolApiCatalog {
    pub fn dispatch(&self, call: &ToolApiCall) -> Result<ToolApiAction, ToolApiError> {
        match call.function {
            ToolApiFunction::Call => {
                let input: CallInput = parse(call)?;
                let tool = input.tool.trim();
                if tool.is_empty()
                    || ToolApiFunction::from_function_name(tool).is_some()
                    || agena_domain::is_control_function_name(tool)
                    || tool.starts_with("agena.tools.")
                {
                    return Err(ToolApiError("tools_call.tool must name an execution tool; protocol and control functions cannot be invoked through tools_call".into()));
                }
                Ok(ToolApiAction::Execute(ExecutionRequest {
                    tool: tool.to_owned(),
                    input: StructuredObject::try_from(Value::Object(normalize_tool_call_input(
                        tool,
                        input.input.into_value(),
                    )?))
                    .map_err(ToolApiError)?,
                }))
            }
            ToolApiFunction::List | ToolApiFunction::PluginsList => {
                let input: ListInput = parse(call)?;
                let filters = input.plugin.as_ref().map(StringBatch::values).transpose()?;
                let offset = input.offset.unwrap_or(0) as usize;
                let limit = input.limit.unwrap_or(20).max(1) as usize;
                let matches = |id: &str| {
                    filters.is_none_or(|filters| {
                        filters.iter().any(|filter| {
                            id == filter.trim() || id.rsplit('.').next() == Some(filter.trim())
                        })
                    })
                };
                let (kind, total, page) = if call.function == ToolApiFunction::List {
                    let (total, page) = page_rows(
                        self.tools.iter().filter(|tool| matches(&tool.plugin_id)),
                        offset,
                        limit,
                        |tool| {
                            format!(
                                "- {} [{}] ({}): {}",
                                tool.name,
                                tool.tags.join(", "),
                                tool.plugin_id,
                                compact(&tool.summary)
                            )
                        },
                    );
                    ("tools", total, page)
                } else {
                    let (total, page) = page_rows(
                        self.plugins.iter().filter(|plugin| matches(&plugin.id)),
                        offset,
                        limit,
                        |plugin| {
                            format!(
                                "- {} [{}] (v{}): {} · {} tool(s)",
                                plugin.id,
                                plugin.tags.join(", "),
                                plugin.version,
                                compact(&plugin.summary),
                                plugin.tool_count
                            )
                        },
                    );
                    ("plugins", total, page)
                };
                let returned = page.len();
                let mut text = format!(
                    "Available {kind}: returned {returned} of {total} starting at offset {offset}.\n{}",
                    page.join("\n")
                );
                let next = offset.saturating_add(returned);
                if returned > 0 && next < total {
                    text.push_str(&format!(
                        "\nMore available: yes. Continue with `{}` using `offset: {next}`.",
                        call.function
                    ));
                } else {
                    text.push_str("\nMore available: no.");
                }
                if call.function == ToolApiFunction::PluginsList {
                    text.push_str(
                        "\nList a plugin's tools with `tools_list` and its `plugin` selector.",
                    );
                }
                Ok(ToolApiAction::Respond(ToolApiResponse {
                    title: format!("List {kind} · {returned}/{total}"),
                    summary: format!("Returned {returned} of {total} {kind}."),
                    output_text: text,
                    helped_tools: Vec::new(),
                }))
            }
            ToolApiFunction::Help => {
                let input: HelpInput = parse(call)?;
                let mut requested = std::collections::HashSet::new();
                let names = input
                    .tool
                    .values()?
                    .iter()
                    .map(|name| name.trim())
                    .filter(|name| requested.insert(*name))
                    .collect::<Vec<_>>();
                let mut outputs = Vec::new();
                let mut helped = Vec::new();
                let mut failures = 0usize;
                let mut resolved = std::collections::HashSet::new();
                for name in &names {
                    match self.resolve_tool(name) {
                        Some(tool) => {
                            if !resolved.insert(tool.canonical_name.as_str()) {
                                continue;
                            }
                            outputs.push(self.render_help(tool));
                            // Record the callable name the model must use, so a
                            // later tools_call that names the compact or
                            // canonical form both resolve to one taught tool.
                            helped.push(tool.name.clone());
                            if tool.canonical_name != tool.name {
                                helped.push(tool.canonical_name.clone());
                            }
                        }
                        None => {
                            let message = format!(
                                "Tool `{name}` is unavailable or ambiguous. Enumerate plugins_list, then tools_list for the owning plugin, and use an exact returned identifier."
                            );
                            if names.len() == 1 {
                                return Err(ToolApiError(message));
                            }
                            failures += 1;
                            outputs.push(message);
                        }
                    }
                }
                helped.sort();
                helped.dedup();
                let mut output_text = outputs.join("\n\n---\n\n");
                if !helped.is_empty() {
                    output_text.push_str(
                        "\n\nCall via tools_call(tool, input: object | JSON string); contracts are reusable.",
                    );
                }
                Ok(ToolApiAction::Respond(ToolApiResponse {
                    title: format!("Inspect {} tools", outputs.len()),
                    summary: format!(
                        "{} tool contracts returned · {failures} unavailable",
                        resolved.len()
                    ),
                    output_text,
                    helped_tools: helped,
                }))
            }
        }
    }

    fn render_help(&self, tool: &CatalogTool) -> String {
        let mut text = if tool.tags.is_empty() {
            format!("Tool: {}", tool.name)
        } else {
            format!("Tool: {} [{}]", tool.name, tool.tags.join(", "))
        };
        let summary = tool.summary.trim();
        if !summary.is_empty() {
            text.push('\n');
            text.push_str(summary);
        }
        if tool.plugin_id == "agena.shell" {
            let shell_tools = [
                ("exec", "wait"),
                ("spawn", "background"),
                ("watch", "monitor"),
                ("open", "interactive PTY"),
                ("read", "read output"),
                ("wait", "wait/progress"),
                ("write", "stdin"),
                ("stop", "kill tree"),
                ("signal", "signal"),
                ("list", "list jobs"),
                ("resize", "resize PTY"),
            ]
            .into_iter()
            .filter_map(|(action, purpose)| {
                let canonical = format!("agena.shell.{action}");
                self.tools
                    .iter()
                    .find(|tool| tool.canonical_name == canonical)
                    .map(|tool| format!("`{}` ({purpose})", tool.name))
            })
            .collect::<Vec<_>>();
            if !shell_tools.is_empty() {
                text.push_str(&format!(
                    "\nAvailable Shell tools: {}.",
                    shell_tools.join(", ")
                ));
            }
        }

        let input_contract = if has_meaningful_schema(&tool.input_schema) {
            Some(render_compact_idl(&tool.input_schema))
        } else {
            tool.input_usage
                .as_deref()
                .map(str::trim)
                .filter(|u| !u.is_empty())
                .map(str::to_owned)
        };
        if let Some(input_idl) = input_contract {
            text.push_str("\nInput:\n");
            text.push_str(&indent_block(&input_idl, "  "));
        }

        if !tool.output_schema.is_null() && has_meaningful_schema(&tool.output_schema) {
            let output_idl = render_compact_idl(&tool.output_schema);
            if output_idl != "{}" {
                text.push_str("\nOutput:\n");
                text.push_str(&indent_block(&output_idl, "  "));
            }
        }

        let help = tool.help.trim();
        if !help.is_empty() && help != summary {
            text.push_str("\nNotes:\n");
            text.push_str(help);
        }
        text
    }
}

fn compact(text: &str) -> String {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.chars().count() > 160 {
        format!("{}…", text.chars().take(159).collect::<String>())
    } else {
        text
    }
}

fn has_meaningful_schema(schema: &Value) -> bool {
    match schema {
        Value::Null => false,
        Value::Object(map) => !map.is_empty(),
        _ => true,
    }
}

fn indent_block(text: &str, prefix: &str) -> String {
    text.lines()
        .map(|line| {
            if line.is_empty() {
                String::new()
            } else {
                format!("{prefix}{line}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}
