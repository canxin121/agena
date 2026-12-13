use std::collections::{BTreeMap, HashSet};

use agena_domain::{
    EXTERNAL_AGENT_URL_INPUT_KIND, EXTERNAL_AGENT_URL_OPEN_OPTION,
    external_agent_authorization_url, text::truncate_utf8_prefix,
};
use agena_plugin_host::sdk::schema_validation::CompiledSchema;
use serde_json::{Map, Number};

use super::*;

pub(in crate::session::manager) const FORM_INPUT_KIND: &str = "external_agent_form";
const FORM_TOOL: &str = "external_agent_input";
const URL_TOOL: &str = "external_agent_authorization";
const MAX_FORM_SCHEMA_BYTES: usize = 64 * 1024;
const MAX_PATTERN_BYTES: usize = 256;

impl ExternalTurn {
    pub(super) async fn interaction_agent_label(&self, params: &Value) -> String {
        if let Some(session) = params["sessionId"].as_str()
            && let Some(child) = self.native_child_label(session).await
        {
            return format!("{} · {child}", self.agent.label());
        }
        self.agent.label().to_owned()
    }

    pub(super) async fn request_elicitation(
        &self,
        params: &Value,
        withdrawal: &CancellationToken,
    ) -> Result<Option<Value>, AppError> {
        match params["mode"].as_str() {
            Some("form") => self.request_form(params, withdrawal).await,
            Some("url") => self.request_url(params, withdrawal).await,
            _ => Ok(None),
        }
    }

    async fn request_form(
        &self,
        params: &Value,
        withdrawal: &CancellationToken,
    ) -> Result<Option<Value>, AppError> {
        let agent_label = self.interaction_agent_label(params).await;
        let Some((input, form)) = form_input(params, &agent_label) else {
            return Ok(None);
        };
        if withdrawal.is_cancelled() || self.control.cancel.is_cancelled() {
            return Ok(Some(json!({"action": "cancel"})));
        }
        let title = input.title.clone();
        let tool = self
            .begin_tool(
                FORM_TOOL.into(),
                json!({
                    "agent": self.agent,
                    "tool_call_id": params["toolCallId"],
                    "schema": params["requestedSchema"],
                }),
            )
            .await?;
        let answer = match self
            .manager
            .request_input_for_tool(
                &tool,
                &self.control,
                RequestId::new(),
                input,
                Some(withdrawal),
            )
            .await
        {
            Ok(answer) => answer,
            Err(error) => {
                let outcome = ToolResult {
                    phase: ToolPhase::Cancelled,
                    value: json!({"title": title, "summary": "Question cancelled"}),
                };
                let command = RequestId::new();
                let _ = persist(|| tool.complete(command, outcome.clone())).await;
                return Err(error);
            }
        };
        let (result, phase, summary) = if withdrawal.is_cancelled()
            || self.control.cancel.is_cancelled()
            || answer.timed_out
        {
            (
                json!({"action": "cancel"}),
                ToolPhase::Cancelled,
                "Question cancelled",
            )
        } else if answer.cancelled {
            (
                json!({"action": "decline"}),
                ToolPhase::Cancelled,
                "Question declined",
            )
        } else {
            (
                json!({"action": "accept", "content": form.content(&answer.answers)?}),
                ToolPhase::Succeeded,
                "Question answered",
            )
        };
        let outcome = ToolResult {
            phase,
            value: json!({"title": title, "summary": summary}),
        };
        let command = RequestId::new();
        persist(|| tool.complete(command, outcome.clone()))
            .await
            .map_err(kernel_error)?;
        Ok(Some(result))
    }

    async fn request_url(
        &self,
        params: &Value,
        withdrawal: &CancellationToken,
    ) -> Result<Option<Value>, AppError> {
        let agent_label = self.interaction_agent_label(params).await;
        let Some(input) = url_input(params, &agent_label) else {
            return Ok(None);
        };
        if withdrawal.is_cancelled() || self.control.cancel.is_cancelled() {
            return Ok(Some(json!({"action": "cancel"})));
        }

        let title = input.title.clone();
        let audit_host = params["url"]
            .as_str()
            .and_then(external_agent_authorization_url)
            .and_then(|url| url.host_str().map(str::to_owned));
        let tool = self
            .begin_tool(
                URL_TOOL.into(),
                json!({
                    "agent": self.agent,
                    "elicitation_id": elicitation_id(params),
                    "host": audit_host,
                }),
            )
            .await?;
        let answer = match self
            .manager
            .request_input_for_tool(
                &tool,
                &self.control,
                RequestId::new(),
                input,
                Some(withdrawal),
            )
            .await
        {
            Ok(answer) => answer,
            Err(error) => {
                let outcome = ToolResult {
                    phase: ToolPhase::Cancelled,
                    value: json!({"title": title, "summary": "Authorization cancelled"}),
                };
                let command = RequestId::new();
                let _ = persist(|| tool.complete(command, outcome.clone())).await;
                return Err(error);
            }
        };
        let action = if answer.timed_out
            || withdrawal.is_cancelled()
            || self.control.cancel.is_cancelled()
        {
            "cancel"
        } else if !answer.cancelled && answer.reply == EXTERNAL_AGENT_URL_OPEN_OPTION {
            "accept"
        } else {
            "decline"
        };
        let (phase, summary) = match action {
            "accept" => (ToolPhase::Succeeded, "Authorization page accepted"),
            "cancel" => (ToolPhase::Cancelled, "Authorization cancelled"),
            _ => (ToolPhase::Cancelled, "Authorization declined"),
        };
        let outcome = ToolResult {
            phase,
            value: json!({"title": title, "summary": summary}),
        };
        let command = RequestId::new();
        persist(|| tool.complete(command, outcome.clone()))
            .await
            .map_err(kernel_error)?;
        Ok(Some(json!({"action": action})))
    }

    pub(super) async fn complete_url_elicitation(&self) -> Result<(), AppError> {
        if self.control.cancel.is_cancelled() {
            return Ok(());
        }
        let tool = self
            .begin_tool(URL_TOOL.into(), json!({"agent": self.agent}))
            .await?;
        let outcome = ToolResult {
            phase: ToolPhase::Succeeded,
            value: json!({
                "title": format!("{} · Authorization", self.agent.label()),
                "summary": "Authorization completed"
            }),
        };
        let command = RequestId::new();
        persist(|| tool.complete(command, outcome.clone()))
            .await
            .map_err(kernel_error)?;
        Ok(())
    }
}

pub(super) fn elicitation_id(params: &Value) -> Option<&str> {
    params["elicitationId"]
        .as_str()
        .filter(|id| !id.is_empty() && id.len() <= 4096)
}

pub(super) fn form_input(
    params: &Value,
    agent_label: &str,
) -> Option<(crate::part::AskUserToolInput, Form)> {
    let schema = &params["requestedSchema"];
    let message = bounded_message(params)?;
    let form = Form::parse(schema).ok()?;
    let input = crate::part::AskUserToolInput {
        title: format!(
            "{agent_label} · {}",
            label(schema, "title").unwrap_or("Question")
        ),
        body_markdown: message,
        kind: FORM_INPUT_KIND.into(),
        questions: form.questions(),
        auto_resolution_ms: None,
    };
    Some((input, form))
}

pub(super) fn url_input(
    params: &Value,
    agent_label: &str,
) -> Option<crate::part::AskUserToolInput> {
    let address = external_agent_authorization_url(params["url"].as_str()?)?;
    let message = bounded_message(params)?;
    Some(crate::part::AskUserToolInput {
        title: format!("{agent_label} · Authorization"),
        body_markdown: message,
        kind: EXTERNAL_AGENT_URL_INPUT_KIND.into(),
        questions: vec![UserInputQuestion {
            header: String::new(),
            question: address.to_string(),
            options: vec![option(EXTERNAL_AGENT_URL_OPEN_OPTION, "", false)],
            multiple: false,
            allow_custom: false,
            optional: false,
        }],
        auto_resolution_ms: None,
    })
}

fn bounded_message(params: &Value) -> Option<String> {
    let message = params["message"].as_str()?;
    Some(truncate_utf8_prefix(message, 8192).text.to_owned())
}

impl SessionManager {
    pub(in crate::session::manager) async fn validate_external_agent_form_reply(
        &self,
        session: SessionId,
        tool: ToolId,
        answers: &BTreeMap<String, Vec<String>>,
    ) -> Result<(), AppError> {
        let tool = self
            .kernel()
            .reader
            .tool(session, tool)
            .await
            .map_err(kernel_error)?;
        if tool.call.name == FORM_TOOL {
            Form::parse(&tool.call.input["schema"])?.content(answers)?;
        }
        Ok(())
    }
}

pub(super) struct Form {
    fields: Vec<Field>,
    validator: CompiledSchema,
}

struct Field {
    name: String,
    question: UserInputQuestion,
    input: Input,
}

enum Input {
    Text,
    Integer,
    Number,
    Boolean,
    Choice(ChoiceField),
}

struct ChoiceField {
    choices: Vec<String>,
    custom: Option<CustomCompanion>,
}

struct CustomCompanion {
    field_name: String,
    sentinel_choice: Option<String>,
}

struct ParsedField {
    field: Field,
    required: bool,
    title: Option<String>,
    description: Option<String>,
    custom_answer_target: Option<String>,
}

impl Form {
    fn parse(schema: &Value) -> Result<Self, AppError> {
        if !schema.is_object() || !(schema["type"].is_null() || schema["type"] == "object") {
            return Err(invalid_schema());
        }
        if serde_json::to_vec(schema)
            .map(|bytes| bytes.len())
            .unwrap_or(usize::MAX)
            > MAX_FORM_SCHEMA_BYTES
        {
            return Err(invalid_schema());
        }
        let required: Vec<String> = if schema["required"].is_null() {
            Vec::new()
        } else {
            serde_json::from_value(schema["required"].clone()).map_err(|_| invalid_schema())?
        };
        let empty = Map::new();
        let properties = if schema["properties"].is_null() {
            &empty
        } else {
            schema["properties"]
                .as_object()
                .ok_or_else(invalid_schema)?
        };
        if required.iter().any(|key| !properties.contains_key(key)) {
            return Err(invalid_schema());
        }
        let mut parsed = Vec::with_capacity(properties.len());
        let mut validation_properties = Map::new();
        for (name, property) in properties {
            let is_required = required.contains(name);
            let (field, rules) = Field::parse(name, property, is_required)?;
            validation_properties.insert(name.clone(), rules);
            parsed.push(ParsedField {
                field,
                required: is_required,
                title: label(property, "title").map(str::to_owned),
                description: label(property, "description").map(str::to_owned),
                custom_answer_target: custom_answer_target(property),
            });
        }
        let fields = fold_custom_companions(parsed);
        let validator = CompiledSchema::new(&json!({
            "type": "object", "properties": validation_properties, "required": required,
        }))
        .map_err(AppError::Config)?;
        Ok(Self { fields, validator })
    }

    fn questions(&self) -> Vec<UserInputQuestion> {
        if self.fields.is_empty() {
            return vec![UserInputQuestion {
                header: String::new(),
                question: "Continue?".into(),
                options: vec![option("Continue", "", false)],
                multiple: false,
                allow_custom: false,
                optional: false,
            }];
        }
        self.fields
            .iter()
            .map(|field| field.question.clone())
            .collect()
    }

    pub(super) fn content(
        &self,
        answers: &BTreeMap<String, Vec<String>>,
    ) -> Result<Value, AppError> {
        let mut content = Map::new();
        for (index, field) in self.fields.iter().enumerate() {
            if let Some(values) = answers.get(&index.to_string()) {
                field.insert_content(values, &mut content)?;
            }
        }
        let content = Value::Object(content);
        self.validator
            .validate(&content)
            .map_err(AppError::Config)?;
        Ok(content)
    }
}

impl Field {
    fn parse(name: &str, property: &Value, required: bool) -> Result<(Self, Value), AppError> {
        let kind = property["type"].as_str().ok_or_else(invalid_schema)?;
        let mut rules = json!({"type": kind});
        let mut options = Vec::new();
        let input = match kind {
            "string" if !property["enum"].is_null() || !property["oneOf"].is_null() => {
                let choices = choices(property, "oneOf", &mut options)?;
                rules["enum"] = json!(choices);
                Input::Choice(ChoiceField {
                    choices,
                    custom: None,
                })
            }
            "string" => Input::Text,
            "integer" => Input::Integer,
            "number" => Input::Number,
            "boolean" => {
                options = vec![option("True", "", false), option("False", "", false)];
                Input::Boolean
            }
            "array" => {
                let items = &property["items"];
                if !(items["type"].is_null() || items["type"] == "string") {
                    return Err(invalid_schema());
                }
                let choices = choices(items, "anyOf", &mut options)?;
                rules["items"] = json!({"type": "string", "enum": choices});
                rules["uniqueItems"] = json!(true);
                Input::Choice(ChoiceField {
                    choices,
                    custom: None,
                })
            }
            _ => return Err(invalid_schema()),
        };
        let keywords: &[&str] = match kind {
            "string" => &["minLength", "maxLength", "pattern", "format"],
            "integer" | "number" => &[
                "minimum",
                "maximum",
                "exclusiveMinimum",
                "exclusiveMaximum",
                "multipleOf",
            ],
            "array" => &["minItems", "maxItems"],
            _ => &[],
        };
        for &keyword in keywords {
            if !property[keyword].is_null() {
                if keyword == "pattern" {
                    let Some(pat) = property[keyword].as_str() else {
                        return Err(invalid_schema());
                    };
                    if pat.len() > MAX_PATTERN_BYTES || has_nested_quantifier(pat) {
                        return Err(invalid_schema());
                    }
                }
                rules[keyword] = property[keyword].clone();
            }
        }
        if let Some(text) = match input {
            Input::Text => Some("Enter text"),
            Input::Integer => Some("Enter an integer"),
            Input::Number => Some("Enter a number"),
            _ => None,
        } {
            options.push(option(text, "", true));
        }
        let title = label(property, "title")
            .or_else(|| (!name.trim().is_empty()).then_some(name.trim()))
            .unwrap_or("Field");
        let description = label(property, "description");
        let question = UserInputQuestion {
            header: description
                .filter(|text| *text != title)
                .map_or_else(String::new, |_| title.to_owned()),
            question: description.unwrap_or(title).to_owned(),
            options,
            multiple: kind == "array",
            allow_custom: false,
            optional: !required,
        };
        Ok((
            Self {
                name: name.to_owned(),
                question,
                input,
            },
            rules,
        ))
    }

    fn insert_content(
        &self,
        values: &[String],
        content: &mut Map<String, Value>,
    ) -> Result<(), AppError> {
        let invalid = || AppError::Config(format!("Invalid value for {}.", self.name));
        match &self.input {
            Input::Choice(choice_field) => {
                let preset_choice = |raw: &str| {
                    self.question
                        .options
                        .iter()
                        .enumerate()
                        .find(|(_, opt)| !opt.custom && opt.label == raw.trim())
                        .and_then(|(index, _)| choice_field.choices.get(index).map(String::as_str))
                };
                if self.question.multiple {
                    if values.is_empty() {
                        return Err(invalid());
                    }
                    let mut selected = Vec::with_capacity(values.len());
                    let mut custom_text = None;
                    for raw in values {
                        if let Some(preset) = preset_choice(raw) {
                            selected.push(json!(preset));
                        } else if choice_field.custom.is_some() && custom_text.is_none() {
                            custom_text = Some(raw.as_str());
                        } else {
                            return Err(invalid());
                        }
                    }
                    if let (Some(companion), Some(text)) = (&choice_field.custom, custom_text) {
                        content.insert(companion.field_name.clone(), json!(text));
                        if let Some(sentinel) = &companion.sentinel_choice {
                            let sentinel_value = json!(sentinel);
                            if !selected.contains(&sentinel_value) {
                                selected.push(sentinel_value);
                            }
                        }
                    }
                    if !selected.is_empty() {
                        content.insert(self.name.clone(), Value::Array(selected));
                    }
                    Ok(())
                } else {
                    if values.len() != 1 {
                        return Err(invalid());
                    }
                    let raw = values[0].as_str();
                    if let Some(preset) = preset_choice(raw) {
                        content.insert(self.name.clone(), json!(preset));
                        Ok(())
                    } else if let Some(companion) = &choice_field.custom {
                        content.insert(companion.field_name.clone(), json!(raw));
                        if let Some(sentinel) = &companion.sentinel_choice {
                            content.insert(self.name.clone(), json!(sentinel));
                        }
                        Ok(())
                    } else {
                        Err(invalid())
                    }
                }
            }
            _ => {
                let value = values.first().map(String::as_str).ok_or_else(invalid)?;
                let parsed = match &self.input {
                    Input::Text => json!(value),
                    Input::Integer => value
                        .trim()
                        .parse::<i64>()
                        .map(|value| json!(value))
                        .map_err(|_| invalid())?,
                    Input::Number => serde_json::from_str::<Number>(value)
                        .map(Value::Number)
                        .map_err(|_| invalid())?,
                    Input::Boolean => match value.trim() {
                        "True" => json!(true),
                        "False" => json!(false),
                        _ => return Err(invalid()),
                    },
                    Input::Choice(_) => unreachable!(),
                };
                content.insert(self.name.clone(), parsed);
                Ok(())
            }
        }
    }
}

fn fold_custom_companions(mut parsed: Vec<ParsedField>) -> Vec<Field> {
    let mut attached_parents = HashSet::new();
    let mut folded_companions = HashSet::new();
    let mut attachments: Vec<(usize, usize)> = Vec::new();

    let is_optional_text =
        |item: &ParsedField| !item.required && matches!(item.field.input, Input::Text);
    let can_attach = |item: &ParsedField| {
        matches!(item.field.input, Input::Choice(_))
            && (!item.required || find_sentinel_choice(&item.field).is_some())
    };

    // 1. Explicit `_meta` customAnswer link (e.g. claude-agent-acp AIR extension).
    for j in 0..parsed.len() {
        if !is_optional_text(&parsed[j]) {
            continue;
        }
        let Some(target) = parsed[j].custom_answer_target.as_deref() else {
            continue;
        };
        if let Some(i) = parsed.iter().enumerate().find_map(|(i, item)| {
            (i != j
                && item.field.name == target
                && !attached_parents.contains(&i)
                && can_attach(item))
            .then_some(i)
        }) {
            attached_parents.insert(i);
            folded_companions.insert(j);
            attachments.push((i, j));
        }
    }

    // 2. Key-prefix link (e.g. `q0` + `q0_other`, `framework` + `frameworkCustom`).
    for j in 0..parsed.len() {
        if folded_companions.contains(&j) || !is_optional_text(&parsed[j]) {
            continue;
        }
        let companion_name = &parsed[j].field.name;
        let best_parent = parsed
            .iter()
            .enumerate()
            .filter(|(i, item)| {
                *i != j
                    && !attached_parents.contains(i)
                    && can_attach(item)
                    && is_prefix_companion(&item.field.name, companion_name)
            })
            .max_by_key(|(i, item)| (item.field.name.len(), *i < j))
            .map(|(i, _)| i);
        if let Some(i) = best_parent {
            attached_parents.insert(i);
            folded_companions.insert(j);
            attachments.push((i, j));
        }
    }

    // 3. Immediately-adjacent companion (e.g. choice field followed directly by `other` / `custom_text`).
    for j in 1..parsed.len() {
        if folded_companions.contains(&j) || !is_optional_text(&parsed[j]) {
            continue;
        }
        let i = j - 1;
        if !attached_parents.contains(&i)
            && can_attach(&parsed[i])
            && is_adjacent_companion(&parsed[j])
        {
            attached_parents.insert(i);
            folded_companions.insert(j);
            attachments.push((i, j));
        }
    }

    for (parent_idx, companion_idx) in attachments {
        let companion_name = parsed[companion_idx].field.name.clone();
        let companion_title = parsed[companion_idx].title.clone();
        let companion_desc = parsed[companion_idx].description.clone();
        attach_custom_companion(
            &mut parsed[parent_idx].field,
            companion_name,
            companion_title.as_deref(),
            companion_desc.as_deref(),
        );
    }

    parsed
        .into_iter()
        .enumerate()
        .filter_map(|(idx, item)| (!folded_companions.contains(&idx)).then_some(item.field))
        .collect()
}

fn attach_custom_companion(
    parent: &mut Field,
    companion_name: String,
    companion_title: Option<&str>,
    companion_desc: Option<&str>,
) {
    let sentinel_index = find_sentinel_choice(parent);
    let Input::Choice(choice_field) = &mut parent.input else {
        return;
    };
    if let Some(index) = sentinel_index {
        if let Some(opt) = parent.question.options.get_mut(index) {
            opt.custom = true;
            if opt.description.is_empty()
                && let Some(desc) = companion_desc.filter(|d| *d != opt.label)
            {
                opt.description = desc.to_owned();
            }
        }
        choice_field.custom = Some(CustomCompanion {
            field_name: companion_name,
            sentinel_choice: choice_field.choices.get(index).cloned(),
        });
    } else {
        let existing_labels: HashSet<&str> = parent
            .question
            .options
            .iter()
            .map(|opt| opt.label.as_str())
            .collect();
        let mut label = companion_title.unwrap_or("Other").to_owned();
        if existing_labels.contains(label.as_str()) {
            let mut suffix = 2usize;
            while existing_labels.contains(format!("{label} ({suffix})").as_str()) {
                suffix += 1;
            }
            label = format!("{label} ({suffix})");
        }
        let description = companion_desc
            .filter(|desc| *desc != label)
            .unwrap_or_default();
        parent
            .question
            .options
            .push(option(&label, description, true));
        choice_field.custom = Some(CustomCompanion {
            field_name: companion_name,
            sentinel_choice: None,
        });
    }
}

fn find_sentinel_choice(field: &Field) -> Option<usize> {
    let Input::Choice(choice_field) = &field.input else {
        return None;
    };
    choice_field
        .choices
        .iter()
        .enumerate()
        .rposition(|(idx, value)| {
            is_sentinel_value(value)
                || field
                    .question
                    .options
                    .get(idx)
                    .is_some_and(|opt| is_custom_title(&opt.label))
        })
}

fn custom_answer_target(property: &Value) -> Option<String> {
    let meta = &property["_meta"];
    let custom_answer = [
        &meta["jetbrains"]["air"]["customAnswer"],
        &meta["customAnswer"],
    ]
    .into_iter()
    .find(|value| value.is_object())?;
    if custom_answer["isCustomAnswer"].as_bool() != Some(true) {
        return None;
    }
    custom_answer["questionId"]
        .as_str()
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
}

fn is_prefix_companion(parent_name: &str, companion_name: &str) -> bool {
    let Some(rest) = companion_name.strip_prefix(parent_name) else {
        return false;
    };
    if rest.is_empty() {
        return false;
    }
    let first = rest.chars().next().unwrap_or_default();
    let suffix = if matches!(first, '_' | '-' | '.' | ':' | ' ') {
        rest.trim_start_matches(['_', '-', '.', ':', ' '])
            .trim_end()
    } else if first.is_ascii_uppercase() {
        rest.trim_end()
    } else {
        return false;
    };
    let unwrapped = suffix
        .strip_prefix('(')
        .and_then(|s| s.strip_suffix(')'))
        .or_else(|| suffix.strip_prefix('（').and_then(|s| s.strip_suffix('）')))
        .unwrap_or(suffix)
        .trim();
    is_custom_key(unwrapped)
}

fn is_adjacent_companion(field: &ParsedField) -> bool {
    is_custom_key(&field.field.name) || field.title.as_deref().is_some_and(is_custom_title)
}

fn is_custom_key(raw: &str) -> bool {
    let lower = raw.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return false;
    }
    let stripped = lower
        .trim_end_matches(|ch: char| ch.is_ascii_digit())
        .trim_end_matches(['_', '-', ' ']);
    let normalized = if stripped.is_empty() {
        lower.as_str()
    } else {
        stripped
    };
    matches!(
        normalized,
        "other"
            | "custom"
            | "custom_text"
            | "customtext"
            | "custom_answer"
            | "customanswer"
            | "other_text"
            | "othertext"
            | "other_answer"
            | "otheranswer"
            | "freeform"
            | "freeform_response"
            | "free_text"
            | "freetext"
            | "其他"
            | "自定义"
    )
}

fn is_sentinel_value(raw: &str) -> bool {
    matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "__other__" | "other" | "__custom__" | "custom" | "其他" | "自定义"
    )
}

fn is_custom_title(raw: &str) -> bool {
    let lower = raw.trim().to_ascii_lowercase();
    for prefix in ["other", "custom", "其他", "自定义"] {
        if let Some(rest) = lower.strip_prefix(prefix) {
            if rest.is_empty() {
                return true;
            }
            if let Some(next) = rest.chars().next()
                && !next.is_alphanumeric()
            {
                return true;
            }
        }
    }
    false
}

fn choices(
    schema: &Value,
    titled_keyword: &str,
    options: &mut Vec<UserInputOption>,
) -> Result<Vec<String>, AppError> {
    let titled = !schema[titled_keyword].is_null();
    let entries = if titled {
        &schema[titled_keyword]
    } else {
        &schema["enum"]
    };
    let entries = entries
        .as_array()
        .filter(|entries| !entries.is_empty())
        .ok_or_else(invalid_schema)?;
    let enum_names = schema["enumNames"].as_array();
    let mut labels = HashSet::new();
    entries
        .iter()
        .enumerate()
        .map(|(index, entry)| {
            let value = if titled {
                entry["const"].as_str()
            } else {
                entry.as_str()
            }
            .ok_or_else(invalid_schema)?;
            let legacy_name = if !titled {
                enum_names
                    .and_then(|names| names.get(index))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
            } else {
                None
            };
            let mut title = label(entry, "title")
                .or(legacy_name)
                .unwrap_or(value.trim())
                .to_owned();
            if title.is_empty() {
                title = format!("{value:?}");
            }
            while !labels.insert(title.clone()) {
                title.push_str(&format!(" ({})", index + 1));
            }
            options.push(option(
                &title,
                label(entry, "description").unwrap_or_default(),
                false,
            ));
            Ok(value.to_owned())
        })
        .collect()
}

fn label<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value[key]
        .as_str()
        .map(str::trim)
        .filter(|label| !label.is_empty())
}

fn option(label: &str, description: &str, custom: bool) -> UserInputOption {
    UserInputOption {
        label: label.to_owned(),
        description: description.to_owned(),
        custom,
    }
}

fn invalid_schema() -> AppError {
    AppError::Config("Invalid ACP elicitation form schema.".into())
}

/// Reject obvious catastrophic backtracking constructs (nested quantifiers
/// like `(a+)+`, `(a*)*`, `(a|aa)+`) before passing untrusted patterns to the
/// regex engine on an async worker thread.
fn has_nested_quantifier(pattern: &str) -> bool {
    let mut escaped = false;
    let mut in_class = false;
    let mut stack: Vec<bool> = Vec::new();
    let mut closed_quantified = false;
    for ch in pattern.chars() {
        if escaped {
            escaped = false;
            closed_quantified = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            continue;
        }
        if in_class {
            if ch == ']' {
                in_class = false;
            }
            continue;
        }
        match ch {
            '[' => {
                in_class = true;
                closed_quantified = false;
            }
            '(' => {
                stack.push(false);
                closed_quantified = false;
            }
            ')' => {
                closed_quantified = stack.pop().unwrap_or(false);
                if closed_quantified && let Some(parent) = stack.last_mut() {
                    *parent = true;
                }
            }
            '+' | '*' | '{' => {
                if closed_quantified {
                    return true;
                }
                if let Some(current) = stack.last_mut() {
                    *current = true;
                }
                closed_quantified = false;
            }
            _ => {
                closed_quantified = false;
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_quantifier_guard_flags_redos_patterns_and_allows_ordinary_regex() {
        assert!(has_nested_quantifier("(a+)+"));
        assert!(has_nested_quantifier("(a*)*"));
        assert!(has_nested_quantifier("([a-z]+){2,5}"));
        assert!(has_nested_quantifier("((a|aa)+)+"));
        assert!(!has_nested_quantifier(
            "^[a-z0-9._-]+@[a-z0-9.-]+\\.[a-z]{2,}$"
        ));
        assert!(!has_nested_quantifier("^v\\d+\\.\\d+\\.\\d+$"));
        assert!(!has_nested_quantifier("[a+]+"));
    }

    #[test]
    fn form_schema_rejects_oversized_payload_and_supports_enum_names_and_numeric_bounds() {
        let huge = "x".repeat(MAX_FORM_SCHEMA_BYTES + 128);
        assert!(
            Form::parse(&json!({
                "type": "object",
                "properties": {
                    "field": {"type": "string", "description": huge}
                }
            }))
            .is_err()
        );

        let spec = Form::parse(&json!({
            "type": "object",
            "required": ["env", "count"],
            "properties": {
                "env": {
                    "type": "string",
                    "enum": ["prod", "staging"],
                    "enumNames": ["Production", "Staging"]
                },
                "count": {
                    "type": "number",
                    "exclusiveMinimum": 0,
                    "exclusiveMaximum": 10,
                    "multipleOf": 2.5
                }
            }
        }))
        .expect("valid form schema");
        let answers_ok = BTreeMap::from([
            ("0".into(), vec!["Production".into()]),
            ("1".into(), vec!["5".into()]),
        ]);
        assert_eq!(
            spec.content(&answers_ok).expect("valid answers"),
            json!({"env": "prod", "count": 5})
        );
        // Exclusive boundary (0) and non-multiple (3) must be rejected.
        for bad in ["0", "10", "3"] {
            let bad_answers = BTreeMap::from([
                ("0".into(), vec!["Production".into()]),
                ("1".into(), vec![bad.into()]),
            ]);
            assert!(
                spec.content(&bad_answers).is_err(),
                "value {bad} should violate exclusive bounds or multipleOf"
            );
        }
    }

    #[test]
    fn folds_air_meta_custom_answer_into_single_and_multi_select_questions() {
        let spec = Form::parse(&json!({
            "type": "object",
            "properties": {
                "framework": {
                    "type": "string",
                    "title": "Framework",
                    "description": "Which framework should we use?",
                    "oneOf": [
                        {"const": "vue", "title": "Vue"},
                        {"const": "react", "title": "React"}
                    ]
                },
                "framework_custom": {
                    "type": "string",
                    "title": "Other",
                    "description": "Enter another framework",
                    "_meta": {
                        "jetbrains": {
                            "air": {
                                "customAnswer": {
                                    "questionId": "framework",
                                    "isCustomAnswer": true
                                }
                            }
                        }
                    }
                },
                "features": {
                    "type": "array",
                    "title": "Features",
                    "items": {
                        "anyOf": [
                            {"const": "auth", "title": "Auth"},
                            {"const": "i18n", "title": "i18n"}
                        ]
                    }
                },
                "features_custom": {
                    "type": "string",
                    "title": "Other",
                    "_meta": {
                        "jetbrains": {
                            "air": {
                                "customAnswer": {
                                    "questionId": "features",
                                    "isCustomAnswer": true
                                }
                            }
                        }
                    }
                }
            }
        }))
        .expect("valid AIR form schema");

        let questions = spec.questions();
        assert_eq!(
            questions.len(),
            2,
            "companion custom fields must fold into their parent questions"
        );
        assert_eq!(questions[0].options.len(), 3);
        assert!(!questions[0].options[0].custom);
        assert!(!questions[0].options[1].custom);
        assert!(questions[0].options[2].custom);
        assert_eq!(questions[0].options[2].label, "Other");
        assert_eq!(
            questions[0].options[2].description,
            "Enter another framework"
        );
        assert_eq!(questions[1].options.len(), 3);
        assert!(questions[1].options[2].custom);

        // Preset single-select + custom-only multi-select.
        let preset_and_custom = BTreeMap::from([
            ("0".into(), vec!["Vue".into()]),
            ("1".into(), vec!["WebSockets".into()]),
        ]);
        assert_eq!(
            spec.content(&preset_and_custom).expect("valid answers"),
            json!({"framework": "vue", "features_custom": "WebSockets"})
        );

        // Custom-only single-select + preset & custom combined multi-select.
        let custom_and_mixed = BTreeMap::from([
            ("0".into(), vec!["Svelte".into()]),
            ("1".into(), vec!["Auth".into(), "GraphQL".into()]),
        ]);
        assert_eq!(
            spec.content(&custom_and_mixed).expect("valid answers"),
            json!({
                "framework_custom": "Svelte",
                "features": ["auth"],
                "features_custom": "GraphQL"
            })
        );

        // Reject multiple custom strings for a single companion string field.
        let two_custom = BTreeMap::from([("1".into(), vec!["GraphQL".into(), "gRPC".into()])]);
        assert!(spec.content(&two_custom).is_err());
    }

    #[test]
    fn folds_adjacent_and_prefix_companion_custom_fields() {
        let spec = Form::parse(&json!({
            "type": "object",
            "properties": {
                "choice": {
                    "type": "string",
                    "title": "Deployment target",
                    "oneOf": [
                        {"const": "staging", "title": "Staging"},
                        {"const": "prod", "title": "Production"}
                    ]
                },
                "custom_text": {
                    "type": "string",
                    "title": "Other (free text / notes)",
                    "minLength": 3
                },
                "q2": {
                    "type": "string",
                    "title": "Database",
                    "enum": ["postgres", "sqlite"]
                },
                "q2_other": {
                    "type": "string",
                    "title": "Custom database"
                }
            }
        }))
        .expect("valid form schema");

        let questions = spec.questions();
        assert_eq!(questions.len(), 2);
        assert_eq!(questions[0].options.len(), 3);
        assert!(questions[0].options[2].custom);
        assert_eq!(questions[0].options[2].label, "Other (free text / notes)");
        assert_eq!(questions[1].options.len(), 3);
        assert!(questions[1].options[2].custom);
        assert_eq!(questions[1].options[2].label, "Custom database");

        let ok = BTreeMap::from([
            ("0".into(), vec!["canary-eu".into()]),
            ("1".into(), vec!["duckdb".into()]),
        ]);
        assert_eq!(
            spec.content(&ok).expect("valid custom answers"),
            json!({"custom_text": "canary-eu", "q2_other": "duckdb"})
        );

        // Companion schema constraints (`minLength: 3`) remain enforced.
        let too_short = BTreeMap::from([("0".into(), vec!["ab".into()])]);
        assert!(spec.content(&too_short).is_err());
    }

    #[test]
    fn folds_sentinel_other_option_in_place_for_required_choice() {
        let spec = Form::parse(&json!({
            "type": "object",
            "required": ["q0"],
            "properties": {
                "q0": {
                    "type": "string",
                    "title": "Color",
                    "oneOf": [
                        {"const": "red", "title": "Red"},
                        {"const": "blue", "title": "Blue"},
                        {"const": "__other__", "title": "Other"}
                    ]
                },
                "q0_other": {
                    "type": "string",
                    "title": "Other",
                    "description": "Specify custom color"
                }
            }
        }))
        .expect("valid sentinel form schema");

        let questions = spec.questions();
        assert_eq!(questions.len(), 1);
        assert_eq!(
            questions[0].options.len(),
            3,
            "must reuse sentinel option instead of duplicating Other"
        );
        assert!(questions[0].options[2].custom);
        assert_eq!(questions[0].options[2].label, "Other");
        assert_eq!(questions[0].options[2].description, "Specify custom color");

        let preset = BTreeMap::from([("0".into(), vec!["Red".into()])]);
        assert_eq!(
            spec.content(&preset).expect("valid preset"),
            json!({"q0": "red"})
        );

        let custom = BTreeMap::from([("0".into(), vec!["Emerald".into()])]);
        assert_eq!(
            spec.content(&custom).expect("valid custom with sentinel"),
            json!({"q0": "__other__", "q0_other": "Emerald"})
        );

        // Even typing literal "Other" goes to the custom companion rather than matching as non-custom.
        let literal_other = BTreeMap::from([("0".into(), vec!["Other".into()])]);
        assert_eq!(
            spec.content(&literal_other).expect("valid literal Other"),
            json!({"q0": "__other__", "q0_other": "Other"})
        );
    }

    #[test]
    fn does_not_fold_unrelated_or_unsafe_text_fields() {
        // 1. Optional "Other" text after a non-choice field stays separate.
        let after_text = Form::parse(&json!({
            "type": "object",
            "required": ["environment"],
            "properties": {
                "environment": {"type": "string"},
                "note": {"type": "string", "title": "Other"}
            }
        }))
        .expect("valid schema");
        assert_eq!(after_text.questions().len(), 2);

        // 2. Required choice without sentinel option + optional text stays separate
        // so selecting custom text cannot violate `required: ["region"]`.
        let required_choice = Form::parse(&json!({
            "type": "object",
            "required": ["region"],
            "properties": {
                "region": {
                    "type": "string",
                    "oneOf": [
                        {"const": "eu", "title": "Europe"},
                        {"const": "us", "title": "US"}
                    ]
                },
                "other": {"type": "string", "title": "Other"}
            }
        }))
        .expect("valid schema");
        assert_eq!(required_choice.questions().len(), 2);

        // 3. Required text field after optional choice stays separate.
        let required_text = Form::parse(&json!({
            "type": "object",
            "required": ["other"],
            "properties": {
                "region": {"type": "string", "enum": ["eu", "us"]},
                "other": {"type": "string", "title": "Other"}
            }
        }))
        .expect("valid schema");
        assert_eq!(required_text.questions().len(), 2);
    }
}
