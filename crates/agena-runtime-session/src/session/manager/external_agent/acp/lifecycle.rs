use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

use agena_domain::{
    ExternalAgentArchiveFilter, ExternalAgentHistoryPreview, ExternalAgentIndexedSession,
    ExternalAgentSessionCapabilities, ExternalAgentSessionInfo, text::truncate_utf8_prefix,
};
use agena_storage::kernel::ExternalAgentHistoryTurn;

use super::*;

mod replay;
pub(super) use replay::Replay;

#[derive(Clone, Copy, Default)]
enum SystemPromptSupport {
    #[default]
    Unsupported,
    Standard,
    Antigravity,
}

#[derive(Clone, Copy, Default)]
pub(in crate::session::manager::external_agent) struct LifecycleCapabilities {
    pub(super) list: bool,
    archive: bool,
    pub(super) additional_directories: bool,
    system_prompt: SystemPromptSupport,
    pub(super) fork: bool,
    status: bool,
    pub(super) title: bool,
}

impl LifecycleCapabilities {
    pub(super) fn read(session: &Value, v2: bool, antigravity_prompt_append: bool) -> Self {
        let supports = |key: &str| session[key].is_object();
        let system_prompt = if supports("systemPrompt") {
            SystemPromptSupport::Standard
        } else if antigravity_prompt_append {
            SystemPromptSupport::Antigravity
        } else {
            SystemPromptSupport::Unsupported
        };
        Self {
            list: supports("list"),
            archive: supports("archive") && (v2 || supports("list")),
            additional_directories: supports("additionalDirectories"),
            system_prompt,
            fork: supports("fork"),
            status: supports("status"),
            title: supports("title"),
        }
    }
}

#[derive(Default)]
pub(in crate::session::manager::external_agent) struct SessionContext {
    pub additional_directories: Vec<PathBuf>,
    pub system_prompt: String,
    pub selected_options: std::collections::BTreeMap<ExternalAgentOptionKind, String>,
    pub overridden_option_kinds: BTreeSet<ExternalAgentOptionKind>,
    pub cleared_option_kinds: BTreeSet<ExternalAgentOptionKind>,
}

impl SessionContext {
    pub(super) fn overrides_option(&self, kind: &ExternalAgentOptionKind) -> bool {
        self.selected_options.contains_key(kind) || self.overridden_option_kinds.contains(kind)
    }

    pub(super) fn apply(
        &self,
        params: &mut Value,
        caps: LifecycleCapabilities,
    ) -> Result<(), AppError> {
        if !self.additional_directories.is_empty() {
            if !caps.additional_directories {
                return Err(AppError::Config(
                    "The installed agent does not support additional workspace directories over ACP.".into(),
                ));
            }
            params["additionalDirectories"] = json!(self.additional_directories);
        }
        if !self.system_prompt.trim().is_empty() {
            match caps.system_prompt {
                SystemPromptSupport::Standard => {
                    params["systemPrompt"] = json!({
                        "mode": "append",
                        "content": [{"type": "text", "text": self.system_prompt}],
                    });
                }
                SystemPromptSupport::Antigravity => {
                    params["_meta"]["antigravity"]["systemPrompt"]["append"] =
                        json!(self.system_prompt);
                }
                SystemPromptSupport::Unsupported => {}
            }
        }
        Ok(())
    }
}

pub(in crate::session::manager::external_agent) struct NativePage {
    pub sessions: Vec<ExternalAgentIndexedSession>,
    pub next_cursor: Option<String>,
}

pub(in crate::session::manager::external_agent) struct RawNativePage {
    pub sessions: Vec<ExternalAgentIndexedSession>,
    pub all_sessions: Vec<ExternalAgentIndexedSession>,
    pub next_cursor: Option<String>,
    pub cross_workspace: bool,
}

impl AcpClient {
    pub(in crate::session::manager::external_agent) async fn lifecycle_capabilities(
        &mut self,
        cancel: &CancellationToken,
    ) -> Result<ExternalAgentSessionCapabilities, AppError> {
        let caps = self.initialize(cancel).await?;
        Ok(session_capabilities_from_caps(caps))
    }

    pub(in crate::session::manager::external_agent) fn cached_lifecycle_capabilities(
        &self,
    ) -> Option<ExternalAgentSessionCapabilities> {
        self.capabilities.map(session_capabilities_from_caps)
    }

    pub(in crate::session::manager::external_agent) async fn list_native(
        &mut self,
        cwd: &Path,
        cursor: Option<&str>,
        filter: ExternalAgentArchiveFilter,
        cancel: &CancellationToken,
    ) -> Result<NativePage, AppError> {
        let raw = self.list_native_raw(cwd, cursor, filter, cancel).await?;
        Ok(NativePage {
            sessions: raw.sessions,
            next_cursor: raw.next_cursor,
        })
    }

    pub(in crate::session::manager::external_agent) async fn list_native_raw(
        &mut self,
        cwd: &Path,
        cursor: Option<&str>,
        filter: ExternalAgentArchiveFilter,
        cancel: &CancellationToken,
    ) -> Result<RawNativePage, AppError> {
        let caps = self.initialize(cancel).await?.lifecycle;
        if !caps.list && !self.uses_v2() {
            return Err(self.unsupported_lifecycle("listing conversations"));
        }
        let mut params = json!({"cwd": cwd});
        if caps.archive {
            params["archived"] = json!(match filter {
                ExternalAgentArchiveFilter::Unarchived => "exclude",
                ExternalAgentArchiveFilter::Archived => "only",
                ExternalAgentArchiveFilter::All => "include",
            });
        } else if filter != ExternalAgentArchiveFilter::Unarchived {
            return Err(self.unsupported_lifecycle("listing archived conversations"));
        }
        if let Some(cursor) = cursor {
            params["cursor"] = json!(cursor);
        }
        let response = self
            .lifecycle_request("session/list", params, SessionUpdates::Ignore, cancel)
            .await?;
        let mut sessions = Vec::new();
        let mut all_sessions = Vec::new();
        let mut cross_workspace = false;
        for row in session_rows(&response)? {
            let Some(session) = any_workspace_row(row) else {
                continue;
            };
            let matches_cwd = session.cwd == cwd;
            if !matches_cwd {
                cross_workspace = true;
            }
            let mut listed = ExternalAgentIndexedSession::from(session);
            if let Some(state) = row_state(row) {
                listed.state = Some(state);
                listed.state_source = Some("acp".to_owned());
            }
            if caps.archive {
                let archived = match row["archived"].as_bool() {
                    Some(archived) => archived,
                    None if matches_cwd => {
                        return Err(AppError::Internal(
                            "The external agent omitted the archive state of a listed conversation."
                                .into(),
                        ));
                    }
                    None => continue,
                };
                if matches!(filter, ExternalAgentArchiveFilter::Archived) && !archived
                    || matches!(filter, ExternalAgentArchiveFilter::Unarchived) && archived
                {
                    continue;
                }
                listed.archived = Some(archived);
            }
            if matches_cwd {
                sessions.push(listed.clone());
            }
            all_sessions.push(listed);
        }
        Ok(RawNativePage {
            sessions,
            all_sessions,
            next_cursor: next_cursor(&response),
            cross_workspace,
        })
    }

    pub(in crate::session::manager::external_agent) async fn supports_native_archive(
        &mut self,
        cancel: &CancellationToken,
    ) -> Result<bool, AppError> {
        Ok(self.initialize(cancel).await?.lifecycle.archive)
    }

    pub(in crate::session::manager::external_agent) async fn find_workspace_native(
        &mut self,
        cwd: &Path,
        native_id: &str,
        filter: ExternalAgentArchiveFilter,
        cancel: &CancellationToken,
    ) -> Result<Option<ExternalAgentIndexedSession>, AppError> {
        self.find_native(cwd, native_id, filter, cancel).await
    }

    pub(in crate::session::manager::external_agent) async fn find_native(
        &mut self,
        cwd: &Path,
        native_id: &str,
        filter: ExternalAgentArchiveFilter,
        cancel: &CancellationToken,
    ) -> Result<Option<ExternalAgentIndexedSession>, AppError> {
        let mut cursor = None;
        let mut seen = BTreeSet::new();
        loop {
            let page = self
                .list_native(cwd, cursor.as_deref(), filter, cancel)
                .await?;
            if let Some(row) = page
                .sessions
                .into_iter()
                .find(|row| row.session.native_id == native_id)
            {
                return Ok(Some(row));
            }
            let Some(next) = page.next_cursor else {
                return Ok(None);
            };
            if seen.len() >= 99 || !seen.insert(next.clone()) {
                return Err(AppError::Config(
                    "Could not find the native conversation within the session listing budget."
                        .into(),
                ));
            }
            cursor = Some(next);
        }
    }

    pub(in crate::session::manager::external_agent) async fn set_native_archived(
        &mut self,
        cwd: &Path,
        native_id: &str,
        archived: bool,
        cancel: &CancellationToken,
    ) -> Result<(), AppError> {
        if !self.supports_native_archive(cancel).await? {
            return Err(self.unsupported_lifecycle("changing the archive state of conversations"));
        }
        let row = self
            .find_workspace_native(cwd, native_id, ExternalAgentArchiveFilter::All, cancel)
            .await?
            .ok_or_else(|| {
                AppError::Config("That native conversation is not listed in this workspace.".into())
            })?;
        if row.archived == Some(archived) {
            return Ok(());
        }
        let method = if archived {
            "session/archive"
        } else {
            "session/unarchive"
        };
        let response = self
            .lifecycle_request(
                method,
                json!({"sessionId": native_id}),
                SessionUpdates::Ignore,
                cancel,
            )
            .await?;
        if !response.is_object() {
            return Err(AppError::Internal(
                "The external agent returned an invalid archive response.".into(),
            ));
        }
        Ok(())
    }

    pub(in crate::session::manager::external_agent) async fn replay_native(
        &mut self,
        cwd: &Path,
        native_id: &str,
        context: &SessionContext,
        cancel: &CancellationToken,
    ) -> Result<(Vec<ExternalAgentHistoryTurn>, ExternalAgentState), AppError> {
        let replay = self
            .collect_native_replay(cwd, native_id, context, Replay::default(), cancel)
            .await?;
        replay.finish(self.agent.clone(), cwd).await
    }

    pub(in crate::session::manager::external_agent) async fn preview_native_history(
        &mut self,
        cwd: &Path,
        native_id: &str,
        context: &SessionContext,
        before_turn: Option<u64>,
        cancel: &CancellationToken,
    ) -> Result<ExternalAgentHistoryPreview, AppError> {
        let replay = self
            .collect_native_replay(
                cwd,
                native_id,
                context,
                Replay::preview(before_turn),
                cancel,
            )
            .await?;
        Ok(replay.finish_preview())
    }

    async fn collect_native_replay(
        &mut self,
        cwd: &Path,
        native_id: &str,
        context: &SessionContext,
        mut replay: Replay,
        cancel: &CancellationToken,
    ) -> Result<Replay, AppError> {
        let capabilities = self.initialize(cancel).await?;
        replay.allow_rewind = capabilities.air_rewind;
        let mut params = json!({"cwd": cwd, "sessionId": native_id, "mcpServers": []});
        context.apply(&mut params, capabilities.lifecycle)?;
        policy::apply_to_session(&self.agent, self.antigravity_version(), &mut params);
        let method = if self.uses_v2() {
            params["replayFrom"] = json!({"type": "start"});
            "session/resume"
        } else if capabilities.load {
            "session/load"
        } else {
            return Err(self.unsupported_lifecycle("reading conversation history"));
        };
        self.prepare_provider_routes(cancel).await?;
        let response = self
            .lifecycle_request(
                method,
                params,
                SessionUpdates::Replay(&mut replay, native_id),
                cancel,
            )
            .await?;
        if self.uses_v2() && !replay.complete {
            tracing::debug!("ACP v2 resume succeeded without a replay_complete update");
        }
        // A successful response also confirms the replay when a peer omits
        // the v2 marker. Errors and EOF return before publishing any history.
        replay.complete = true;
        replay.apply_setup_response(&response, self.uses_v2());
        Ok(replay)
    }

    pub(in crate::session::manager::external_agent) async fn fork_native(
        &mut self,
        cwd: &Path,
        native_id: &str,
        cursor: Option<&str>,
        context: &SessionContext,
        cancel: &CancellationToken,
    ) -> Result<String, AppError> {
        let initialized = self.initialize(cancel).await?;
        let caps = initialized.lifecycle;
        let delete_supported = initialized.delete;
        if !caps.fork {
            return Err(self.unsupported_lifecycle("forking conversations"));
        }
        let mut params = json!({"cwd": cwd, "sessionId": native_id, "mcpServers": []});
        if let Some(cursor) = cursor {
            apply_fork_cursor_param(&mut params, cursor);
        }
        context.apply(&mut params, caps)?;
        policy::apply_to_session(&self.agent, self.antigravity_version(), &mut params);
        self.prepare_provider_routes(cancel).await?;
        self.apply_initial_config_options(cwd, &mut params, context, cancel)
            .await?;
        let mut states = OpeningStates::new();
        let response = self
            .lifecycle_request(
                "session/fork",
                params,
                SessionUpdates::Opening(&mut states, None),
                cancel,
            )
            .await?;
        let id = bounded_string(&response["sessionId"], 4096)
            .filter(|id| id != native_id)
            .ok_or_else(|| {
                AppError::Internal("The external agent returned an invalid fork ID.".into())
            })?;
        if !context.selected_options.is_empty() {
            let mut state = states.remove(&id).unwrap_or_default().state;
            super::super::state::apply_setup_response(&mut state, &response, self.uses_v2());
            let mut opened = OpenedSession {
                id: id.clone(),
                resumed: false,
                missing_previous: false,
                options: state.options.clone(),
                state,
                activity: Default::default(),
                replacements: OpeningMessages::default(),
                close_supported: false,
                delete_supported: false,
            };
            for (kind, value) in &context.selected_options {
                if let Err(error) = self.set_option(&mut opened, kind, value, cancel).await {
                    if delete_supported {
                        let _ = self.release_native(&id, true, cancel).await;
                    } else {
                        self.close_native_session_if_supported(&id).await;
                    }
                    return Err(error);
                }
            }
        }
        Ok(id)
    }

    pub(in crate::session::manager::external_agent) async fn native_status(
        &mut self,
        native_id: &str,
        cancel: &CancellationToken,
    ) -> Result<Option<String>, AppError> {
        if !self.initialize(cancel).await?.lifecycle.status {
            return Ok(None);
        }
        let response = self
            .lifecycle_request(
                "session/status",
                json!({"sessionId": native_id}),
                SessionUpdates::Ignore,
                cancel,
            )
            .await?;
        Ok(bounded_string(&response["status"], 128))
    }

    pub(in crate::session::manager::external_agent) async fn rewind_native(
        &mut self,
        cwd: &Path,
        native_id: &str,
        cursor: &str,
        context: &SessionContext,
        cancel: &CancellationToken,
    ) -> Result<(), AppError> {
        let caps = self.initialize(cancel).await?;
        if !caps.air_rewind {
            return Err(self.unsupported_lifecycle("rewinding a native conversation"));
        }
        let method = if caps.resume {
            "session/resume"
        } else if caps.load {
            "session/load"
        } else {
            return Err(self.unsupported_lifecycle("opening a conversation for rewind"));
        };
        let mut params = json!({"cwd": cwd, "sessionId": native_id, "mcpServers": []});
        context.apply(&mut params, caps.lifecycle)?;
        policy::apply_to_session(&self.agent, self.antigravity_version(), &mut params);
        self.prepare_provider_routes(cancel).await?;
        self.lifecycle_request(method, params, SessionUpdates::Ignore, cancel)
            .await?;
        let result = self
            .lifecycle_request(
                "_session/rewind",
                json!({"sessionId": native_id, "cursorId": cursor}),
                SessionUpdates::Ignore,
                cancel,
            )
            .await?;
        if result["rewound"] != true {
            let reason = match result["reason"].as_str() {
                Some("busy" | "backgroundWork") => {
                    "Wait for background work to finish and try again."
                }
                Some("persistFailed") => "The agent could not save the rewind point.",
                Some("providerRefused") => "The native runtime refused the rewind.",
                _ => "Reopen the native history and choose a current rewind point.",
            };
            return Err(AppError::Config(format!(
                "{} did not rewind this conversation. {reason}",
                self.agent.label()
            )));
        }
        Ok(())
    }

    pub(in crate::session::manager::external_agent) async fn set_native_title(
        &mut self,
        native_id: &str,
        title: &str,
        cancel: &CancellationToken,
    ) -> Result<String, AppError> {
        if !self.initialize(cancel).await?.lifecycle.title {
            return Err(self.unsupported_lifecycle("renaming conversations"));
        }
        let response = self
            .lifecycle_request(
                "session/set_title",
                json!({"sessionId": native_id, "title": title}),
                SessionUpdates::Ignore,
                cancel,
            )
            .await?;
        bounded_title(&response["title"]).ok_or_else(|| {
            AppError::Internal(
                "The external agent did not return the saved conversation title.".into(),
            )
        })
    }

    pub(in crate::session::manager::external_agent) async fn release_native(
        &mut self,
        native_id: &str,
        delete: bool,
        cancel: &CancellationToken,
    ) -> Result<(), AppError> {
        let capabilities = self.initialize(cancel).await?;
        if (delete && !capabilities.delete) || (!delete && !capabilities.close) {
            return Err(self.unsupported_lifecycle(if delete {
                "deleting conversations"
            } else {
                "closing conversations"
            }));
        }
        let method = if delete {
            "session/delete"
        } else {
            "session/close"
        };
        self.lifecycle_request(
            method,
            json!({"sessionId": native_id}),
            SessionUpdates::Ignore,
            cancel,
        )
        .await?;
        Ok(())
    }

    async fn lifecycle_request(
        &mut self,
        method: &str,
        params: Value,
        updates: SessionUpdates<'_>,
        cancel: &CancellationToken,
    ) -> Result<Value, AppError> {
        let label = self.agent_label().to_owned();
        self.request_for(STARTUP_TIMEOUT, method, params, updates, cancel)
            .await
            .map_err(|_| AppError::Config(format!("{label} timed out during {method}.")))?
    }

    pub(in crate::session::manager::external_agent) fn read_only_mirror_capabilities()
    -> ExternalAgentSessionCapabilities {
        ExternalAgentSessionCapabilities {
            status: false,
            title: false,
            close: false,
            delete: false,
            fork: false,
            fork_before_message: false,
            rewind_before_message: false,
            additional_directories: false,
            system_prompt: false,
            continue_conversation: false,
        }
    }

    fn unsupported_lifecycle(&self, operation: &str) -> AppError {
        AppError::Config(format!(
            "{} does not support {operation} over ACP.",
            self.agent_label()
        ))
    }
}

pub(super) fn session_rows(response: &Value) -> Result<&[Value], AppError> {
    let rows = response["sessions"].as_array().ok_or_else(|| {
        AppError::Internal("The external agent returned an invalid session list.".into())
    })?;
    if rows.len() > 1_000 {
        return Err(AppError::Internal(
            "The external agent returned an oversized session list.".into(),
        ));
    }
    Ok(rows)
}

fn session_capabilities_from_caps(caps: Capabilities) -> ExternalAgentSessionCapabilities {
    ExternalAgentSessionCapabilities {
        status: caps.lifecycle.status,
        title: caps.lifecycle.title,
        close: caps.close,
        delete: caps.delete,
        fork: caps.lifecycle.fork,
        fork_before_message: caps.lifecycle.fork,
        rewind_before_message: caps.air_rewind,
        additional_directories: caps.lifecycle.additional_directories,
        system_prompt: !matches!(
            caps.lifecycle.system_prompt,
            SystemPromptSupport::Unsupported
        ),
        continue_conversation: true,
    }
}

pub(super) fn any_workspace_row(row: &Value) -> Option<ExternalAgentSessionInfo> {
    let path = PathBuf::from(bounded_string(&row["cwd"], 8192)?);
    let mut additional_directories = Vec::new();
    for entry in row["additionalDirectories"]
        .as_array()
        .into_iter()
        .flatten()
    {
        if additional_directories.len() >= 16 {
            break;
        }
        let Some(raw) = bounded_string(entry, 8192) else {
            continue;
        };
        let dir = PathBuf::from(raw);
        if !dir.is_absolute() || dir == path || additional_directories.contains(&dir) {
            continue;
        }
        additional_directories.push(dir);
    }
    Some(ExternalAgentSessionInfo {
        native_id: bounded_string(&row["sessionId"], 4096)?,
        cwd: path,
        title: bounded_title(&row["title"]),
        updated_at: bounded_string(&row["updatedAt"], 128),
        additional_directories,
    })
}

pub(super) fn workspace_row(row: &Value, cwd: &Path) -> Option<ExternalAgentSessionInfo> {
    let session = any_workspace_row(row)?;
    // Never allow a peer to redirect a native operation to its claimed CWD.
    if session.cwd != cwd {
        return None;
    }
    Some(session)
}

pub(super) fn row_state(row: &Value) -> Option<String> {
    let raw = bounded_string(&row["state"], 64)
        .or_else(|| bounded_string(&row["status"], 64))
        .or_else(|| bounded_string(&row["_meta"]["jetbrains"]["air"]["state"], 64))
        .or_else(|| bounded_string(&row["_meta"]["state"], 64))
        .or_else(|| bounded_string(&row["_meta"]["status"], 64))?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let normalized = match trimmed.to_ascii_lowercase().as_str() {
        "running" | "in_progress" | "in-progress" | "busy" | "active" => "running",
        "requires_action"
        | "requires-action"
        | "awaiting_interaction"
        | "awaiting-interaction"
        | "waiting"
        | "needs_input"
        | "needs-input" => "requires_action",
        "failed" | "error" | "errored" => "failed",
        _ => return Some(trimmed.to_owned()),
    };
    Some(normalized.to_owned())
}

pub(super) fn next_cursor(response: &Value) -> Option<String> {
    response["nextCursor"]
        .as_str()
        .filter(|cursor| cursor.len() <= MAX_CURSOR_BYTES)
        .map(str::to_owned)
}

fn apply_fork_cursor_param(params: &mut Value, cursor: &str) {
    if let Some(message_id) = cursor.strip_prefix(cursors::ANTIGRAVITY_FORK_MESSAGE_PREFIX)
        && !message_id.is_empty()
    {
        params["_meta"]["jetbrains"]["air"]["fork"] = json!({
            "messageId": message_id,
        });
    } else {
        params["cursorId"] = json!(cursor);
    }
}

pub(in crate::session::manager::external_agent) fn bounded_title(value: &Value) -> Option<String> {
    let title = value.as_str()?.trim();
    if title.is_empty() || title.chars().any(char::is_control) {
        return None;
    }
    Some(truncate_utf8_prefix(title, 4096).text.to_owned())
}

pub(in crate::session::manager::external_agent) fn bounded_string(
    value: &Value,
    max: usize,
) -> Option<String> {
    let value = value.as_str()?;
    (!value.trim().is_empty() && value.len() <= max && !value.chars().any(char::is_control))
        .then(|| value.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn any_workspace_row_parses_and_filters_additional_directories() {
        let row = json!({
            "sessionId": "sess-1",
            "cwd": "/repo/main",
            "title": "Workspace test",
            "updatedAt": "2026-11-30T00:00:00Z",
            "additionalDirectories": [
                "/repo/main",
                "relative/path",
                "/repo/shared",
                "/repo/shared",
                "/repo/docs"
            ]
        });
        let info = any_workspace_row(&row).expect("valid row");
        assert_eq!(info.native_id, "sess-1");
        assert_eq!(
            info.additional_directories,
            vec![PathBuf::from("/repo/shared"), PathBuf::from("/repo/docs")]
        );
    }

    #[test]
    fn row_state_parses_acp_fields_with_priority_and_normalization() {
        assert_eq!(
            row_state(&json!({ "state": "in_progress", "status": "idle" })).as_deref(),
            Some("running")
        );
        assert_eq!(
            row_state(&json!({ "status": "error" })).as_deref(),
            Some("failed")
        );
        assert_eq!(
            row_state(
                &json!({ "_meta": { "jetbrains": { "air": { "state": "requires_action" } } } })
            )
            .as_deref(),
            Some("requires_action")
        );
        assert_eq!(
            row_state(&json!({ "_meta": { "status": "awaiting_interaction" } })).as_deref(),
            Some("requires_action")
        );
        assert_eq!(
            row_state(&json!({ "sessionId": "s1", "cwd": "/repo" })),
            None
        );
    }

    #[test]
    fn apply_fork_cursor_param_translates_antigravity_message_cursor() {
        let mut agy_params = json!({"cwd": "/repo", "sessionId": "s1", "mcpServers": []});
        apply_fork_cursor_param(&mut agy_params, "antigravity-message:step-7");
        assert!(agy_params.get("cursorId").is_none());
        assert_eq!(
            agy_params["_meta"]["jetbrains"]["air"]["fork"]["messageId"],
            "step-7"
        );

        let mut standard_params = json!({"cwd": "/repo", "sessionId": "s1", "mcpServers": []});
        apply_fork_cursor_param(&mut standard_params, "cur-99");
        assert_eq!(standard_params["cursorId"], "cur-99");
        assert!(standard_params.get("_meta").is_none());
    }
}
