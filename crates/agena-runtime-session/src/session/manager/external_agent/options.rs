use std::collections::BTreeSet;

use agena_domain::{
    ExternalAgentOption, ExternalAgentOptionChange, ExternalAgentOptionKind as Kind,
    ExternalAgentOptionType, ExternalAgentOptionValue, ExternalAgentOptions,
    text::truncate_utf8_prefix,
};
use agena_storage::kernel::ExternalAgentSelectionChange;

use super::*;

impl SessionManager {
    pub(in crate::session::manager) async fn inspect_external_agent_options(
        &self,
        id: i64,
        change: Option<ExternalAgentOptionChange>,
        preview: bool,
        refresh: bool,
    ) -> Result<ExternalAgentOptions, AppError> {
        if preview && change.is_some() {
            return Err(AppError::Config(
                "An ACP startup preview cannot change session options.".into(),
            ));
        }
        let session = session_id(id)?;
        self.require_writable_bot_history(id).await?;
        let configuration = read_with_busy_retry(session, "external_agent_options", || {
            self.kernel().reader.configuration(session)
        })
        .await?;
        let agent = configuration
            .external_agent
            .clone()
            .ok_or_else(|| AppError::Config("This session has no external agent.".into()))?;
        if let Some(read_only) = mirrored_subagent_options_guard(&configuration, change.as_ref())? {
            return Ok(read_only);
        }
        let spec = self.resolve_external_agent(&agent)?;
        let expected = &configuration.external_agent_selection;
        let link = configuration.native_session_link();
        let native_linked = link.is_some();
        let has_history = !read_with_busy_retry(session, "external_agent_options_history", || {
            self.kernel().reader.history(session, None, 1)
        })
        .await?
        .entries
        .is_empty();
        let can_prelink_empty = !has_history;
        let cached_options = &configuration.external_agent_state.options;
        let cached_ready = !cached_options.is_empty()
            && (agent != ExternalAgent::Antigravity || has_model_option(cached_options));
        if change.is_none()
            && !refresh
            && ((!preview && cached_ready) || (preview && native_linked))
        {
            return Ok(ExternalAgentOptions {
                selection: expected.clone(),
                options: cached_options.clone(),
                preview_commands: Vec::new(),
            });
        }
        let _permit = self.reserve_execution()?;
        let state = self.state_for_session(session).await?;
        let context = self
            .execution_context_for_execution(session, &state, None)
            .await?;
        let executor = state.executor.for_session_context_async(&context).await;
        let cwd = self.session_external_agent_cwd(&executor).await?;
        let additional_directories = super::lifecycle::directories_for_agent(
            &executor,
            &cwd,
            &configuration.external_agent_directories,
        )
        .await?;
        let previous = link
            .as_ref()
            .filter(|prior| prior.cwd == cwd)
            .map(|prior| prior.native_id.as_str());
        let is_unturned_prelinked = configuration.external_agent_resume.is_none()
            && link.as_ref().is_some_and(|prior| {
                matches!(
                    prior.resume_at,
                    Some(agena_storage::kernel::ExternalAgentHistoryAnchor { tail: None })
                )
            });
        let avoid_empty_mcp_resume =
            agent == ExternalAgent::Antigravity && previous.is_some() && !is_unturned_prelinked;

        let mut selection = expected.clone();
        if let Some(change) = &change {
            match &change.value {
                Some(value) => {
                    selection.insert(change.kind.clone(), value.clone());
                }
                None => {
                    selection.remove(&change.kind);
                }
            }
        }
        let mut cleared_option_kinds = BTreeSet::new();
        if let Some(change) = &change
            && change.value.is_none()
        {
            cleared_option_kinds.insert(change.kind.clone());
        }
        let model_changed = expected.get(&Kind::Model) != selection.get(&Kind::Model);
        if model_changed && !selection.contains_key(&Kind::Model) {
            selection.remove(&Kind::ThoughtLevel);
            cleared_option_kinds.insert(Kind::ThoughtLevel);
        }
        let cancel = self.shutdown.child_token();
        let warm_outcome = if !preview
            && !(refresh && change.is_none())
            && let Some(previous_id) = previous
            && control_plane::supports_concurrent_control_plane(&spec)
            && let Some(mut reclaimed) = self
                .take_idle_external_agent(session, &spec, &cwd, &additional_directories)
                .await
        {
            let warm_options_ready = !reclaimed.state.options.is_empty()
                && (agent != ExternalAgent::Antigravity
                    || has_model_option(&reclaimed.state.options));
            if reclaimed.resume.native_id == previous_id && warm_options_ready {
                let mut opened = acp::OpenedSession::from_reclaimed(
                    reclaimed.resume.native_id.clone(),
                    reclaimed.state,
                );
                let mut next_selection = selection.clone();
                let mut can_finish_warm = true;
                let mut apply_result = Ok(());
                if let Some(cleared) = change.as_ref().filter(|change| change.value.is_none()) {
                    match reclaimed
                        .client
                        .reset_warm_option_to_default(&mut opened, &cleared.kind, &cancel)
                        .await
                    {
                        Ok(true) => {}
                        Ok(false) => can_finish_warm = false,
                        Err(error) => apply_result = Err(error),
                    }
                }
                if can_finish_warm && apply_result.is_ok() {
                    for (kind, value) in selection.clone() {
                        if !opened.offers(&kind, &value) {
                            if change.is_none() {
                                continue;
                            }
                            if kind == Kind::ThoughtLevel && model_changed {
                                next_selection.remove(&kind);
                                continue;
                            }
                        }
                        if let Err(error) = reclaimed
                            .client
                            .set_option(&mut opened, &kind, &value, &cancel)
                            .await
                        {
                            apply_result = Err(error);
                            break;
                        }
                    }
                }
                if !can_finish_warm && apply_result.is_ok() {
                    reclaimed.client.close().await;
                    None
                } else {
                    match apply_result {
                        Ok(()) => {
                            selection = next_selection;
                            let options = opened.options;
                            self.park_external_agent(
                                reclaimed.client,
                                &spec,
                                &cwd,
                                &additional_directories,
                                reclaimed.resume,
                                opened.state,
                            )
                            .await;
                            Some((options, Vec::new(), None))
                        }
                        Err(error @ AppError::Config(_)) => {
                            self.park_external_agent(
                                reclaimed.client,
                                &spec,
                                &cwd,
                                &additional_directories,
                                reclaimed.resume,
                                opened.state,
                            )
                            .await;
                            return Err(error);
                        }
                        Err(AppError::Cancelled) => {
                            reclaimed.client.close().await;
                            return Err(AppError::Cancelled);
                        }
                        Err(error) => {
                            tracing::debug!(
                                agent = agent.id(),
                                %error,
                                "reclaimed idle ACP peer failed in-place option update; falling back to control plane"
                            );
                            reclaimed.client.close().await;
                            None
                        }
                    }
                }
            } else {
                reclaimed.client.close().await;
                None
            }
        } else {
            None
        };
        let (options, preview_commands, new_link) = if let Some(outcome) = warm_outcome {
            outcome
        } else {
            if !preview && previous.is_some() && change.is_some() {
                self.close_idle_external_agent(session).await;
            }
            if additional_directories.is_empty() {
                let session_context = if preview {
                    None
                } else {
                    let mut session_context = self
                        .external_agent_session_context(
                            &agent,
                            session,
                            &executor,
                            &state,
                            &context,
                            additional_directories,
                        )
                        .await;
                    session_context.overridden_option_kinds = selection.keys().cloned().collect();
                    session_context.cleared_option_kinds = cleared_option_kinds.clone();
                    Some(session_context)
                };
                let outcome = self
                    .external_control_plane
                    .inspect_options(
                        &spec,
                        super::control_plane::ControlOptionsRequest {
                            agent: &agent,
                            cwd: &cwd,
                            previous,
                            avoid_empty_mcp_resume,
                            previous_state: &configuration.external_agent_state,
                            selection: selection.clone(),
                            change: change.as_ref(),
                            model_changed,
                            preview,
                            native_linked,
                            can_prelink_empty,
                            session_context,
                        },
                        &self.control_tasks,
                        &self.shutdown,
                        &cancel,
                    )
                    .await?;
                selection = outcome.selection;
                (outcome.options, outcome.preview_commands, outcome.new_link)
            } else {
                self.prepare_exclusive_external_agent_spawn(&spec).await;
                let mut client = self.spawn_external_agent_with_directories(
                    spec.clone(),
                    &cwd,
                    &additional_directories,
                )?;
                let outcome = async {
                client.prepare_provider_routes(&cancel).await?;
                let clearing_option = change.as_ref().is_some_and(|item| item.value.is_none());
                if preview
                    || previous.is_none()
                    || change.is_none()
                    || (avoid_empty_mcp_resume && !model_changed && !clearing_option)
                {
                    match client
                        .session_options(&cwd, previous, &additional_directories, &cancel)
                        .await
                    {
                        Ok(Some(response)) => {
                            let mut advertised = config_options(&response);
                            if client.is_degraded_model_catalog(
                                &response,
                                &advertised,
                                Some(&configuration.external_agent_state),
                            ) {
                                return Err(client.model_catalog_unavailable_error());
                            }
                            if preview {
                                let commands = if !native_linked && client.uses_v2() {
                                    super::state::available_commands(&response["availableCommands"])
                                        .unwrap_or_default()
                                } else {
                                    Vec::new()
                                };
                                return Ok((advertised, commands, None));
                            }
                            if change.is_none() {
                                apply_advertised_option_overlay(
                                    &agent,
                                    &configuration.external_agent_state.options,
                                    &selection,
                                    &cleared_option_kinds,
                                    &mut advertised,
                                );
                                return Ok((advertised, Vec::new(), None));
                            }
                            if previous.is_none()
                                || (avoid_empty_mcp_resume && !model_changed && !clearing_option)
                            {
                                if model_changed
                                    && let Some(thought) = selection.get(&Kind::ThoughtLevel)
                                    && !option_offers(&advertised, &Kind::ThoughtLevel, thought)
                                    && selection.get(&Kind::Model).is_none_or(|model| {
                                        option_offers(&advertised, &Kind::Model, model)
                                    })
                                {
                                    selection.remove(&Kind::ThoughtLevel);
                                }
                                let missing = selection
                                    .iter()
                                    .find(|(kind, value)| !option_offers(&advertised, kind, value));
                                if let Some((missing_kind, _)) = missing {
                                    let parent_changed = selection.iter().any(|(kind, value)| {
                                        kind != missing_kind
                                            && advertised.iter().any(|option| {
                                                &option.kind == kind && option.current_value != *value
                                            })
                                    });
                                    if !parent_changed && !avoid_empty_mcp_resume {
                                        return Err(AppError::Config(format!(
                                            "{} no longer offers the selected {}. Open its options and choose an available value.",
                                            agent.label(),
                                            missing_kind.label(),
                                        )));
                                    }
                                } else {
                                    apply_advertised_option_overlay(
                                        &agent,
                                        &configuration.external_agent_state.options,
                                        &selection,
                                        &cleared_option_kinds,
                                        &mut advertised,
                                    );
                                    return Ok((advertised, Vec::new(), None));
                                }
                            }
                        }
                        Ok(None) => {}
                        Err(AppError::Cancelled) => return Err(AppError::Cancelled),
                        Err(error) if preview => return Err(error),
                        Err(error) => tracing::debug!(
                            %error,
                            "could not inspect ACP options without opening a session"
                        ),
                    }
                }
                if preview {
                    return Ok((Vec::new(), Vec::new(), None));
                }
                let mut session_context = self
                    .external_agent_session_context(
                        &agent,
                        session,
                        &executor,
                        &state,
                        &context,
                        additional_directories,
                    )
                    .await;
                session_context.overridden_option_kinds = selection.keys().cloned().collect();
                session_context.cleared_option_kinds = cleared_option_kinds.clone();
                let probe_previous = (!avoid_empty_mcp_resume)
                    .then_some(previous)
                    .flatten()
                    .map(|id| (id, &configuration.external_agent_state));
                let mut opened = client
                    .start_with_context(
                        &cwd,
                        None,
                        probe_previous,
                        false,
                        acp::OpenPurpose::Prompt,
                        &session_context,
                        &cancel,
                    )
                    .await?;
                let result = async {
                    if avoid_empty_mcp_resume
                        && !selection.contains_key(&Kind::Model)
                        && !cleared_option_kinds.contains(&Kind::Model)
                        && let Some(prev_model) = configuration
                            .external_agent_state
                            .options
                            .iter()
                            .find(|option| option.kind == Kind::Model)
                            .map(|option| option.current_value.clone())
                        && opened.offers(&Kind::Model, &prev_model)
                    {
                        client
                            .set_option(&mut opened, &Kind::Model, &prev_model, &cancel)
                            .await?;
                    }
                    for (kind, value) in selection.clone() {
                        if !opened.offers(&kind, &value) {
                            if change.is_none() {
                                continue;
                            }
                            if kind == Kind::ThoughtLevel && model_changed {
                                selection.remove(&kind);
                                continue;
                            }
                        }
                        client
                            .set_option(&mut opened, &kind, &value, &cancel)
                            .await?;
                    }
                    Ok::<_, AppError>(())
                }
                .await;
                let mut new_link = None;
                if opened.resumed {
                    client.close_native_session_if_supported(&opened.id).await;
                } else if result.is_ok()
                    && client.can_reopen_session()
                    && previous.is_none()
                    && can_prelink_empty
                {
                    client.close_native_session_if_supported(&opened.id).await;
                    new_link = Some(ExternalAgentLink {
                        native_id: opened.id.clone(),
                        cwd: cwd.clone(),
                        incarnation: None,
                        resume_at: Some(agena_storage::kernel::ExternalAgentHistoryAnchor {
                            tail: None,
                        }),
                    });
                } else {
                    client.close_ephemeral(&opened, &cancel).await;
                }
                result?;
                if avoid_empty_mcp_resume {
                    apply_advertised_option_overlay(
                        &agent,
                        &configuration.external_agent_state.options,
                        &selection,
                        &cleared_option_kinds,
                        &mut opened.options,
                    );
                }
                Ok::<_, AppError>((opened.options, opened.state.commands, new_link))
            }
            .await;
                self.record_external_agent_memo(&spec, &client);
                self.retire_external_agent_client(client).await;
                outcome?
            }
        };
        if new_link.is_some() {
            self.invalidate_external_agent_control_plane(&agent, false)
                .await;
        }

        if !preview
            && (change.is_some()
                || new_link.is_some()
                || (!options.is_empty() && configuration.external_agent_state.options != options)
                || (!preview_commands.is_empty()
                    && configuration.external_agent_state.commands != preview_commands))
        {
            let request = RequestId::new();
            let update = SessionConfigurationChange {
                external_agent_link: new_link,
                external_agent_selection: change.is_some().then(|| ExternalAgentSelectionChange {
                    expected: expected.clone(),
                    selection: selection.clone(),
                }),
                external_agent_options: (!options.is_empty()).then(|| options.clone()),
                external_agent_commands: (!preview_commands.is_empty())
                    .then(|| preview_commands.clone()),
                ..Default::default()
            };
            let bound_new_link = update.external_agent_link.is_some();
            persist(|| {
                self.kernel()
                    .sessions
                    .configure(request, session, update.clone())
            })
            .await
            .map_err(kernel_error)?;
            if bound_new_link && self.is_acp_scope() {
                self.sync_persisted_acp_session_permissions_preserving_existing(session)
                    .await;
            }
        }
        Ok(ExternalAgentOptions {
            selection,
            options,
            preview_commands,
        })
    }
}

fn mirrored_subagent_options_guard(
    configuration: &agena_storage::kernel::SessionConfiguration,
    change: Option<&ExternalAgentOptionChange>,
) -> Result<Option<ExternalAgentOptions>, AppError> {
    if !is_mirrored_acp_subagent(configuration) {
        return Ok(None);
    }
    if change.is_some() {
        return Err(mirrored_subagent_read_only_error());
    }
    Ok(Some(ExternalAgentOptions {
        selection: configuration.external_agent_selection.clone(),
        options: configuration.external_agent_state.options.clone(),
        preview_commands: Vec::new(),
    }))
}

pub(super) fn option_offers(options: &[ExternalAgentOption], kind: &Kind, value: &str) -> bool {
    options.iter().any(|option| {
        &option.kind == kind && option.choices.iter().any(|choice| choice.value == value)
    })
}

pub(super) fn has_model_option(options: &[ExternalAgentOption]) -> bool {
    options
        .iter()
        .any(|option| option.kind == Kind::Model && !option.choices.is_empty())
}

pub(super) fn apply_advertised_option_overlay(
    agent: &ExternalAgent,
    previous_options: &[ExternalAgentOption],
    selection: &std::collections::BTreeMap<Kind, String>,
    cleared: &BTreeSet<Kind>,
    advertised: &mut [ExternalAgentOption],
) {
    if *agent == ExternalAgent::Antigravity {
        let prev_model = previous_options
            .iter()
            .find(|option| option.kind == Kind::Model)
            .map(|option| option.current_value.as_str());
        let selected_model = selection.get(&Kind::Model).map(String::as_str);
        for prev in previous_options {
            if selection.contains_key(&prev.kind) || cleared.contains(&prev.kind) {
                continue;
            }
            if prev.kind == Kind::ThoughtLevel
                && selected_model.is_some()
                && selected_model != prev_model
            {
                continue;
            }
            if let Some(option) = advertised
                .iter_mut()
                .find(|option| option.kind == prev.kind)
                && option
                    .choices
                    .iter()
                    .any(|choice| choice.value == prev.current_value)
            {
                option.current_value.clone_from(&prev.current_value);
            }
        }
    }
    for (kind, value) in selection {
        if let Some(option) = advertised.iter_mut().find(|option| &option.kind == kind)
            && option.choices.iter().any(|choice| choice.value == *value)
        {
            option.current_value = value.clone();
        }
    }
}

/// Preserves previously known `model` and `thought_level` options when a later
/// setup response or `config_option_update` omits the model catalog entirely
/// (for example when `agy` fails to fetch its model catalog during an upstream
/// network outage).
pub(super) fn preserve_missing_model_options(
    previous: &[ExternalAgentOption],
    next: Vec<ExternalAgentOption>,
) -> Vec<ExternalAgentOption> {
    if !has_model_option(previous) || has_model_option(&next) {
        return next;
    }
    if next.is_empty() {
        return previous.to_vec();
    }
    let mut merged = Vec::with_capacity(previous.len().max(next.len()));
    for option in previous {
        if matches!(option.kind, Kind::Model | Kind::ThoughtLevel)
            && !next.iter().any(|item| item.kind == option.kind)
        {
            merged.push(option.clone());
        }
    }
    merged.extend(next);
    merged
}

pub(super) fn config_options(response: &Value) -> Vec<ExternalAgentOption> {
    if let Some(options) = response["configOptions"].as_array() {
        let parsed = parse_options(options);
        if !parsed.is_empty() || (response["modes"].is_null() && response["models"].is_null()) {
            return parsed;
        }
    }
    let mut legacy = Vec::new();
    if let Some(model) = parse_legacy_models(&response["models"]) {
        legacy.push(model);
    }
    if let Some(mode) = parse_legacy_modes(&response["modes"]) {
        legacy.push(mode);
    }
    legacy
}

fn parse_legacy_models(models: &Value) -> Option<ExternalAgentOption> {
    let current = option_id(&models["currentModelId"])?;
    let mut seen = BTreeSet::new();
    let choices = models["availableModels"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|model| parse_choice(model, "modelId", None))
        .filter(|choice| seen.insert(choice.value.clone()))
        .take(256)
        .collect::<Vec<_>>();
    if choices.is_empty() {
        return None;
    }
    Some(ExternalAgentOption {
        id: "model".into(),
        kind: Kind::Model,
        name: "Model".into(),
        description: None,
        category: Some("model".into()),
        value_type: ExternalAgentOptionType::Select,
        legacy_mode: false,
        legacy_model: true,
        current_value: current.to_owned(),
        choices,
    })
}

fn parse_legacy_modes(modes: &Value) -> Option<ExternalAgentOption> {
    let current = option_id(&modes["currentModeId"])?;
    let mut seen = BTreeSet::new();
    let choices = modes["availableModes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|mode| parse_choice(mode, "id", None))
        .filter(|choice| seen.insert(choice.value.clone()))
        .take(256)
        .collect::<Vec<_>>();
    if choices.is_empty() {
        return None;
    }
    Some(ExternalAgentOption {
        id: "mode".into(),
        kind: Kind::Mode,
        name: "Mode".into(),
        description: None,
        category: Some("mode".into()),
        value_type: ExternalAgentOptionType::Select,
        legacy_mode: true,
        legacy_model: false,
        current_value: current.to_owned(),
        choices,
    })
}

fn parse_options(options: &[Value]) -> Vec<ExternalAgentOption> {
    let mut parsed: Vec<ExternalAgentOption> = Vec::new();
    let mut advertised_ids = BTreeSet::new();
    for option in options {
        if parsed.len() >= 64 {
            break;
        }
        let Some(id) = option_id(&option["id"]).or_else(|| option_id(&option["configId"])) else {
            continue;
        };
        if !advertised_ids.insert(id) {
            continue;
        }
        let category = option["category"].as_str();
        let mut kind = match category {
            Some("model") => Kind::Model,
            Some("thought_level") => Kind::ThoughtLevel,
            Some("mode") => Kind::Mode,
            _ => Kind::Config(id.to_owned()),
        };
        if parsed.iter().any(|item| item.kind == kind) {
            kind = Kind::Config(id.to_owned());
        }
        let (value_type, current_value, choices) = match option["type"].as_str() {
            Some("select") => {
                let Some(current) = option_id(&option["currentValue"]) else {
                    continue;
                };
                (
                    ExternalAgentOptionType::Select,
                    current.to_owned(),
                    select_choices(option),
                )
            }
            Some("boolean") => {
                let Some(current) = option["currentValue"].as_bool() else {
                    continue;
                };
                let choices = [(false, "Off"), (true, "On")]
                    .into_iter()
                    .map(|(value, name)| ExternalAgentOptionValue {
                        value: value.to_string(),
                        name: name.into(),
                        description: None,
                        group: None,
                    })
                    .collect();
                (
                    ExternalAgentOptionType::Boolean,
                    current.to_string(),
                    choices,
                )
            }
            _ => continue,
        };
        if !choices.is_empty() {
            parsed.push(ExternalAgentOption {
                id: id.to_owned(),
                kind,
                name: display_text(&option["name"], 256).unwrap_or_else(|| id.to_owned()),
                description: display_text(&option["description"], 512),
                category: display_text(&option["category"], 128),
                value_type,
                legacy_mode: false,
                legacy_model: false,
                current_value,
                choices,
            });
        }
    }
    parsed
}

fn select_choices(option: &Value) -> Vec<ExternalAgentOptionValue> {
    let mut seen = BTreeSet::new();
    let mut parsed = Vec::new();
    for item in option["options"].as_array().into_iter().flatten() {
        if let Some(group_items) = item["options"].as_array() {
            let group_label = display_text(&item["name"], 128)
                .or_else(|| display_text(&item["group"], 128))
                .or_else(|| display_text(&item["groupId"], 128));
            for entry in group_items {
                if parsed.len() >= 256 {
                    return parsed;
                }
                if let Some(choice) = parse_choice(entry, "value", group_label.as_deref())
                    && seen.insert(choice.value.clone())
                {
                    parsed.push(choice);
                }
            }
        } else {
            if parsed.len() >= 256 {
                break;
            }
            if let Some(choice) = parse_choice(item, "value", None)
                && seen.insert(choice.value.clone())
            {
                parsed.push(choice);
            }
        }
    }
    parsed
}

fn parse_choice(item: &Value, key: &str, group: Option<&str>) -> Option<ExternalAgentOptionValue> {
    let value = option_id(&item[key])?;
    Some(ExternalAgentOptionValue {
        value: value.to_owned(),
        name: display_text(&item["name"], 256).unwrap_or_else(|| value.to_owned()),
        description: display_text(&item["description"], 512),
        group: group.map(str::to_owned),
    })
}

pub(super) fn apply_options_update(state: &mut ExternalAgentState, update: &Value) -> bool {
    if update["sessionUpdate"] == "config_option_update" {
        let Some(options) = update["configOptions"].as_array() else {
            return false;
        };
        let next = preserve_missing_model_options(&state.options, parse_options(options));
        if state.options == next {
            return false;
        }
        state.options = next;
        return true;
    }
    let Some(current) = option_id(&update["currentModeId"]) else {
        return false;
    };
    let Some(mode) = state
        .options
        .iter_mut()
        .find(|option| option.kind == Kind::Mode)
    else {
        return false;
    };
    if mode.current_value == current {
        return false;
    }
    mode.current_value = current.into();
    true
}

fn option_id(value: &Value) -> Option<&str> {
    value.as_str().filter(|value| {
        !value.trim().is_empty() && value.len() <= 4096 && !value.chars().any(char::is_control)
    })
}

fn display_text(value: &Value, max: usize) -> Option<String> {
    let value = value.as_str()?.trim();
    (!value.is_empty()).then(|| truncate_utf8_prefix(value, max).text.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn config_options_preserves_select_groups() {
        let response = json!({
            "configOptions": [{
                "id": "model",
                "name": "Model",
                "category": "model",
                "type": "select",
                "currentValue": "gemini-4-neon",
                "options": [
                    {
                        "group": "google",
                        "name": "Google",
                        "options": [
                            {"value": "gemini-4-neon", "name": "Gemini 4 Neon"},
                            {"value": "gemini-4-argon", "name": "Gemini 4 Argon"}
                        ]
                    },
                    {
                        "group": "anthropic",
                        "name": "Anthropic",
                        "options": [
                            {"value": "claude-sonnet", "name": "Claude Sonnet"}
                        ]
                    }
                ]
            }]
        });
        let parsed = config_options(&response);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].kind, Kind::Model);
        assert!(!parsed[0].legacy_model);
        assert_eq!(
            parsed[0]
                .choices
                .iter()
                .map(|c| (c.value.as_str(), c.group.as_deref()))
                .collect::<Vec<_>>(),
            vec![
                ("gemini-4-neon", Some("Google")),
                ("gemini-4-argon", Some("Google")),
                ("claude-sonnet", Some("Anthropic")),
            ]
        );
    }

    #[test]
    fn config_options_falls_back_to_legacy_v1_models_and_modes() {
        let response = json!({
            "models": {
                "currentModelId": "model-a",
                "availableModels": [
                    {"modelId": "model-a", "name": "Model A", "description": "Fast"},
                    {"modelId": "model-b", "name": "Model B"}
                ]
            },
            "modes": {
                "currentModeId": "ask",
                "availableModes": [
                    {"id": "ask", "name": "Ask"},
                    {"id": "code", "name": "Code"}
                ]
            }
        });
        let parsed = config_options(&response);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].kind, Kind::Model);
        assert!(parsed[0].legacy_model);
        assert!(!parsed[0].legacy_mode);
        assert_eq!(parsed[0].current_value, "model-a");
        assert_eq!(parsed[0].choices.len(), 2);
        assert_eq!(parsed[1].kind, Kind::Mode);
        assert!(parsed[1].legacy_mode);
        assert!(!parsed[1].legacy_model);
        assert_eq!(parsed[1].current_value, "ask");
    }

    #[test]
    fn config_options_prefers_config_options_over_legacy_fields() {
        let response = json!({
            "models": {
                "currentModelId": "legacy-model",
                "availableModels": [{"modelId": "legacy-model", "name": "Legacy"}]
            },
            "modes": {
                "currentModeId": "legacy-mode",
                "availableModes": [{"id": "legacy-mode", "name": "Legacy Mode"}]
            },
            "configOptions": [{
                "id": "model",
                "name": "Model",
                "category": "model",
                "type": "select",
                "currentValue": "modern-model",
                "options": [{"value": "modern-model", "name": "Modern"}]
            }]
        });
        let parsed = config_options(&response);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].current_value, "modern-model");
        assert!(!parsed[0].legacy_model);
    }

    #[test]
    fn preserve_missing_model_options_retains_model_and_thought_when_catalog_drops() {
        let full = config_options(&json!({
            "configOptions": [
                {
                    "id": "model",
                    "name": "Model",
                    "category": "model",
                    "type": "select",
                    "currentValue": "gemini-4-neon",
                    "options": [
                        {"value": "gemini-4-neon", "name": "Gemini 4 Neon"},
                        {"value": "gemini-pro-orchestrator-neon", "name": "Orchestrator"}
                    ]
                },
                {
                    "id": "thought_level",
                    "name": "Thinking Level",
                    "category": "thought_level",
                    "type": "select",
                    "currentValue": "xhigh",
                    "options": [
                        {"value": "high", "name": "High"},
                        {"value": "xhigh", "name": "Extra"}
                    ]
                },
                {
                    "id": "mode",
                    "name": "Mode",
                    "category": "mode",
                    "type": "select",
                    "currentValue": "default",
                    "options": [
                        {"value": "default", "name": "Default"},
                        {"value": "plan", "name": "Plan"}
                    ]
                }
            ]
        }));

        // Degraded empty response retains full prior options.
        let after_empty = preserve_missing_model_options(&full, Vec::new());
        assert_eq!(after_empty, full);

        // Degraded mode-only response preserves model & thought_level while keeping updated mode.
        let mode_only = config_options(&json!({
            "configOptions": [{
                "id": "mode",
                "name": "Mode",
                "category": "mode",
                "type": "select",
                "currentValue": "plan",
                "options": [
                    {"value": "default", "name": "Default"},
                    {"value": "plan", "name": "Plan"}
                ]
            }]
        }));
        let merged = preserve_missing_model_options(&full, mode_only);
        assert_eq!(merged.len(), 3);
        assert_eq!(merged[0].kind, Kind::Model);
        assert_eq!(merged[0].current_value, "gemini-4-neon");
        assert_eq!(merged[1].kind, Kind::ThoughtLevel);
        assert_eq!(merged[1].current_value, "xhigh");
        assert_eq!(merged[2].kind, Kind::Mode);
        assert_eq!(merged[2].current_value, "plan");

        // Legitimate switch to a model without thought_level removes thought_level normally.
        let no_thought = config_options(&json!({
            "configOptions": [
                {
                    "id": "model",
                    "name": "Model",
                    "category": "model",
                    "type": "select",
                    "currentValue": "gemini-pro-orchestrator-neon",
                    "options": [
                        {"value": "gemini-4-neon", "name": "Gemini 4 Neon"},
                        {"value": "gemini-pro-orchestrator-neon", "name": "Orchestrator"}
                    ]
                },
                {
                    "id": "mode",
                    "name": "Mode",
                    "category": "mode",
                    "type": "select",
                    "currentValue": "default",
                    "options": [{"value": "default", "name": "Default"}]
                }
            ]
        }));
        let switched = preserve_missing_model_options(&full, no_thought.clone());
        assert_eq!(switched, no_thought);

        // When previous options never had a model option, an empty update still clears them.
        let non_model = config_options(&json!({
            "configOptions": [{
                "id": "fast",
                "name": "Fast",
                "type": "boolean",
                "currentValue": true
            }]
        }));
        assert!(preserve_missing_model_options(&non_model, Vec::new()).is_empty());

        // `apply_options_update` also protects against degraded config_option_update frames.
        let mut state = ExternalAgentState {
            options: full.clone(),
            ..Default::default()
        };
        assert!(!apply_options_update(
            &mut state,
            &json!({"sessionUpdate": "config_option_update", "configOptions": []})
        ));
        assert_eq!(state.options, full);
    }

    #[test]
    fn mirrored_subagent_options_guard_rejects_changes_and_returns_cached_snapshot_for_reads() {
        let cached_options = config_options(&json!({
            "configOptions": [{
                "id": "model",
                "name": "Model",
                "category": "model",
                "type": "select",
                "currentValue": "gemini-4-neon",
                "options": [{"value": "gemini-4-neon", "name": "Gemini 4 Neon"}]
            }]
        }));
        let mut selection = std::collections::BTreeMap::new();
        selection.insert(Kind::Model, "gemini-4-neon".to_owned());

        let mirrored = agena_storage::kernel::SessionConfiguration {
            parent_session_id: Some(SessionId::try_from(1).unwrap()),
            relation_kind: agena_domain::SessionRelationKind::Subagent,
            external_agent: Some(ExternalAgent::Antigravity),
            external_agent_mirrored: true,
            external_agent_selection: selection.clone(),
            external_agent_state: ExternalAgentState {
                options: cached_options.clone(),
                ..Default::default()
            },
            ..Default::default()
        };

        // Read-only inspection (including when opening a mirrored subagent) returns
        // the cached snapshot without launching an external agent control plane.
        let read_only = mirrored_subagent_options_guard(&mirrored, None)
            .unwrap()
            .expect("mirrored subagent should short-circuit read-only options");
        assert_eq!(read_only.selection, selection);
        assert_eq!(read_only.options, cached_options);
        assert!(read_only.preview_commands.is_empty());

        // Empty cached state still returns an empty read-only snapshot cleanly.
        let mirrored_empty = agena_storage::kernel::SessionConfiguration {
            parent_session_id: Some(SessionId::try_from(1).unwrap()),
            relation_kind: agena_domain::SessionRelationKind::Subagent,
            external_agent: Some(ExternalAgent::Antigravity),
            external_agent_mirrored: true,
            ..Default::default()
        };
        let empty_read_only = mirrored_subagent_options_guard(&mirrored_empty, None)
            .unwrap()
            .expect("empty mirrored subagent should return empty read-only options");
        assert!(empty_read_only.selection.is_empty());
        assert!(empty_read_only.options.is_empty());
        assert!(empty_read_only.preview_commands.is_empty());

        // Mutating an option on a mirrored subagent is rejected with read-only error.
        let change = ExternalAgentOptionChange {
            kind: Kind::Model,
            value: Some("gemini-4-argon".to_owned()),
        };
        let err = mirrored_subagent_options_guard(&mirrored, Some(&change)).unwrap_err();
        assert!(matches!(err, AppError::Config(_)));
        assert!(err.to_string().contains("read-only"));
        assert!(err.to_string().contains("parent session"));

        // Root ACP sessions bypass the guard and continue to live option handling.
        let root_acp = agena_storage::kernel::SessionConfiguration {
            relation_kind: agena_domain::SessionRelationKind::Root,
            external_agent: Some(ExternalAgent::Antigravity),
            ..Default::default()
        };
        assert!(
            mirrored_subagent_options_guard(&root_acp, None)
                .unwrap()
                .is_none()
        );
        assert!(
            mirrored_subagent_options_guard(&root_acp, Some(&change))
                .unwrap()
                .is_none()
        );
    }
}
