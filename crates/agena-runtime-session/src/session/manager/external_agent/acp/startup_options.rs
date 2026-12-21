use agena_domain::{
    ExternalAgent, ExternalAgentOption, ExternalAgentOptionKind, ExternalAgentOptionType,
    ExternalAgentOptionValue,
};

use super::*;

#[derive(Debug, PartialEq, Eq)]
struct AntigravityCliDefault {
    model: String,
    thought_level: Option<String>,
}

impl AcpClient {
    pub(in crate::session::manager::external_agent) async fn session_options(
        &mut self,
        cwd: &Path,
        target: Option<&str>,
        directories: &[PathBuf],
        cancel: &CancellationToken,
    ) -> Result<Option<Value>, AppError> {
        if let Some(target) = target {
            match self
                .options_for(cwd, Some(target), directories, cancel)
                .await
            {
                result @ Ok(Some(_)) => return result,
                Err(AppError::Cancelled) => return Err(AppError::Cancelled),
                Err(error) => {
                    tracing::debug!(%error, "could not inspect saved external agent options")
                }
                Ok(None) => {}
            }
        }
        self.options_for(cwd, None, directories, cancel).await
    }

    async fn options_for(
        &mut self,
        cwd: &Path,
        target: Option<&str>,
        directories: &[PathBuf],
        cancel: &CancellationToken,
    ) -> Result<Option<Value>, AppError> {
        let caps = self.initialize(cancel).await?;
        if !caps.options || (target.is_some() && !caps.load && !caps.resume && !caps.lifecycle.fork)
        {
            return Ok(None);
        }
        let mut params = json!({"cwd": cwd});
        if let Some(target) = target {
            params["sessionId"] = json!(target);
        }
        if caps.lifecycle.additional_directories && !directories.is_empty() {
            params["additionalDirectories"] = json!(directories);
        }
        policy::apply_to_session(&self.agent, self.antigravity_version(), &mut params);
        self.call("session/options", params, cancel).await.map(Some)
    }

    pub(super) async fn apply_initial_config_options(
        &mut self,
        cwd: &Path,
        params: &mut Value,
        context: &SessionContext,
        cancel: &CancellationToken,
    ) -> Result<(), AppError> {
        if context.selected_options.is_empty() {
            return Ok(());
        }
        let options = self
            .options_for(
                cwd,
                params["sessionId"].as_str(),
                &context.additional_directories,
                cancel,
            )
            .await;
        let advertised = match options {
            Ok(Some(response)) => config_options(&response),
            Ok(None) => return Ok(()),
            Err(AppError::Cancelled) => return Err(AppError::Cancelled),
            Err(error) => {
                tracing::debug!(%error, "could not read initial ACP options; using session setters");
                return Ok(());
            }
        };
        // Use the peer's order so changes such as model selection can alter
        // the choices available to later settings. The setup response is the
        // source of truth for which values were actually applied.
        let entries: Vec<_> = advertised
            .iter()
            .filter_map(|option| {
                let selected = context.selected_options.get(&option.kind)?;
                if option.legacy_mode || option.legacy_model {
                    return None;
                }
                let (kind, value) = match option.value_type {
                    ExternalAgentOptionType::Select => ("id", json!(selected)),
                    ExternalAgentOptionType::Boolean => {
                        ("boolean", json!(selected.parse::<bool>().ok()?))
                    }
                };
                Some(json!({"configId": option.id, "type": kind, "value": value}))
            })
            .collect();
        if !entries.is_empty() {
            params["configOptions"] = Value::Array(entries);
        }
        Ok(())
    }

    /// `agy acp` creates new sessions with the backend's built-in default model
    /// rather than the user's saved model in `~/.gemini/antigravity-cli/settings.json`.
    /// Mirror `agy` CLI's default on new sessions unless Agena has an explicit override.
    pub(super) async fn apply_native_default_options(
        &mut self,
        session: &mut OpenedSession,
        response: &Value,
        context: &SessionContext,
        cancel: &CancellationToken,
    ) -> Result<(), AppError> {
        if self.agent != ExternalAgent::Antigravity
            || context.overrides_option(&ExternalAgentOptionKind::Model)
        {
            return Ok(());
        }
        let Some(configured) = policy::antigravity_cli_default_model(&self.spec).await else {
            return Ok(());
        };
        let Some(target) = resolve_antigravity_cli_model(&configured, response, &session.options)
        else {
            return Ok(());
        };
        if let Err(error) = self
            .set_option(
                session,
                &ExternalAgentOptionKind::Model,
                &target.model,
                cancel,
            )
            .await
        {
            match error {
                AppError::Config(message) => {
                    tracing::debug!(
                        model = %configured,
                        error = %message,
                        "could not apply Antigravity CLI default model over ACP"
                    );
                    return Ok(());
                }
                other => return Err(other),
            }
        }
        if context.overrides_option(&ExternalAgentOptionKind::ThoughtLevel) {
            return Ok(());
        }
        let Some(candidate_thought) = target.thought_level.as_deref() else {
            return Ok(());
        };
        let Some(thought_value) = session
            .options
            .iter()
            .find(|option| option.kind == ExternalAgentOptionKind::ThoughtLevel)
            .and_then(|option| resolve_thought_level_choice(option, candidate_thought))
        else {
            return Ok(());
        };
        if let Err(error) = self
            .set_option(
                session,
                &ExternalAgentOptionKind::ThoughtLevel,
                &thought_value,
                cancel,
            )
            .await
        {
            match error {
                AppError::Config(message) => {
                    tracing::debug!(
                        model = %configured,
                        thought_level = %thought_value,
                        error = %message,
                        "could not apply Antigravity CLI default thinking level over ACP"
                    );
                    return Ok(());
                }
                other => return Err(other),
            }
        }
        Ok(())
    }

    /// `agy acp` does not persist session-level `model`, `thought_level`, or `mode`
    /// across processes: a cross-process `session/resume` or `session/load` resets
    /// `configOptions` to the backend's built-in defaults (`gemini-4-neon`, `high`,
    /// `default`). Restore the session's last known options (or the user's CLI
    /// default when no prior options exist or an option was explicitly cleared)
    /// without overriding explicit Agena selections.
    pub(super) async fn restore_resumed_native_options(
        &mut self,
        session: &mut OpenedSession,
        response: &Value,
        previous_state: &ExternalAgentState,
        context: &SessionContext,
        cancel: &CancellationToken,
    ) -> Result<(), AppError> {
        if self.agent != ExternalAgent::Antigravity {
            return Ok(());
        }
        if previous_state.options.is_empty() {
            return self
                .apply_native_default_options(session, response, context, cancel)
                .await;
        }
        let prev_value = |kind: &ExternalAgentOptionKind| {
            previous_state
                .options
                .iter()
                .find(|option| &option.kind == kind)
                .map(|option| option.current_value.as_str())
        };
        let prev_model = prev_value(&ExternalAgentOptionKind::Model);
        let mut applied_cli_default = false;
        if !context.overrides_option(&ExternalAgentOptionKind::Model) {
            if context
                .cleared_option_kinds
                .contains(&ExternalAgentOptionKind::Model)
                || prev_model.is_none()
            {
                self.apply_native_default_options(session, response, context, cancel)
                    .await?;
                applied_cli_default = true;
            } else if let Some(model) = prev_model {
                self.try_restore_option(session, &ExternalAgentOptionKind::Model, model, cancel)
                    .await?;
            }
        }
        let model_switching_away = context.overrides_option(&ExternalAgentOptionKind::Model)
            && context
                .selected_options
                .get(&ExternalAgentOptionKind::Model)
                .map(String::as_str)
                != prev_model;
        if !applied_cli_default
            && !model_switching_away
            && !context.overrides_option(&ExternalAgentOptionKind::ThoughtLevel)
        {
            let prev_thought = prev_value(&ExternalAgentOptionKind::ThoughtLevel);
            if context
                .cleared_option_kinds
                .contains(&ExternalAgentOptionKind::ThoughtLevel)
                || prev_thought.is_none()
            {
                self.apply_antigravity_cli_default_thought_level(session, response, cancel)
                    .await?;
            } else if let Some(thought) = prev_thought {
                self.try_restore_option(
                    session,
                    &ExternalAgentOptionKind::ThoughtLevel,
                    thought,
                    cancel,
                )
                .await?;
            }
        }
        for option in &previous_state.options {
            if matches!(
                option.kind,
                ExternalAgentOptionKind::Model | ExternalAgentOptionKind::ThoughtLevel
            ) || context.overrides_option(&option.kind)
                || context.cleared_option_kinds.contains(&option.kind)
            {
                continue;
            }
            self.try_restore_option(session, &option.kind, &option.current_value, cancel)
                .await?;
        }
        Ok(())
    }

    /// Reset a cleared option on a live warm Antigravity peer without closing
    /// the peer or falling back to a `mcpServers: []` control-plane resume.
    /// Returns `Ok(true)` when the default was resolved and applied in-place.
    pub(in crate::session::manager::external_agent) async fn reset_warm_option_to_default(
        &mut self,
        session: &mut OpenedSession,
        kind: &ExternalAgentOptionKind,
        cancel: &CancellationToken,
    ) -> Result<bool, AppError> {
        if self.agent != ExternalAgent::Antigravity {
            return Ok(false);
        }
        match kind {
            ExternalAgentOptionKind::Model => {
                if let Some(configured) = policy::antigravity_cli_default_model(&self.spec).await
                    && let Some(target) =
                        resolve_antigravity_cli_model(&configured, &Value::Null, &session.options)
                    && session.offers(&ExternalAgentOptionKind::Model, &target.model)
                {
                    self.set_option(
                        session,
                        &ExternalAgentOptionKind::Model,
                        &target.model,
                        cancel,
                    )
                    .await?;
                    if let Some(candidate_thought) = target.thought_level.as_deref()
                        && let Some(thought_value) = session
                            .options
                            .iter()
                            .find(|option| option.kind == ExternalAgentOptionKind::ThoughtLevel)
                            .and_then(|option| {
                                resolve_thought_level_choice(option, candidate_thought)
                            })
                    {
                        self.try_restore_option(
                            session,
                            &ExternalAgentOptionKind::ThoughtLevel,
                            &thought_value,
                            cancel,
                        )
                        .await?;
                    }
                    return Ok(true);
                }
                let fallback_model = session
                    .options
                    .iter()
                    .find(|option| option.kind == ExternalAgentOptionKind::Model)
                    .and_then(|option| option.choices.first())
                    .map(|choice| choice.value.clone());
                if let Some(model) = fallback_model {
                    self.set_option(session, &ExternalAgentOptionKind::Model, &model, cancel)
                        .await?;
                    return Ok(true);
                }
                Ok(false)
            }
            ExternalAgentOptionKind::ThoughtLevel => {
                if let Some(configured) = policy::antigravity_cli_default_model(&self.spec).await
                    && let Some(target) =
                        resolve_antigravity_cli_model(&configured, &Value::Null, &session.options)
                {
                    let current_model = session
                        .options
                        .iter()
                        .find(|option| option.kind == ExternalAgentOptionKind::Model)
                        .map(|option| option.current_value.as_str());
                    if current_model == Some(target.model.as_str())
                        && let Some(candidate_thought) = target.thought_level.as_deref()
                        && let Some(thought_value) = session
                            .options
                            .iter()
                            .find(|option| option.kind == ExternalAgentOptionKind::ThoughtLevel)
                            .and_then(|option| {
                                resolve_thought_level_choice(option, candidate_thought)
                            })
                    {
                        self.set_option(
                            session,
                            &ExternalAgentOptionKind::ThoughtLevel,
                            &thought_value,
                            cancel,
                        )
                        .await?;
                        return Ok(true);
                    }
                }
                for preferred in ["high", "medium"] {
                    if session.offers(&ExternalAgentOptionKind::ThoughtLevel, preferred) {
                        self.set_option(
                            session,
                            &ExternalAgentOptionKind::ThoughtLevel,
                            preferred,
                            cancel,
                        )
                        .await?;
                        return Ok(true);
                    }
                }
                if let Some(first) = session
                    .options
                    .iter()
                    .find(|option| option.kind == ExternalAgentOptionKind::ThoughtLevel)
                    .and_then(|option| option.choices.first())
                    .map(|choice| choice.value.clone())
                {
                    self.set_option(
                        session,
                        &ExternalAgentOptionKind::ThoughtLevel,
                        &first,
                        cancel,
                    )
                    .await?;
                }
                Ok(true)
            }
            ExternalAgentOptionKind::Mode => {
                if session.offers(&ExternalAgentOptionKind::Mode, "default") {
                    self.set_option(session, &ExternalAgentOptionKind::Mode, "default", cancel)
                        .await?;
                    return Ok(true);
                }
                if let Some(first) = session
                    .options
                    .iter()
                    .find(|option| option.kind == ExternalAgentOptionKind::Mode)
                    .and_then(|option| option.choices.first())
                    .map(|choice| choice.value.clone())
                {
                    self.set_option(session, &ExternalAgentOptionKind::Mode, &first, cancel)
                        .await?;
                }
                Ok(true)
            }
            ExternalAgentOptionKind::Config(_) => Ok(true),
        }
    }

    async fn apply_antigravity_cli_default_thought_level(
        &mut self,
        session: &mut OpenedSession,
        response: &Value,
        cancel: &CancellationToken,
    ) -> Result<(), AppError> {
        let Some(configured) = policy::antigravity_cli_default_model(&self.spec).await else {
            return Ok(());
        };
        let Some(target) = resolve_antigravity_cli_model(&configured, response, &session.options)
        else {
            return Ok(());
        };
        let current_model = session
            .options
            .iter()
            .find(|option| option.kind == ExternalAgentOptionKind::Model)
            .map(|option| option.current_value.as_str());
        if current_model != Some(target.model.as_str()) {
            return Ok(());
        }
        let Some(candidate_thought) = target.thought_level.as_deref() else {
            return Ok(());
        };
        let Some(thought_value) = session
            .options
            .iter()
            .find(|option| option.kind == ExternalAgentOptionKind::ThoughtLevel)
            .and_then(|option| resolve_thought_level_choice(option, candidate_thought))
        else {
            return Ok(());
        };
        self.try_restore_option(
            session,
            &ExternalAgentOptionKind::ThoughtLevel,
            &thought_value,
            cancel,
        )
        .await
    }

    async fn try_restore_option(
        &mut self,
        session: &mut OpenedSession,
        kind: &ExternalAgentOptionKind,
        value: &str,
        cancel: &CancellationToken,
    ) -> Result<(), AppError> {
        if !session.offers(kind, value) {
            return Ok(());
        }
        if let Err(error) = self.set_option(session, kind, value, cancel).await {
            match error {
                AppError::Config(message) => {
                    tracing::debug!(
                        option = kind.label(),
                        value = %value,
                        error = %message,
                        "could not restore Antigravity session option over ACP"
                    );
                    Ok(())
                }
                other => Err(other),
            }
        } else {
            Ok(())
        }
    }
}

fn match_choice<'a>(
    choices: &'a [ExternalAgentOptionValue],
    query: &str,
) -> Option<&'a ExternalAgentOptionValue> {
    choices
        .iter()
        .find(|choice| choice.name == query || choice.value == query)
        .or_else(|| {
            choices.iter().find(|choice| {
                choice.name.eq_ignore_ascii_case(query) || choice.value.eq_ignore_ascii_case(query)
            })
        })
}

fn split_label_and_effort(label: &str) -> Option<(&str, &str)> {
    let without_close = label.trim().strip_suffix(')')?;
    let (base, effort) = without_close.rsplit_once(" (")?;
    let base = base.trim();
    let effort = effort.trim();
    (!base.is_empty() && !effort.is_empty()).then_some((base, effort))
}

fn normalize_effort_token(value: &str) -> String {
    value
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric())
        .map(|ch| ch.to_ascii_lowercase())
        .collect()
}

fn is_known_effort_token(value: &str) -> bool {
    matches!(
        normalize_effort_token(value).as_str(),
        "none"
            | "off"
            | "minimal"
            | "low"
            | "medium"
            | "high"
            | "xhigh"
            | "extra"
            | "extrahigh"
            | "max"
    )
}

fn match_available_model<'a>(
    available: &'a [Value],
    configured: &str,
) -> Option<(&'a str, Option<&'a str>)> {
    let find_entry = |exact: bool| {
        available.iter().find_map(|entry| {
            let model_id = entry["modelId"].as_str()?.trim();
            if model_id.is_empty() {
                return None;
            }
            let name = entry["name"]
                .as_str()
                .map(str::trim)
                .filter(|n| !n.is_empty());
            let matched = if exact {
                name == Some(configured) || model_id == configured
            } else {
                name.is_some_and(|n| n.eq_ignore_ascii_case(configured))
                    || model_id.eq_ignore_ascii_case(configured)
            };
            matched.then_some((model_id, name))
        })
    };
    find_entry(true).or_else(|| find_entry(false))
}

fn strip_ascii_prefix_ci<'a>(value: &'a str, prefix: &str) -> Option<&'a str> {
    if value.len() < prefix.len() || !value.is_char_boundary(prefix.len()) {
        return None;
    }
    let (head, tail) = value.split_at(prefix.len());
    head.eq_ignore_ascii_case(prefix).then_some(tail)
}

fn resolve_antigravity_cli_model(
    configured: &str,
    response: &Value,
    options: &[ExternalAgentOption],
) -> Option<AntigravityCliDefault> {
    let configured = configured.trim();
    if configured.is_empty() {
        return None;
    }
    let model_option = options
        .iter()
        .find(|option| option.kind == ExternalAgentOptionKind::Model)?;
    if model_option.legacy_model {
        let choice = match_choice(&model_option.choices, configured)?;
        return Some(AntigravityCliDefault {
            model: choice.value.clone(),
            thought_level: None,
        });
    }
    if let Some(choice) = match_choice(&model_option.choices, configured) {
        return Some(AntigravityCliDefault {
            model: choice.value.clone(),
            thought_level: None,
        });
    }
    let thought_option = options
        .iter()
        .find(|option| option.kind == ExternalAgentOptionKind::ThoughtLevel);
    if let Some(available) = response["models"]["availableModels"].as_array()
        && let Some((model_id, entry_name)) = match_available_model(available, configured)
    {
        if let Some(choice) = match_choice(&model_option.choices, model_id)
            .or_else(|| entry_name.and_then(|name| match_choice(&model_option.choices, name)))
        {
            return Some(AntigravityCliDefault {
                model: choice.value.clone(),
                thought_level: None,
            });
        }
        let label_effort = entry_name
            .and_then(split_label_and_effort)
            .map(|(_, effort)| effort);
        let longest_prefix = model_option
            .choices
            .iter()
            .filter_map(|choice| {
                let rest = strip_ascii_prefix_ci(model_id, &choice.value)?
                    .strip_prefix('-')?
                    .trim();
                if rest.is_empty() {
                    return None;
                }
                let valid_effort = is_known_effort_token(rest)
                    || thought_option
                        .is_some_and(|opt| resolve_thought_level_choice(opt, rest).is_some())
                    || label_effort.is_some_and(|effort| {
                        normalize_effort_token(effort) == normalize_effort_token(rest)
                    });
                valid_effort.then_some((choice, rest))
            })
            .max_by_key(|(choice, _)| choice.value.len());
        if let Some((choice, effort)) = longest_prefix {
            return Some(AntigravityCliDefault {
                model: choice.value.clone(),
                thought_level: Some(effort.to_owned()),
            });
        }
        if let Some((base, effort)) = entry_name.and_then(split_label_and_effort)
            && let Some(choice) = match_choice(&model_option.choices, base)
        {
            return Some(AntigravityCliDefault {
                model: choice.value.clone(),
                thought_level: Some(effort.to_owned()),
            });
        }
    }
    if let Some((base, effort)) = split_label_and_effort(configured)
        && let Some(choice) = match_choice(&model_option.choices, base)
    {
        return Some(AntigravityCliDefault {
            model: choice.value.clone(),
            thought_level: Some(effort.to_owned()),
        });
    }
    None
}

fn resolve_thought_level_choice(option: &ExternalAgentOption, candidate: &str) -> Option<String> {
    let candidate = candidate.trim();
    if candidate.is_empty() {
        return None;
    }
    if let Some(choice) = option
        .choices
        .iter()
        .find(|choice| choice.value == candidate)
    {
        return Some(choice.value.clone());
    }
    if let Some(choice) = option.choices.iter().find(|choice| {
        choice.value.eq_ignore_ascii_case(candidate) || choice.name.eq_ignore_ascii_case(candidate)
    }) {
        return Some(choice.value.clone());
    }
    let normalized = normalize_effort_token(candidate);
    let alias = match normalized.as_str() {
        "extrahigh" | "extra" => Some("xhigh"),
        _ => None,
    };
    option
        .choices
        .iter()
        .find(|choice| {
            normalize_effort_token(&choice.value) == normalized
                || normalize_effort_token(&choice.name) == normalized
                || alias.is_some_and(|target| choice.value.eq_ignore_ascii_case(target))
        })
        .map(|choice| choice.value.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agy_session_new_response() -> Value {
        json!({
            "sessionId": "session-1",
            "models": {
                "currentModelId": "gemini-4-neon-high",
                "availableModels": [
                    {"modelId": "gemini-4-neon-high", "name": "Gemini 4 Neon (High)"},
                    {"modelId": "gemini-4-neon-xhigh", "name": "Gemini 4 Neon (XHigh)"},
                    {"modelId": "gemini-4-neon-medium", "name": "Gemini 4 Neon (Medium)"},
                    {"modelId": "gemini-4-neon-low", "name": "Gemini 4 Neon (Low)"},
                    {"modelId": "gemini-pro-orchestrator-neon", "name": "Orchestrator (Neon)"},
                    {"modelId": "claude-opus-5-5-medium", "name": "Claude Opus 5.5 (Medium)"},
                    {"modelId": "claude-opus-5-5-high", "name": "Claude Opus 5.5 (High)"},
                    {"modelId": "MODEL_PLACEHOLDER_M99", "name": "Gateway Model (XHigh)"}
                ]
            },
            "configOptions": [
                {
                    "id": "model",
                    "name": "Model",
                    "category": "model",
                    "type": "select",
                    "currentValue": "gemini-4-neon",
                    "options": [
                        {"value": "gemini-4", "name": "Gemini 4"},
                        {"value": "gemini-4-neon", "name": "Gemini 4 Neon"},
                        {"value": "gemini-pro-orchestrator-neon", "name": "Orchestrator (Neon)"},
                        {"value": "claude-opus-5-5", "name": "Claude Opus 5.5"},
                        {"value": "gateway-model", "name": "Gateway Model"}
                    ]
                },
                {
                    "id": "thought_level",
                    "name": "Thinking Level",
                    "category": "thought_level",
                    "type": "select",
                    "currentValue": "high",
                    "options": [
                        {"value": "low", "name": "Low"},
                        {"value": "medium", "name": "Medium"},
                        {"value": "high", "name": "High"},
                        {"value": "xhigh", "name": "Extra"}
                    ]
                }
            ]
        })
    }

    #[test]
    fn resolves_antigravity_cli_model_across_effort_families_and_formats() {
        let response = agy_session_new_response();
        let options = config_options(&response);

        assert_eq!(
            resolve_antigravity_cli_model("Gemini 4 Neon (XHigh)", &response, &options),
            Some(AntigravityCliDefault {
                model: "gemini-4-neon".into(),
                thought_level: Some("xhigh".into()),
            })
        );
        assert_eq!(
            resolve_antigravity_cli_model("gemini-4-neon-xhigh", &response, &options),
            Some(AntigravityCliDefault {
                model: "gemini-4-neon".into(),
                thought_level: Some("xhigh".into()),
            })
        );
        assert_eq!(
            resolve_antigravity_cli_model("Claude Opus 5.5 (Medium)", &response, &options),
            Some(AntigravityCliDefault {
                model: "claude-opus-5-5".into(),
                thought_level: Some("medium".into()),
            })
        );
        assert_eq!(
            resolve_antigravity_cli_model("Orchestrator (Neon)", &response, &options),
            Some(AntigravityCliDefault {
                model: "gemini-pro-orchestrator-neon".into(),
                thought_level: None,
            })
        );
        assert_eq!(
            resolve_antigravity_cli_model("Gateway Model (XHigh)", &response, &options),
            Some(AntigravityCliDefault {
                model: "gateway-model".into(),
                thought_level: Some("XHigh".into()),
            })
        );
        assert_eq!(
            resolve_antigravity_cli_model("Removed Model (High)", &response, &options),
            None
        );

        let thought = options
            .iter()
            .find(|option| option.kind == ExternalAgentOptionKind::ThoughtLevel)
            .unwrap();
        assert_eq!(
            resolve_thought_level_choice(thought, "XHigh").as_deref(),
            Some("xhigh")
        );
        assert_eq!(
            resolve_thought_level_choice(thought, "Extra").as_deref(),
            Some("xhigh")
        );
        assert_eq!(
            resolve_thought_level_choice(thought, "Extra High").as_deref(),
            Some("xhigh")
        );
    }

    #[test]
    fn resolves_antigravity_cli_model_without_legacy_models_and_with_legacy_only() {
        let config_only = json!({
            "configOptions": [
                {
                    "id": "model",
                    "name": "Model",
                    "category": "model",
                    "type": "select",
                    "currentValue": "gemini-4-neon",
                    "options": [{"value": "gemini-4-neon", "name": "Gemini 4 Neon"}]
                },
                {
                    "id": "thought_level",
                    "name": "Thinking Level",
                    "category": "thought_level",
                    "type": "select",
                    "currentValue": "high",
                    "options": [
                        {"value": "high", "name": "High"},
                        {"value": "xhigh", "name": "Extra"}
                    ]
                }
            ]
        });
        let options = config_options(&config_only);
        assert_eq!(
            resolve_antigravity_cli_model("Gemini 4 Neon (XHigh)", &config_only, &options),
            Some(AntigravityCliDefault {
                model: "gemini-4-neon".into(),
                thought_level: Some("XHigh".into()),
            })
        );

        let legacy_only = json!({
            "models": {
                "currentModelId": "gemini-4-neon-high",
                "availableModels": [
                    {"modelId": "gemini-4-neon-high", "name": "Gemini 4 Neon (High)"},
                    {"modelId": "gemini-4-neon-xhigh", "name": "Gemini 4 Neon (XHigh)"}
                ]
            }
        });
        let legacy_options = config_options(&legacy_only);
        assert_eq!(
            resolve_antigravity_cli_model("Gemini 4 Neon (XHigh)", &legacy_only, &legacy_options),
            Some(AntigravityCliDefault {
                model: "gemini-4-neon-xhigh".into(),
                thought_level: None,
            })
        );
    }
}
