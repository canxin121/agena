use agena_domain::mcp_elicitation::{McpElicitation, McpElicitationAction, McpElicitationReply};
use agena_domain::{UserInputOption, UserInputQuestion};
use agena_plugin_host::sdk::{host_api::AskUserResponse, schema_validation::CompiledSchema};
use serde_json::{Value, json};

use super::{AppError, CancellationToken, SessionManager};
use crate::part::AskUserToolInput;

const DECLINE: &str = "Decline";
const OPENED: &str = "Continue";
const ACCEPT: &str = "Accept";

impl SessionManager {
    /// Resolves a server-initiated MCP elicitation request within the active session.
    pub fn resolve_mcp_elicitation<'a>(
        &'a self,
        session: i64,
        call: i64,
        server: &'a str,
        request: McpElicitation,
        cancellation: CancellationToken,
    ) -> futures_util::future::BoxFuture<'a, Result<McpElicitationReply, AppError>> {
        Box::pin(self.resolve_mcp_elicitation_boxed(session, call, server, request, cancellation))
    }

    async fn resolve_mcp_elicitation_boxed(
        &self,
        session: i64,
        call: i64,
        server: &str,
        request: McpElicitation,
        cancellation: CancellationToken,
    ) -> Result<McpElicitationReply, AppError> {
        let (_, control) = self.live_tool(session, call)?;
        let reply = prompt_mcp_input(server, &request, |dialog, _: &'static str| {
            self.request_cancellable_host_user_input(session, call, dialog, &cancellation)
        })
        .await?;
        if cancellation.is_cancelled() || control.cancel.is_cancelled() {
            return Ok(McpElicitationReply::new(McpElicitationAction::Cancel));
        }
        Ok(reply)
    }
}

pub(super) async fn prompt_mcp_input<F>(
    source: &str,
    request: &McpElicitation,
    mut request_user: impl FnMut(AskUserToolInput, &'static str) -> F,
) -> Result<McpElicitationReply, AppError>
where
    F: std::future::Future<Output = Result<AskUserResponse, AppError>> + Send,
{
    match request {
        McpElicitation::Form {
            message,
            requested_schema,
        } => {
            let validator = CompiledSchema::new(requested_schema).map_err(AppError::Config)?;
            let mut invalid = None;
            let form = FormInput::new(requested_schema);
            loop {
                let dialog = form.dialog(source, message, requested_schema, invalid.as_deref());
                let response = request_user(dialog, "elicitation_dialog").await?;
                if response.cancelled || response.timed_out {
                    return Ok(McpElicitationReply::new(McpElicitationAction::Cancel));
                }
                if response.reply == DECLINE {
                    return Ok(McpElicitationReply::new(McpElicitationAction::Decline));
                }
                let content = match form.decode(&response.reply) {
                    Ok(content) => content,
                    Err(_) => {
                        invalid = Some("Enter a value in the requested JSON format.".into());
                        continue;
                    }
                };
                match validator.validate(&content) {
                    Ok(()) => {
                        return Ok(McpElicitationReply {
                            action: McpElicitationAction::Accept,
                            content: Some(content),
                        });
                    }
                    Err(error) => invalid = Some(error),
                }
            }
        }
        McpElicitation::Url { message, url, .. } => {
            let dialog = dialog(
                source,
                format!(
                    "{message}\n\n{url}\n\nOpen this address in your browser, then choose Continue."
                ),
                vec![choice(OPENED), choice(DECLINE)],
            );
            let response = request_user(dialog, "elicitation_url_dialog").await?;
            let action = if response.cancelled || response.timed_out {
                McpElicitationAction::Cancel
            } else if response.reply == OPENED {
                McpElicitationAction::Accept
            } else {
                McpElicitationAction::Decline
            };
            Ok(McpElicitationReply::new(action))
        }
        McpElicitation::DeviceAuth {
            message,
            verification_uri,
            user_code,
            verification_uri_complete,
            ..
        } => {
            let mut body = format!(
                "{message}\n\nUser code: {user_code}\nVerification URL: {verification_uri}"
            );
            if let Some(complete) = verification_uri_complete {
                body.push_str(&format!("\nDirect link: {complete}"));
            }
            body.push_str(
                "\n\nOpen the verification URL in your browser and enter the user code, then choose Continue.",
            );
            let dialog = dialog(source, body, vec![choice(OPENED), choice(DECLINE)]);
            let response = request_user(dialog, "elicitation_device_auth_dialog").await?;
            let action = if response.cancelled || response.timed_out {
                McpElicitationAction::Cancel
            } else if response.reply == OPENED {
                McpElicitationAction::Accept
            } else {
                McpElicitationAction::Decline
            };
            Ok(McpElicitationReply::new(action))
        }
    }
}

enum FormInput<'a> {
    Empty,
    Choice {
        name: &'a str,
        choices: Vec<(&'a str, &'a str)>,
    },
    Field {
        name: &'a str,
        schema: &'a Value,
    },
    Object,
}

impl<'a> FormInput<'a> {
    fn new(schema: &'a Value) -> Self {
        // OpenAI forms can use object-wide conditions or require keys that
        // aren't listed in properties. Let the user enter the whole object.
        if !schema.as_object().is_some_and(|object| {
            object.keys().all(|key| {
                matches!(
                    key.as_str(),
                    "$schema"
                        | "type"
                        | "title"
                        | "description"
                        | "properties"
                        | "required"
                        | "additionalProperties"
                )
            })
        }) {
            return Self::Object;
        }
        if let Some(properties) = schema["properties"].as_object() {
            if properties.is_empty()
                && schema
                    .get("required")
                    .is_none_or(|required| required.as_array().is_some_and(Vec::is_empty))
            {
                return Self::Empty;
            }
            if properties.len() == 1
                && let Some((name, field)) = properties.iter().next()
                && schema["required"] == json!([name])
            {
                if let Some(choices) = string_choices(field) {
                    return Self::Choice { name, choices };
                }
                return Self::Field {
                    name,
                    schema: field,
                };
            }
        }
        Self::Object
    }

    fn dialog(
        &self,
        server: &str,
        message: &str,
        schema: &Value,
        error: Option<&str>,
    ) -> AskUserToolInput {
        let (instruction, options) = match self {
            Self::Empty => (
                "Submit an empty form.".into(),
                vec![choice(ACCEPT), choice(DECLINE)],
            ),
            Self::Choice { name, choices } => (
                format!("Choose a value for {name}."),
                choices
                    .iter()
                    .map(|(label, _)| choice(label))
                    .chain([choice(DECLINE)])
                    .collect(),
            ),
            Self::Field { name, schema } if schema["type"] == "boolean" => (
                format!("Choose a value for {name}."),
                vec![choice("true"), choice("false"), choice(DECLINE)],
            ),
            Self::Field { name, schema } if schema["type"] == "string" => (
                format!(
                    "Enter {name}. You can quote the answer as a JSON string to preserve its exact text."
                ),
                vec![custom("Enter text"), choice(DECLINE)],
            ),
            Self::Field { name, .. } => (
                format!("Enter a JSON value for {name}."),
                vec![custom("Enter value"), choice(DECLINE)],
            ),
            Self::Object => (
                "Enter a JSON object.".into(),
                vec![custom("Enter JSON"), choice(DECLINE)],
            ),
        };
        let mut prompt = format!("{message}\n\n{instruction}");
        if matches!(self, Self::Field { .. } | Self::Object) {
            let preview = schema.to_string();
            prompt.push('\n');
            prompt.push_str(agena_domain::text::truncate_utf8_prefix(&preview, 8192).text);
            if preview.len() > 8192 {
                prompt.push('…');
            }
        }
        if let Some(error) = error {
            prompt.push_str("\n\n");
            prompt.push_str(agena_domain::text::truncate_utf8_prefix(error, 500).text);
        }
        dialog(server, prompt, options)
    }

    fn decode(&self, reply: &str) -> serde_json::Result<Value> {
        match self {
            Self::Empty => Ok(json!({})),
            Self::Choice { name, choices } => {
                let value = choices
                    .iter()
                    .find_map(|(label, value)| (*label == reply.trim()).then_some(value));
                Ok(json!({(*name): value}))
            }
            Self::Field { name, schema } => {
                let value = if schema["type"] == "string" {
                    Value::String(serde_json::from_str(reply).unwrap_or_else(|_| reply.to_owned()))
                } else {
                    serde_json::from_str(reply)?
                };
                Ok(json!({(*name): value}))
            }
            Self::Object => serde_json::from_str(reply),
        }
    }
}

fn string_choices(schema: &Value) -> Option<Vec<(&str, &str)>> {
    if schema["type"] != "string" {
        return None;
    }
    let variants = schema["enum"]
        .as_array()
        .or_else(|| schema["oneOf"].as_array())?;
    if variants.is_empty() || variants.len() > 7 {
        return None;
    }
    let mut choices = Vec::new();
    for option in variants {
        let value = option.as_str().or_else(|| option["const"].as_str())?;
        let label = option["title"].as_str().unwrap_or(value);
        if label.trim().is_empty()
            || label.trim() != label
            || label == DECLINE
            || choices.iter().any(|(candidate, _)| *candidate == label)
        {
            return None;
        }
        choices.push((label, value));
    }
    Some(choices)
}

fn dialog(server: &str, question: String, options: Vec<UserInputOption>) -> AskUserToolInput {
    AskUserToolInput {
        title: format!("MCP input from {server}"),
        kind: "ask_user".into(),
        body_markdown: String::new(),
        auto_resolution_ms: None,
        questions: vec![UserInputQuestion {
            header: "MCP".into(),
            question,
            options,
            multiple: false,
            allow_custom: false,
            optional: false,
        }],
    }
}

fn choice(label: &str) -> UserInputOption {
    UserInputOption {
        label: label.into(),
        description: String::new(),
        custom: false,
    }
}

fn custom(label: &str) -> UserInputOption {
    UserInputOption {
        custom: true,
        ..choice(label)
    }
}
