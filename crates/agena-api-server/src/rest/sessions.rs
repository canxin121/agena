use agena_application::dto::SessionPermissionUpdateRequest;

#[derive(Debug, Clone, Deserialize, Default)]
/// Query parameters for listing additional working directories on a session.
pub struct WorkingDirectoriesQuery {
    #[serde(default)]
    pub detailed: bool,
}

#[derive(Debug, Clone, Deserialize, Default)]
/// Query parameters identifying a working directory path to remove from a session.
pub struct RemoveWorkingDirectoryQuery {
    #[serde(default)]
    pub path: Option<std::path::PathBuf>,
}

/// HTTP handler listing additional working directories registered for a session.
pub async fn list_working_directories(
    crate::state::SessionScope(state): crate::state::SessionScope,
    Path(session_id): Path<i64>,
    AxumQuery(query): AxumQuery<WorkingDirectoriesQuery>,
) -> Result<axum::response::Response, ServerError> {
    if query.detailed {
        Ok(Json(
            state
                .service()
                .list_working_directories_view(session_id)
                .await?,
        )
        .into_response())
    } else {
        Ok(Json(state.service().list_working_directories(session_id).await?).into_response())
    }
}

/// HTTP handler registering an additional working directory for a session.
pub async fn register_working_directory(
    crate::state::SessionScope(state): crate::state::SessionScope,
    Path(session_id): Path<i64>,
    Json(request): Json<agena_domain::RegisterSessionWorkingDirectory>,
) -> Result<impl IntoResponse, ServerError> {
    Ok(Json(
        state
            .service()
            .register_working_directory(session_id, request)
            .await?,
    ))
}

/// HTTP handler removing a registered working directory from a session.
pub async fn remove_working_directory(
    crate::state::SessionScope(state): crate::state::SessionScope,
    Path(session_id): Path<i64>,
    AxumQuery(query): AxumQuery<RemoveWorkingDirectoryQuery>,
    body: Option<Json<agena_domain::RemoveSessionWorkingDirectory>>,
) -> Result<impl IntoResponse, ServerError> {
    let request = match (body, query.path) {
        (Some(Json(req)), _) => req,
        (None, Some(path)) => agena_domain::RemoveSessionWorkingDirectory { path },
        (None, None) => agena_domain::RemoveSessionWorkingDirectory {
            path: std::path::PathBuf::new(),
        },
    };
    Ok(Json(
        state
            .service()
            .remove_working_directory(session_id, request)
            .await?,
    ))
}

/// HTTP handler listing persisted checkpoints recorded for a session.
pub async fn list_session_checkpoints(
    crate::state::SessionScope(state): crate::state::SessionScope,
    Path(session_id): Path<i64>,
) -> Result<impl IntoResponse, ServerError> {
    Ok(Json(
        state.service().list_session_checkpoints(session_id).await?,
    ))
}

/// HTTP handler returning the active agent-team state for a session.
pub async fn get_session_team(
    State(state): State<AppState>,
    Path(session_id): Path<i64>,
) -> Result<impl IntoResponse, ServerError> {
    Ok(Json(state.service().session_team(session_id).await?))
}

/// HTTP handler shutting down the active agent team in a session.
pub async fn shutdown_session_team(
    State(state): State<AppState>,
    Path(session_id): Path<i64>,
    body: Option<Json<agena_domain::agent_teams::AgentTeamShutdownHttpRequest>>,
) -> Result<impl IntoResponse, ServerError> {
    let request = body.map(|Json(req)| req).unwrap_or_default();
    Ok(Json(
        state
            .service()
            .shutdown_session_team(session_id, request)
            .await?,
    ))
}

/// HTTP handler computing the Git diff for a teammate's isolated worktree.
pub async fn get_session_team_worktree_diff(
    State(state): State<AppState>,
    Path((session_id, target)): Path<(i64, String)>,
) -> Result<impl IntoResponse, ServerError> {
    Ok(Json(
        state
            .service()
            .session_team_worktree_diff(session_id, target)
            .await?,
    ))
}

/// HTTP handler integrating a teammate's isolated worktree into the main workspace.
pub async fn integrate_session_team_worktree(
    State(state): State<AppState>,
    Path((session_id, target)): Path<(i64, String)>,
    body: Option<Json<agena_domain::agent_teams::AgentTeamWorktreeIntegrateHttpRequest>>,
) -> Result<impl IntoResponse, ServerError> {
    let request = body.map(|Json(req)| req).unwrap_or_default();
    Ok(Json(
        state
            .service()
            .session_team_worktree_integrate(session_id, target, request)
            .await?,
    ))
}

/// HTTP handler discarding a teammate's isolated worktree.
pub async fn discard_session_team_worktree(
    State(state): State<AppState>,
    Path((session_id, target)): Path<(i64, String)>,
    body: Option<Json<agena_domain::agent_teams::AgentTeamWorktreeDiscardHttpRequest>>,
) -> Result<impl IntoResponse, ServerError> {
    let request = body.map(|Json(req)| req).unwrap_or_default();
    Ok(Json(
        state
            .service()
            .session_team_worktree_discard(session_id, target, request)
            .await?,
    ))
}

/// HTTP handler computing the file diff between the workspace and a session checkpoint.
pub async fn get_session_checkpoint_diff(
    crate::state::SessionScope(state): crate::state::SessionScope,
    Path((session_id, entry_id)): Path<(i64, i64)>,
) -> Result<impl IntoResponse, ServerError> {
    Ok(Json(
        state
            .service()
            .session_checkpoint_diff(session_id, entry_id)
            .await?,
    ))
}

#[derive(Debug, Clone, Deserialize, Default)]
/// Query parameters controlling session overview projection options.
pub struct SessionOverviewQuery {
    #[serde(default)]
    pub workspace_id: Option<i64>,
    #[serde(default = "default_recent_limit")]
    pub recent_limit: u64,
}

const fn default_recent_limit() -> u64 {
    50
}

/// HTTP handler returning the high-level session overview.
pub async fn session_overview(
    State(state): State<AppState>,
    AxumQuery(query): AxumQuery<SessionOverviewQuery>,
) -> Result<impl IntoResponse, ServerError> {
    Ok(Json(
        state
            .application()
            .session_overview(query.workspace_id, query.recent_limit)
            .await?,
    ))
}

async fn assert_if_match_session_version(
    state: &AppState,
    session_id: i64,
    headers: &HeaderMap,
) -> Result<(), ServerError> {
    let Some(expected_version) = if_match_version(headers)? else {
        return Ok(());
    };
    state
        .service()
        .assert_session_version(session_id, expected_version)
        .await
        .map_err(server_error_from_application)?;
    Ok(())
}

/// HTTP handler listing sessions matching the requested filter and pagination parameters.
pub async fn list_sessions(
    State(state): State<AppState>,
    AxumQuery(query): AxumQuery<SessionListQuery>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, ServerError> {
    if state.service().is_acp_scope() {
        let page = state
            .service()
            .list_sessions(query)
            .await
            .map_err(server_error_from_application)?;
        let bytes = crate::json_codec::encode_bytes(page).await?;
        return Ok(crate::json_codec::bytes_response(bytes));
    }
    if query.owner_bot_id.is_some()
        || query.owner_surface.is_some()
        || (query.parent_id.is_some() && query.workspace_id.is_none())
    {
        // Global Bot conversations do not advance project list clocks. Hash
        // this bounded page for owner and unscoped parent queries.
        let page = state
            .service()
            .list_sessions(query)
            .await
            .map_err(server_error_from_application)?;
        let bytes = crate::json_codec::encode_bytes(page).await?;
        let read = crate::revisions::ConditionalRead::for_bytes(&state, &bytes);
        if let Some(response) = read.not_modified(&headers) {
            return Ok(response);
        }
        return Ok(read.headers(crate::json_codec::bytes_response(bytes)));
    }
    let bucket = query.bucket.map(|bucket| {
        serde_json::to_value(bucket)
            .expect("bucket")
            .as_str()
            .expect("bucket string")
            .to_owned()
    });
    let key = query.workspace_id.map_or_else(
        || match query.bucket {
            Some(_) => format!(
                "sessions:bucket:{}{}",
                bucket.as_ref().unwrap(),
                if query.count_only { ":count" } else { "" }
            ),
            None => "sessions".into(),
        },
        |id| {
            let base = format!("workspace:{id}:sessions");
            // Bucket keys cover every hierarchy subset of that bucket. Other
            // lists have clocks for roots or one parent's immediate children.
            if let Some(bucket) = &bucket {
                format!("{base}:bucket:{bucket}")
            } else if let Some(parent) = query.parent_id {
                format!("{base}:parent:{parent}")
            } else if query.roots {
                format!("{base}:roots")
            } else {
                base
            }
        },
    );
    let read = crate::revisions::ConditionalRead::new(&state, &key).await?;
    if let Some(response) = read.not_modified(&headers) {
        return Ok(response);
    }
    let page = state
        .service()
        .list_sessions(query)
        .await
        .map_err(server_error_from_application)?;
    read.json(page).await
}

/// HTTP handler fetching a single session resource by id.
pub async fn get_session(
    crate::state::SessionScope(state): crate::state::SessionScope,
    Path(session_id): Path<i64>,
) -> Result<impl IntoResponse, ServerError> {
    json_http_found(state.service().get_session(session_id), || {
        format!("session not found: {session_id}")
    })
    .await
}

/// HTTP handler returning the full execution state snapshot for a session.
pub async fn get_session_state(
    crate::state::SessionScope(state): crate::state::SessionScope,
    Path(session_id): Path<i64>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, ServerError> {
    let read =
        crate::revisions::ConditionalRead::new(&state, &format!("session:{session_id}:state"))
            .await?;
    if let Some(response) = read.not_modified(&headers) {
        return Ok(response);
    }
    read.json(
        state
            .application()
            .session_execution_shell(session_id)
            .await?,
    )
    .await
}

/// HTTP handler fetching status for a specific execution attempt.
pub async fn get_execution_attempt(
    crate::state::SessionScope(state): crate::state::SessionScope,
    Path((session_id, execution_id, attempt_generation)): Path<(i64, uuid::Uuid, i64)>,
) -> Result<impl IntoResponse, ServerError> {
    // Settlement changes after the durable terminal commit, so a session
    // revision ETag cannot safely cache this observation.
    Ok(Json(
        state
            .application()
            .execution_attempt(session_id, execution_id, attempt_generation)
            .await?,
    ))
}

/// HTTP handler cancelling an active execution attempt.
pub async fn cancel_execution_attempt(
    crate::state::SessionScope(state): crate::state::SessionScope,
    Path((session_id, execution_id, attempt_generation)): Path<(i64, uuid::Uuid, i64)>,
) -> Result<impl IntoResponse, ServerError> {
    Ok(Json(
        state
            .application()
            .cancel_execution_attempt(session_id, execution_id, attempt_generation)
            .await?,
    ))
}

/// HTTP handler returning a preview of the assembled system/user prompt for a session.
pub async fn get_session_prompt_preview(
    crate::state::SessionScope(state): crate::state::SessionScope,
    Path(session_id): Path<i64>,
) -> Result<impl IntoResponse, ServerError> {
    let queries = state.application().session_query_service()?;
    let preview = queries
        .prompt_preview(session_id)
        .await
        .map_err(|error| ServerError::internal_error(&error))?;
    Ok(Json(preview))
}

/// HTTP handler returning aggregated token and cost metrics for a session.
pub async fn get_session_cost(
    crate::state::SessionScope(state): crate::state::SessionScope,
    Path(session_id): Path<i64>,
) -> Result<impl IntoResponse, ServerError> {
    if state.service().get_session(session_id).await?.is_none() {
        return Err(ServerError::not_found("The session was not found."));
    }
    let queries = state.application().session_query_service()?;
    Ok(Json(
        queries
            .session_cost_summary(session_id)
            .await
            .map_err(|error| ServerError::internal_error(&error))?,
    ))
}

/// HTTP handler updating the active provider, model, or mode selection for a session.
pub async fn replace_session_selection(
    crate::state::SessionScope(state): crate::state::SessionScope,
    Path(session_id): Path<i64>,
    headers: HeaderMap,
    Json(request): Json<SessionRunRequestBody>,
) -> Result<impl IntoResponse, ServerError> {
    assert_if_match_session_version(&state, session_id, &headers).await?;
    Ok(Json(
        state
            .update_session_selection(session_id, request.options)
            .await?,
    ))
}

/// HTTP handler listing available external agent backends.
pub async fn list_external_agents(
    State(state): State<AppState>,
) -> Result<impl IntoResponse, ServerError> {
    Ok((
        [(axum::http::header::CACHE_CONTROL, "no-store")],
        Json(
            state
                .acp_application()?
                .service()
                .list_external_agents()
                .await?,
        ),
    ))
}

/// HTTP handler returning stored authentication state for an external agent backend.
pub async fn external_agent_auth_by_agent(
    State(state): State<AppState>,
    Path(agent): Path<String>,
    Json(action): Json<agena_domain::ExternalAgentAuthAction>,
) -> Result<impl IntoResponse, ServerError> {
    let agent = agena_domain::ExternalAgent::try_from(agent).map_err(ServerError::bad_request)?;
    Ok((
        [(axum::http::header::CACHE_CONTROL, "no-store")],
        Json(
            state
                .acp_application()?
                .service()
                .external_agent_auth_by_agent(agent, action)
                .await?,
        ),
    ))
}

/// Query parameters for inspecting live external agent quota.
#[derive(Debug, Default, serde::Deserialize)]
pub struct ExternalAgentQuotaQuery {
    #[serde(default)]
    pub refresh: bool,
}

/// HTTP handler inspecting live usage quota for an external agent backend.
pub async fn external_agent_quota_by_agent(
    State(state): State<AppState>,
    Path(agent): Path<String>,
    axum::extract::Query(query): axum::extract::Query<ExternalAgentQuotaQuery>,
) -> Result<impl IntoResponse, ServerError> {
    let agent = agena_domain::ExternalAgent::try_from(agent).map_err(ServerError::bad_request)?;
    Ok((
        [(axum::http::header::CACHE_CONTROL, "no-store")],
        Json(
            state
                .acp_application()?
                .service()
                .external_agent_quota_by_agent(agent, query.refresh)
                .await?,
        ),
    ))
}

/// HTTP handler listing providers exposed by an external agent backend.
pub async fn external_agent_providers_by_agent(
    State(state): State<AppState>,
    Path(agent): Path<String>,
) -> Result<impl IntoResponse, ServerError> {
    let agent = agena_domain::ExternalAgent::try_from(agent).map_err(ServerError::bad_request)?;
    Ok((
        [(axum::http::header::CACHE_CONTROL, "no-store")],
        Json(
            state
                .acp_application()?
                .service()
                .external_agent_providers_by_agent(agent)
                .await?,
        ),
    ))
}

/// HTTP handler returning supported runtime options for an external agent backend.
pub async fn external_agent_options(
    crate::state::SessionScope(state): crate::state::SessionScope,
    Path(session_id): Path<i64>,
    Json(request): Json<agena_api::commands::ExternalAgentOptionsParams>,
) -> Result<impl IntoResponse, ServerError> {
    Ok(Json(
        state
            .service()
            .external_agent_options(session_id, request)
            .await?,
    ))
}

/// HTTP handler inspecting the workspace binding of an external agent session.
pub async fn external_agent_workspace(
    State(state): State<AppState>,
    Path(workspace_id): Path<i64>,
    Json(request): Json<agena_domain::ExternalAgentWorkspaceAction>,
) -> Result<impl IntoResponse, ServerError> {
    Ok(Json(
        state
            .acp_application()?
            .service()
            .external_agent_workspace(workspace_id, request)
            .await?,
    ))
}

/// HTTP handler returning metadata and runtime state for an external agent session.
pub async fn external_agent_session(
    crate::state::SessionScope(state): crate::state::SessionScope,
    Path(session_id): Path<i64>,
    Json(request): Json<agena_domain::ExternalAgentSessionAction>,
) -> Result<impl IntoResponse, ServerError> {
    Ok(Json(
        state
            .service()
            .external_agent_session(session_id, request)
            .await?,
    ))
}

/// HTTP handler returning stored authentication state for an external agent session.
pub async fn external_agent_auth(
    crate::state::SessionScope(state): crate::state::SessionScope,
    Path(session_id): Path<i64>,
    Json(action): Json<agena_domain::ExternalAgentAuthAction>,
) -> Result<impl IntoResponse, ServerError> {
    Ok(Json(
        state
            .service()
            .external_agent_auth(session_id, action)
            .await?,
    ))
}

/// HTTP handler probing live authentication state for an external agent backend.
pub async fn external_agent_live_auth(
    crate::state::SessionScope(state): crate::state::SessionScope,
    Path(session_id): Path<i64>,
) -> Result<impl IntoResponse, ServerError> {
    Ok((
        [(axum::http::header::CACHE_CONTROL, "no-store")],
        Json(state.service().external_agent_live_auth(session_id).await?),
    ))
}

/// HTTP handler listing providers exposed by an external agent session.
pub async fn external_agent_providers(
    crate::state::SessionScope(state): crate::state::SessionScope,
    Path(session_id): Path<i64>,
) -> Result<impl IntoResponse, ServerError> {
    Ok((
        [(axum::http::header::CACHE_CONTROL, "no-store")],
        Json(state.service().external_agent_providers(session_id).await?),
    ))
}

/// HTTP handler listing active work items for an external agent session.
pub async fn list_external_agent_work(
    crate::state::SessionScope(state): crate::state::SessionScope,
    Path(session_id): Path<i64>,
) -> Result<impl IntoResponse, ServerError> {
    Ok((
        [(axum::http::header::CACHE_CONTROL, "no-store")],
        Json(
            state
                .service()
                .external_agent_work(session_id, None)
                .await?,
        ),
    ))
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
/// JSON request body for cancelling an active external agent work item.
pub struct CancelExternalAgentWorkRequest {
    cancel_id: uuid::Uuid,
}

/// HTTP handler cancelling an active external agent work item.
pub async fn cancel_external_agent_work(
    crate::state::SessionScope(state): crate::state::SessionScope,
    Path(session_id): Path<i64>,
    Json(request): Json<CancelExternalAgentWorkRequest>,
) -> Result<impl IntoResponse, ServerError> {
    Ok(Json(
        state
            .service()
            .external_agent_work(session_id, Some(request.cancel_id))
            .await?,
    ))
}

/// HTTP handler updating the permission mode or profile for a session.
pub async fn replace_session_permission(
    crate::state::SessionScope(state): crate::state::SessionScope,
    Path(session_id): Path<i64>,
    headers: HeaderMap,
    Json(request): Json<SessionPermissionUpdateRequest>,
) -> Result<impl IntoResponse, ServerError> {
    assert_if_match_session_version(&state, session_id, &headers).await?;
    let updated = match request {
        SessionPermissionUpdateRequest::Custom { permission } => {
            state
                .set_session_permission(session_id, permission.into())
                .await?
        }
        SessionPermissionUpdateRequest::Profile { permission_profile } => {
            state
                .set_session_permission_profile(session_id, permission_profile)
                .await?
        }
    };
    Ok(Json(updated))
}

#[tracing::instrument(skip_all)]
/// HTTP handler creating a new session.
pub async fn create_session(
    State(state): State<AppState>,
    Json(request): Json<SessionCreateRequest>,
) -> Result<impl IntoResponse, ServerError> {
    let application = if request.session.external_agent.is_some() {
        state.acp_application()?
    } else {
        state.application()
    };
    json_http(application.service().create_session(request)).await
}

/// HTTP handler updating mutable metadata on an existing session.
pub async fn replace_session(
    crate::state::SessionScope(state): crate::state::SessionScope,
    Path(session_id): Path<i64>,
    headers: HeaderMap,
    Json(request): Json<SessionUpdateRequest>,
) -> Result<impl IntoResponse, ServerError> {
    assert_if_match_session_version(&state, session_id, &headers).await?;
    json_http(state.service().replace_session(session_id, request)).await
}

/// HTTP handler deleting a session by id.
pub async fn delete_session(
    crate::state::SessionScope(state): crate::state::SessionScope,
    Path(session_id): Path<i64>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, ServerError> {
    assert_if_match_session_version(&state, session_id, &headers).await?;
    json_http(state.service().delete_session(session_id)).await
}

/// HTTP handler returning a paginated list of transcript parts for a session.
pub async fn list_session_parts(
    crate::state::SessionScope(state): crate::state::SessionScope,
    Path(session_id): Path<i64>,
    AxumQuery(query): AxumQuery<SessionPartListQuery>,
) -> Result<impl IntoResponse, ServerError> {
    fn ids(value: Option<&str>) -> Result<Vec<i64>, ServerError> {
        value
            .map(|value| {
                value
                    .split(',')
                    .map(str::parse)
                    .collect::<Result<Vec<i64>, _>>()
            })
            .transpose()
            .map(|value| value.unwrap_or_default())
            .map_err(|_| ServerError::bad_request("Invalid Part selection."))
    }
    let mut resource = state
        .application()
        .read_parts(agena_api::queries::ReadPartsParams {
            session_id,
            ids: ids(query.ids.as_deref())?,
            run_ids: ids(query.run_ids.as_deref())?,
            cursor: query.cursor,
            limit: query.limit,
            sections: query
                .sections
                .as_deref()
                .map(|v| v.split(',').map(str::parse).collect::<Result<Vec<_>, _>>())
                .transpose()
                .map_err(|_| ServerError::bad_request("Unknown Part section."))?
                .unwrap_or_default(),
        })
        .await?;
    agena_application::part_locale::localize_part_headlines(
        &mut resource.parts,
        query.locale.as_deref(),
    );
    Ok(Json(resource))
}

/// Load one tool-call detail section on demand. The normal transcript
/// projection contains only the human-facing presentation; this endpoint is
/// the explicit disclosure boundary for the other four sections.
pub async fn get_session_tool_detail(
    crate::state::SessionScope(state): crate::state::SessionScope,
    Path((session_id, part_id, section_name)): Path<(i64, i64, String)>,
    AxumQuery(query): AxumQuery<ToolDetailSectionQuery>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, ServerError> {
    let section = section_name
        .parse::<agena_api::live::ToolDetailSection>()
        .map_err(|error| {
            ServerError::bad_request_with_diagnostic("Unknown tool detail section.", error)
        })?;
    let key = if section == agena_api::live::ToolDetailSection::Presentation {
        format!("part:{part_id}")
    } else {
        format!("part:{part_id}:{section_name}")
    };
    let observation = crate::revisions::ConditionalRead::new(&state, &key).await?;
    let resource = state
        .application()
        .read_parts(agena_api::queries::ReadPartsParams {
            session_id,
            ids: vec![part_id],
            sections: agena_api::live::ToolDetailSection::ALL.to_vec(),
            ..Default::default()
        })
        .await?;
    let part = resource
        .parts
        .into_iter()
        .find(|part| part.part_id == part_id)
        .ok_or_else(|| ServerError::not_found("The tool entry was not found."))?;
    let detail = crate::live::project_tool_detail(&state, &part, section, query.locale.as_deref())
        .await
        .ok_or_else(|| ServerError::not_found("The tool part was not found."))?;
    let read = crate::revisions::ConditionalRead::for_value(
        &state,
        &(&detail.section, &detail.part_state, &detail.value),
    )?
    .with_resource_revision(&observation);
    if let Some(response) = read.not_modified(&headers) {
        return Ok(response);
    }
    read.json(detail).await
}

/// HTTP handler returning the active execution plan state for a session.
pub async fn get_session_plan(
    crate::state::SessionScope(state): crate::state::SessionScope,
    Path(session_id): Path<i64>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, ServerError> {
    let read =
        crate::revisions::ConditionalRead::new(&state, &format!("session:{session_id}:plan"))
            .await?;
    if let Some(response) = read.not_modified(&headers) {
        return Ok(response);
    }
    let result = state.application().session_plan(session_id).await?;
    read.json(result).await
}

/// HTTP handler opening an SSE stream of live changes for a single session.
pub async fn stream_session_changes(
    crate::state::SessionScope(state): crate::state::SessionScope,
    Path(session_id): Path<i64>,
    AxumQuery(query): AxumQuery<SessionChangeStreamQuery>,
) -> Result<impl IntoResponse, ServerError> {
    let locale = query.locale.clone();

    let mut subscription =
        crate::live::subscribe(&state, agena_api::Scope::Session { session_id })?;

    let session_queries = state.application().session_query_service()?;
    let mut initial = crate::live::session_parts(&state, session_id).await?;
    agena_application::part_locale::localize_session_parts(&mut initial, locale.as_deref());
    // Metadata versions do not advance for every execution, tool or queued
    // input mutation. Preserve the legacy hint without using it to skip the
    // bounded snapshot acquired after installing this connection's listener.
    let _metadata_hint = query.since_version;

    let stream = stream! {
        match Event::default().event("session_snapshot").json_data(&initial) {
            Ok(frame) => yield Ok::<Event, Infallible>(frame),
            Err(error) => {
                yield Ok::<Event, Infallible>(sse_error_event(error));
                return;
            }
        }

        loop {
            match subscription.recv().await {
                Some(crate::live::LiveItem::SessionChanged(mut change)) => {
                    agena_application::part_locale::localize_session_change(
                        &mut change,
                        locale.as_deref(),
                    );
                    let changed_session_id = change.session_id();
                    let frame_name = if changed_session_id == session_id {
                        "session_change"
                    } else {
                        if !session_queries
                                .is_descendant_session(changed_session_id, session_id)
                                .await
                                .unwrap_or(false)
                        {
                            continue;
                        }
                        "descendant_session_change"
                    };
                    match Event::default().event(frame_name).json_data(&change) {
                        Ok(frame) => yield Ok::<Event, Infallible>(frame),
                        Err(error) => {
                            yield Ok::<Event, Infallible>(sse_error_event(error));
                            return;
                        }
                    }
                }
                Some(crate::live::LiveItem::RuntimeSignal(signal)) => {
                    let Some(signal_session_id) = signal.session_id else {
                        continue;
                    };
                    let frame_name = if signal_session_id == session_id {
                        "runtime_signal"
                    } else if session_queries
                        .is_descendant_session(signal_session_id, session_id)
                        .await
                        .unwrap_or(false)
                    {
                        "descendant_runtime_signal"
                    } else {
                        continue;
                    };
                    match Event::default().event(frame_name).json_data(&signal) {
                        Ok(frame) => yield Ok::<Event, Infallible>(frame),
                        Err(error) => {
                            yield Ok::<Event, Infallible>(sse_error_event(error));
                            return;
                        }
                    }
                }
                Some(crate::live::LiveItem::Lagged(skipped)) => {
                    yield Ok::<Event, Infallible>(Event::default().event("lagged").data(skipped.to_string()));
                }
                None => return,
            }
        }
    };

    Ok(super::unbuffered_sse_response(
        Sse::new(stream).into_response(),
    ))
}

/// HTTP handler submitting a user message to a session.
pub async fn submit_message(
    crate::state::SessionScope(state): crate::state::SessionScope,
    Path(session_id): Path<i64>,
    headers: HeaderMap,
    Json(request): Json<SessionRunRequest>,
) -> Result<impl IntoResponse, ServerError> {
    assert_if_match_session_version(&state, session_id, &headers).await?;
    Ok(Json(
        state
            .submit_user_run(session_id, request.document, request.run.options)
            .await?,
    ))
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
/// JSON request body for steering an active native or external-agent session.
pub struct SteerInputRequest {
    document: agena_domain::ComposerDocument,
}

/// HTTP handler delivering mid-run steering input to a session.
pub async fn steer_input(
    crate::state::SessionScope(state): crate::state::SessionScope,
    Path(session_id): Path<i64>,
    Json(request): Json<SteerInputRequest>,
) -> Result<impl IntoResponse, ServerError> {
    Ok(Json(state.steer_input(session_id, request.document).await?))
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
/// JSON request body for steering an active external agent session.
pub struct SteerExternalAgentRequest {
    text: String,
}

/// HTTP handler sending a steering instruction to an active external agent session.
pub async fn steer_external_agent(
    crate::state::SessionScope(state): crate::state::SessionScope,
    Path(session_id): Path<i64>,
    Json(request): Json<SteerExternalAgentRequest>,
) -> Result<impl IntoResponse, ServerError> {
    state.steer_external_agent(session_id, request.text).await?;
    Ok(Json(serde_json::json!({"accepted": true})))
}

/// HTTP handler continuing a paused or interrupted session run.
pub async fn continue_run(
    crate::state::SessionScope(state): crate::state::SessionScope,
    Path(session_id): Path<i64>,
    headers: HeaderMap,
    Json(request): Json<SessionRunRequestBody>,
) -> Result<impl IntoResponse, ServerError> {
    assert_if_match_session_version(&state, session_id, &headers).await?;
    Ok(Json(
        state.continue_session(session_id, request.options).await?,
    ))
}

/// HTTP handler triggering context compaction for a session.
pub async fn compact_session(
    crate::state::SessionScope(state): crate::state::SessionScope,
    Path(session_id): Path<i64>,
    headers: HeaderMap,
    Json(request): Json<SessionRunRequestBody>,
) -> Result<impl IntoResponse, ServerError> {
    assert_if_match_session_version(&state, session_id, &headers).await?;
    Ok(Json(
        state.compact_session(session_id, request.options).await?,
    ))
}

/// Start a conversation over without deleting its stored history.
///
/// `mode = "context_only"` keeps the transcript readable and restarts only the
/// model's prompt window; the default `history` clears the transcript too.
pub async fn clear_session(
    crate::state::SessionScope(state): crate::state::SessionScope,
    Path(session_id): Path<i64>,
    headers: HeaderMap,
    Json(request): Json<SessionClearRequestBody>,
) -> Result<impl IntoResponse, ServerError> {
    assert_if_match_session_version(&state, session_id, &headers).await?;
    json_http(
        state
            .service()
            .clear_session(session_id, request.context_only()),
    )
    .await
}

/// HTTP handler forking a new child session from an existing session checkpoint.
pub async fn fork_session(
    crate::state::SessionScope(state): crate::state::SessionScope,
    Path(session_id): Path<i64>,
    headers: HeaderMap,
    Json(request): Json<SessionForkRequestBody>,
) -> Result<impl IntoResponse, ServerError> {
    Ok(Json(
        state
            .fork_session(
                session_id,
                request.at_message_id,
                request.title,
                request.conversation_mode,
                if_match_version(&headers)?,
            )
            .await?,
    ))
}

/// HTTP handler cancelling the active run in a session.
pub async fn cancel_run(
    crate::state::SessionScope(state): crate::state::SessionScope,
    Path(session_id): Path<i64>,
    Json(request): Json<CancelRunRequestBody>,
) -> Result<impl IntoResponse, ServerError> {
    Ok(Json(
        state.cancel_run(session_id, request.execution_id).await?,
    ))
}

#[derive(Debug, Clone, Deserialize)]
/// Body of a cancel-run request.
pub struct CancelRunRequestBody {
    #[serde(default)]
    pub execution_id: Option<agena_domain::ExecutionId>,
}

/// HTTP handler submitting a user decision for a pending permission request.
pub async fn reply_permission(
    crate::state::SessionScope(state): crate::state::SessionScope,
    Path(session_id): Path<i64>,
    headers: HeaderMap,
    Json(request): Json<SessionReplyRequestBody<PermissionReply>>,
) -> Result<impl IntoResponse, ServerError> {
    assert_if_match_session_version(&state, session_id, &headers).await?;
    Ok(Json(
        state
            .reply_permission(
                session_id,
                request.run.options,
                request.reply,
                Some("http_api".to_string()),
            )
            .await?,
    ))
}

/// HTTP handler submitting a user response for a pending interactive input request.
pub async fn reply_user_input(
    crate::state::SessionScope(state): crate::state::SessionScope,
    Path(session_id): Path<i64>,
    headers: HeaderMap,
    Json(request): Json<SessionReplyRequestBody<UserInputReply>>,
) -> Result<impl IntoResponse, ServerError> {
    assert_if_match_session_version(&state, session_id, &headers).await?;
    Ok(Json(
        state
            .reply_user_input(session_id, request.run.options, request.reply)
            .await?,
    ))
}

/// HTTP handler marking a pending interactive request as presented to the user.
pub async fn mark_interactive_request_presented(
    crate::state::SessionScope(state): crate::state::SessionScope,
    Path((session_id, request_id)): Path<(i64, String)>,
) -> Result<impl IntoResponse, ServerError> {
    Ok(Json(
        state
            .mark_interactive_request_presented(session_id, request_id)
            .await?,
    ))
}

/// HTTP handler rewinding a session to an earlier checkpoint.
pub async fn rewind_session(
    crate::state::SessionScope(state): crate::state::SessionScope,
    Path(session_id): Path<i64>,
    headers: HeaderMap,
    Json(request): Json<SessionRewindRequestBody>,
) -> Result<impl IntoResponse, ServerError> {
    let expected_version = if_match_version(&headers)?;
    let services = state.application().session_execution_services()?;
    let outcome = services
        .commands
        .rewind_session(agena_runtime::SessionRewindRequest {
            session_id,
            at_message_id: request.at_message_id,
            mode: request.mode,
            restore_files: request.restore_files,
            expected_version,
        })
        .await
        .map_err(|error| ServerError::from_failure(error.failure))?;
    Ok(Json(
        state.session_execution_resource(outcome.session_id).await?,
    ))
}

/// HTTP handler returning the lineage tree of parent and child sessions.
pub async fn list_session_tree(
    crate::state::SessionScope(state): crate::state::SessionScope,
    Path(root_id): Path<i64>,
) -> Result<impl IntoResponse, ServerError> {
    Ok(Json(state.application().session_tree(root_id).await?))
}

/// HTTP handler streaming a portable JSONL archive export of a session.
pub async fn export_session(
    crate::state::SessionScope(state): crate::state::SessionScope,
    Path(session_id): Path<i64>,
) -> Result<impl IntoResponse, ServerError> {
    use futures_util::StreamExt as _;
    use tokio::io::AsyncReadExt as _;

    let application = state.application().clone();
    let (mut target, mut source) = tokio::io::duplex(64 * 1024);
    let mut producer = ArchiveExportTask(tokio::spawn(async move {
        application.export_session_to(session_id, &mut target).await
    }));
    // Native snapshot creation validates ownership before it emits a header.
    // Wait for that first bounded chunk so rejected exports retain HTTP errors.
    let mut first = vec![0_u8; 64 * 1024];
    let count = source
        .read(&mut first)
        .await
        .map_err(|error| ServerError::internal_error(&error))?;
    if count == 0 {
        producer.finish().await?;
        return Err(ServerError::internal("archive export produced no header"));
    }
    first.truncate(count);
    let output = stream! {
        yield Ok::<_, std::io::Error>(axum::body::Bytes::from(first));
        let mut chunks = tokio_util::io::ReaderStream::with_capacity(source, 64 * 1024);
        while let Some(chunk) = chunks.next().await {
            yield chunk;
        }
        if let Err(error) = producer.finish().await {
            yield Err(std::io::Error::other(error));
        }
    };
    Ok((
        [
            (axum::http::header::CONTENT_TYPE, "application/x-ndjson"),
            (axum::http::header::CACHE_CONTROL, "no-store"),
        ],
        axum::body::Body::from_stream(output),
    ))
}

struct ArchiveExportTask(tokio::task::JoinHandle<Result<(), agena_application::ApplicationError>>);

impl ArchiveExportTask {
    async fn finish(&mut self) -> Result<(), agena_application::ApplicationError> {
        (&mut self.0)
            .await
            .map_err(|error| agena_application::ApplicationError::internal_error(&error))?
    }
}

impl Drop for ArchiveExportTask {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// HTTP handler importing a session from a portable JSONL archive stream.
pub async fn import_session(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: axum::body::Body,
) -> Result<axum::response::Response, ServerError> {
    use futures_util::TryStreamExt as _;

    let content_type = headers
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next());
    if !content_type.is_some_and(|value| value.trim().eq_ignore_ascii_case("application/x-ndjson"))
    {
        let mut response = ServerError::bad_request(
            "session archive import requires Content-Type: application/x-ndjson",
        )
        .into_response();
        *response.status_mut() = axum::http::StatusCode::UNSUPPORTED_MEDIA_TYPE;
        return Ok(response);
    }
    let request_id: agena_domain::CommandId = headers
        .get("idempotency-key")
        .and_then(|value| value.to_str().ok())
        .ok_or_else(|| ServerError::bad_request("session archive import requires Idempotency-Key"))?
        .parse()
        .map_err(|error| ServerError::bad_request_error(&error))?;
    let stream = body.into_data_stream().map_err(std::io::Error::other);
    let mut source = tokio_util::io::StreamReader::new(stream);
    let imported = state
        .application()
        .import_session_archive(request_id, &mut source)
        .await?;
    Ok(Json(imported).into_response())
}

use super::{
    AppState, AxumQuery, Deserialize, Event, HeaderMap, Infallible, IntoResponse, Json, Path,
    PermissionReply, ServerError, SessionChangeStreamQuery, SessionClearRequestBody,
    SessionCreateRequest, SessionForkRequestBody, SessionListQuery, SessionPartListQuery,
    SessionReplyRequestBody, SessionRewindRequestBody, SessionRunRequest, SessionRunRequestBody,
    SessionUpdateRequest, Sse, State, ToolDetailSectionQuery, UserInputReply, if_match_version,
    json_http, json_http_found, server_error_from_application, sse_error_event, stream,
};

#[derive(Debug, Deserialize)]
/// JSON request body for taking a queued message out of a session's queue.
pub struct TakeQueuedMessageRequest {
    pub request_id: agena_domain::CommandId,
}

#[derive(Debug, Deserialize)]
/// JSON request body for pausing or resuming a session's message queue.
pub struct MessageQueuePauseRequest {
    pub paused: bool,
}

/// HTTP handler pausing or resuming automatic draining of a session's message queue.
pub async fn set_message_queue_paused(
    crate::state::SessionScope(state): crate::state::SessionScope,
    Path(session_id): Path<i64>,
    Json(request): Json<MessageQueuePauseRequest>,
) -> Result<impl IntoResponse, ServerError> {
    Ok(Json(
        state
            .application()
            .set_message_queue_paused(session_id, request.paused)
            .await?,
    ))
}

/// HTTP handler clearing all pending messages from a session's message queue.
pub async fn clear_message_queue(
    crate::state::SessionScope(state): crate::state::SessionScope,
    Path(session_id): Path<i64>,
    Json(request): Json<TakeQueuedMessageRequest>,
) -> Result<impl IntoResponse, ServerError> {
    Ok(Json(
        state
            .application()
            .clear_message_queue(request.request_id, session_id)
            .await?,
    ))
}

#[derive(Debug, Deserialize)]
/// JSON request body for editing a queued user message.
pub struct EditQueuedMessageRequest {
    pub request_id: agena_domain::CommandId,
    pub expected_revision: i64,
    pub document: agena_domain::ComposerDocument,
}

/// HTTP handler fetching a queued user message payload for editing.
pub async fn queued_message_for_edit(
    crate::state::SessionScope(state): crate::state::SessionScope,
    Path((session_id, execution_id)): Path<(i64, uuid::Uuid)>,
) -> Result<impl IntoResponse, ServerError> {
    Ok(Json(
        state
            .application()
            .queued_message_for_edit(session_id, agena_domain::ExecutionId(execution_id))
            .await?,
    ))
}

/// HTTP handler updating a queued user message.
pub async fn edit_queued_message(
    crate::state::SessionScope(state): crate::state::SessionScope,
    Path((session_id, execution_id)): Path<(i64, uuid::Uuid)>,
    Json(request): Json<EditQueuedMessageRequest>,
) -> Result<impl IntoResponse, ServerError> {
    Ok(Json(
        state
            .application()
            .edit_queued_message(agena_runtime::session::SessionQueuedMessageEditRequest {
                request_id: request.request_id,
                session_id,
                execution_id: agena_domain::ExecutionId(execution_id),
                expected_revision: request.expected_revision,
                document: request.document,
            })
            .await?,
    ))
}

/// HTTP handler deleting a queued user message.
pub async fn delete_queued_message(
    crate::state::SessionScope(state): crate::state::SessionScope,
    Path((session_id, execution_id)): Path<(i64, uuid::Uuid)>,
    Json(request): Json<TakeQueuedMessageRequest>,
) -> Result<impl IntoResponse, ServerError> {
    Ok(Json(
        state
            .application()
            .delete_queued_message(
                request.request_id,
                session_id,
                agena_domain::ExecutionId(execution_id),
            )
            .await?,
    ))
}

/// HTTP handler removing and returning a queued user message for immediate handling.
pub async fn take_queued_message(
    crate::state::SessionScope(state): crate::state::SessionScope,
    Path((session_id, execution_id)): Path<(i64, uuid::Uuid)>,
    Json(request): Json<TakeQueuedMessageRequest>,
) -> Result<impl IntoResponse, ServerError> {
    Ok(Json(
        state
            .application()
            .take_queued_message(
                request.request_id,
                session_id,
                agena_domain::ExecutionId(execution_id),
            )
            .await?,
    ))
}

/// HTTP handler removing a queued user message and steering the active run with it immediately.
pub async fn steer_queued_message(
    crate::state::SessionScope(state): crate::state::SessionScope,
    Path((session_id, execution_id)): Path<(i64, uuid::Uuid)>,
    Json(request): Json<TakeQueuedMessageRequest>,
) -> Result<impl IntoResponse, ServerError> {
    Ok(Json(
        state
            .application()
            .steer_queued_message(
                request.request_id,
                session_id,
                agena_domain::ExecutionId(execution_id),
            )
            .await?,
    ))
}
