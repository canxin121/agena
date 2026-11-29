impl App {
    /// Run a built-in command locally.
    ///
    /// `command` is the published declaration this client resolved the
    /// invocation to, so the usage line and summary shown to the user come from
    /// the same place the palette read them. The match on the command's action
    /// stays exhaustive over [`ClientCommandAction`]: a declaration naming an
    /// action this build does not implement never reaches here, because
    /// resolving an invocation drops it.
    pub(crate) fn execute_command(&mut self, command: &ClientCommand, args: &str) {
        let action = command.action();
        if action != ClientCommandAction::Bot
            && !command.takes_arguments()
            && !args.trim().is_empty()
        {
            self.flash_warning(self.i18n.text_args(
                "flash-command-usage",
                &agena_tui::fl_args!("usage" => command.invocation()),
            ));
            return;
        }
        match action {
            ClientCommandAction::Integrations => self.open_integrations(),
            ClientCommandAction::Assistant => self.open_assistant(),
            ClientCommandAction::Bot => self.execute_bot_command(args),
            ClientCommandAction::Help => {
                self.open_context_help();
            }
            ClientCommandAction::Commands => self.open_command_palette(),
            ClientCommandAction::New => self.create_session(None),
            ClientCommandAction::Sessions => self.open_resume_session_picker(),
            ClientCommandAction::Hub => self.open_hub(),
            ClientCommandAction::Lineage => self.open_lineage_picker(),
            ClientCommandAction::Rewind => {
                // The TUI always picks the target message interactively; the
                // `/rewind <id> in-place` arguments are the Web contract.
                if args.trim().is_empty() {
                    self.open_rewind_messages_picker();
                } else {
                    self.flash_warning(self.i18n.text_args(
                        "flash-command-usage",
                        &agena_tui::fl_args!("usage" => format!("/{}", command.name())),
                    ));
                }
            }
            ClientCommandAction::Rename => self.open_rename_session_overlay(),
            ClientCommandAction::Favorite => {
                if !args.trim().is_empty() {
                    self.flash_warning(self.i18n.text_args(
                        "flash-command-usage",
                        &agena_tui::fl_args!("usage" => command.invocation()),
                    ));
                } else {
                    self.toggle_current_session_favorite();
                }
            }
            ClientCommandAction::Timeline => self.open_timeline_overlay(TIMELINE_EVENT_LIMIT),
            ClientCommandAction::Settings => self.open_settings_studio(),
            ClientCommandAction::Model => self.open_session_model_command(),
            ClientCommandAction::Commit => self.handle_commit_command(args),
            ClientCommandAction::Pr => self.handle_pr_command(args),
            ClientCommandAction::Export => self.handle_export_command(args),
            ClientCommandAction::Pager => self.pending_ui_action = Some(UiAction::PageTranscript),
            ClientCommandAction::Continue => self.continue_current_session(),
            ClientCommandAction::Compact => self.compact_current_session(),
            ClientCommandAction::Clear => self.open_clear_mode_picker(),
            ClientCommandAction::Attach => {
                self.focus = Focus::Composer;
                self.request_file_attachment(false);
            }
            ClientCommandAction::Editor => {
                self.pending_ui_action = Some(UiAction::EditComposerExternally);
            }
            ClientCommandAction::Image => {
                self.request_file_attachment(true);
            }
            ClientCommandAction::Copy => self.copy_loaded_transcript(),
            ClientCommandAction::CopyMessage => self.copy_last_assistant_message(),
            ClientCommandAction::CopyVisible => self.copy_visible_transcript(),
            ClientCommandAction::Fork => self.handle_fork_command(args),
            ClientCommandAction::Children => self.open_child_sessions_picker(),
            ClientCommandAction::Parent => self.open_parent_session(),
            ClientCommandAction::Diagnostics => {
                self.open_terminal_diagnostics();
            }
            ClientCommandAction::Status => {
                self.flash_success(self.current_runtime_status_summary());
            }
            ClientCommandAction::Usage => self.open_usage_dashboard(),
            ClientCommandAction::Queue => self.open_message_queue(),
            ClientCommandAction::Schedules => {
                self.open_session_work_panel(crate::app_session_work::Tab::Schedules);
            }
            ClientCommandAction::Team => {
                self.open_session_work_panel(crate::app_session_work::Tab::Team);
            }
            ClientCommandAction::Background => {
                // Return to the session hub and leave the TUI. The server owns
                // the session independently of this client, so nothing is
                // stopped: the session keeps running and can be re-attached
                // from the hub next launch.
                self.open_hub();
                self.should_quit = true;
            }
            ClientCommandAction::Plan => self.open_plan_viewer_fullscreen(),
            ClientCommandAction::InlineUi => self.open_inline_ui(args),
            ClientCommandAction::Side => self.handle_side_command(args),
            ClientCommandAction::Btw => self.open_btw(args),
            ClientCommandAction::Dirs => self.handle_dirs_command(args),
        }
    }

    pub(crate) fn execute_plugin_slash_command(
        &mut self,
        entry: agena_plugin_sdk::inspection::CommandCatalogItem,
        args: &str,
        draft: Option<ComposerDraft>,
    ) {
        let session_id = self
            .transcript
            .session_id
            .or_else(|| self.sessions.current_selected_id());
        if let Some(session_id) = session_id
            && entry.submits_prompt
            && let Some(slash) = &entry.command.slash
        {
            if self.run_activity.has_operation(
                RunActivityTarget::Session(session_id),
                RunOperation::SubmitMessage,
            ) {
                if let Some(draft) = draft {
                    self.restore_composer_draft(draft);
                }
                self.flash_warning(ui_text::t(&self.i18n, "flash-send-in-flight"));
                return;
            }
            let text = if args.is_empty() {
                slash.clone()
            } else {
                format!("{slash} {args}")
            };
            let command = agena_api::commands::SessionPromptCommand {
                plugin_id: entry.plugin_id.to_string(),
                command_id: entry.command.id,
                args: args.to_owned(),
            };
            let draft = draft.unwrap_or_else(|| ComposerDraft {
                document: agena_domain::ComposerDocument(vec![agena_domain::ComposerNode::Text {
                    text,
                }]),
            });
            self.request_submit_message(session_id, draft, Some(command));
            return;
        }
        let mut captured = None;
        let composer = if entry.accepts_attachments {
            let Some(session_id) = session_id else {
                if let Some(draft) = draft {
                    self.restore_composer_draft(draft);
                }
                self.flash_warning(ui_text::t(&self.i18n, "flash-command-requires-session"));
                return;
            };
            let target = RunActivityTarget::Session(session_id);
            if self
                .run_activity
                .has_operation(target, RunOperation::SubmitMessage)
            {
                if let Some(draft) = draft {
                    self.restore_composer_draft(draft);
                }
                self.flash_warning(ui_text::t(&self.i18n, "flash-send-in-flight"));
                return;
            }
            let document = draft
                .as_ref()
                .map(|draft| draft.document.clone())
                .unwrap_or_default();
            self.begin_run_operation(target, RunOperation::SubmitMessage);
            if let Some(draft) = &draft {
                self.session_composer.pending_restore_draft = Some(draft.clone());
                self.set_draft_for_slot(DraftSlot::Session(session_id), draft.clone());
                self.persist_draft_store_with_feedback(true);
            }
            captured = Some((session_id, draft));
            Some(agena_api::management::PluginCommandComposer {
                document,
                options: self.run_options.submission_request(),
            })
        } else {
            None
        };
        let args = args.to_string();
        self.dispatch_backend_operation(
            move |application| async move {
                crate::app_backend::plugin_effects::invoke_plugin_slash_command(
                    &application,
                    &entry,
                    session_id,
                    &args,
                    composer,
                )
                .await
            },
            move |app, result| {
                if let Some((id, draft)) = captured {
                    app.finish_run_operation(
                        RunActivityTarget::Session(id),
                        RunOperation::SubmitMessage,
                    );
                    let succeeded = result
                        .as_ref()
                        .is_ok_and(|result| result.status == CommandStatus::Succeeded);
                    if let Some(draft) = draft {
                        if app.session_composer.pending_restore_draft.as_ref() == Some(&draft) {
                            app.session_composer.pending_restore_draft = None;
                        }
                        let slot = DraftSlot::Session(id);
                        if succeeded {
                            if app.draft_store.get(slot) == Some(&draft) {
                                app.clear_draft_for_slot(slot);
                            }
                            app.sync_current_draft_slot();
                            app.persist_draft_store_with_feedback(true);
                        } else {
                            app.restore_submitted_composer_draft(id, draft);
                        }
                    }
                    if succeeded {
                        app.request_refresh(id, true);
                    }
                }
                match result {
                    Ok(result) => app.apply_plugin_command_result(result, session_id),
                    Err(error) => app.flash_error(error),
                }
            },
        );
    }

    fn apply_plugin_command_result(
        &mut self,
        result: PluginCommandEffect,
        session_id: Option<i64>,
    ) {
        let feedback = if result.summary.trim().is_empty() {
            result.title.clone()
        } else if result.title.trim().is_empty() {
            result.summary.clone()
        } else {
            format!("{}: {}", result.title, result.summary)
        };
        match result.status {
            agena_plugin_sdk::CommandStatus::Succeeded => self.flash_success(feedback),
            agena_plugin_sdk::CommandStatus::Failed => self.flash_error(
                result
                    .detail
                    .clone()
                    .filter(|detail| !detail.trim().is_empty())
                    .unwrap_or(feedback),
            ),
            agena_plugin_sdk::CommandStatus::Unavailable
            | agena_plugin_sdk::CommandStatus::PermissionRequired
            | agena_plugin_sdk::CommandStatus::Cancelled => self.flash_warning(
                result
                    .detail
                    .clone()
                    .filter(|detail| !detail.trim().is_empty())
                    .unwrap_or(feedback),
            ),
        }

        for effect in result.effects {
            match effect {
                agena_plugin_sdk::CommandHostEffect::InsertPrompt { prompt } => {
                    if prompt.trim().is_empty() {
                        self.flash_warning(ui_text::t(&self.i18n, "flash-user-command-empty"));
                        continue;
                    }
                    let draft = ComposerDraft {
                        document: agena_domain::ComposerDocument(vec![
                            agena_domain::ComposerNode::Text { text: prompt },
                        ]),
                    };
                    match session_id {
                        Some(session_id) => self.request_submit_message(session_id, draft, None),
                        None => self.create_session(Some(draft)),
                    }
                }
                agena_plugin_sdk::CommandHostEffect::Navigate { path } => {
                    if !self.apply_plugin_navigation(path.as_str()) {
                        self.flash_info(format!("Plugin navigation: {path}"));
                    }
                }
                agena_plugin_sdk::CommandHostEffect::OpenUrl { url } => {
                    self.flash_info(format!("Plugin operation URL: {url}"));
                }
                agena_plugin_sdk::CommandHostEffect::RefreshPluginSurface { .. } => {}
            }
        }
    }

    fn apply_plugin_navigation(&mut self, path: &str) -> bool {
        let Ok(url) = url::Url::parse(&format!("http://agena.local{path}")) else {
            return false;
        };
        if url.path() != "/settings/plugins" {
            return false;
        }
        let mut plugin_id = None;
        let mut tab = None;
        for (key, value) in url.query_pairs() {
            match key.as_ref() {
                "plugin" => plugin_id = Some(value.into_owned()),
                "pluginTab" => tab = Some(value.into_owned()),
                _ => {}
            }
        }
        let Some(plugin_id) = plugin_id else {
            return false;
        };
        self.open_plugin_workbench_detail(plugin_id.as_str(), tab.as_deref());
        true
    }

    /// `/fork` forks the current session (full history clone) and opens the
    /// fork so the user can start working in it. The parent session is
    /// untouched and keeps running. `/branch` is an alias.
    pub(crate) fn handle_fork_command(&mut self, _args: &str) {
        self.open_fork(ForkKind::Fork, "");
    }

    /// Open a durable side branch; only new instructions belong to its task.
    pub(crate) fn handle_side_command(&mut self, args: &str) {
        self.open_fork(ForkKind::Side, args);
    }

    fn open_fork(&mut self, kind: ForkKind, question: &str) {
        if self.fork_pending {
            return;
        }
        let Some(parent_id) = self
            .transcript
            .session_id
            .or_else(|| self.sessions.current_selected_id())
        else {
            let key = match kind {
                ForkKind::Fork => "flash-command-requires-session",
                ForkKind::Side => "flash-side-requires-session",
            };
            self.flash_warning(ui_text::t(&self.i18n, key));
            return;
        };
        let title = match kind {
            ForkKind::Fork => ui_text::default_session_title(&self.i18n),
            ForkKind::Side => format!("side: {}", ui_text::default_session_title(&self.i18n)),
        };
        let track_as_side = kind == ForkKind::Side;
        let mode = track_as_side.then_some(agena_domain::ConversationMode::Side);
        let submit_draft = (!question.trim().is_empty()).then(|| ComposerDraft {
            document: agena_domain::ComposerDocument(vec![agena_domain::ComposerNode::Text {
                text: question.trim().to_owned(),
            }]),
        });
        self.fork_pending = true;
        let application = self.application.clone();
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let forked = application.fork_session(parent_id, Some(title), mode).await;
            let _ = tx
                .send(AppMessage::ForkCreated {
                    parent_id,
                    side: track_as_side,
                    submit_draft,
                    result: forked.map_err(crate::UiFailure::internal),
                })
                .await;
        });
    }

    pub(crate) fn handle_fork_created(
        &mut self,
        parent_id: i64,
        side: bool,
        draft: Option<ComposerDraft>,
        result: crate::UiResult<agena_api::resource::SessionExecutionResource>,
    ) {
        self.fork_pending = false;
        let state = match result {
            Ok(state) => state,
            Err(error) => {
                self.flash_error(error.to_string());
                if self.transcript.session_id == Some(parent_id)
                    && self.composer.text().is_empty()
                    && self.composer_items.is_empty()
                    && let Some(draft) = draft
                {
                    self.set_draft_for_slot(crate::DraftSlot::Session(parent_id), draft);
                    self.restore_draft_for_slot(crate::DraftSlot::Session(parent_id));
                }
                return;
            }
        };
        self.request_sessions(false);
        let id = state.session.id;
        if self.transcript.session_id != Some(parent_id) {
            if let Some(draft) = draft {
                self.set_draft_for_slot(crate::DraftSlot::Session(id), draft);
            }
            return;
        }
        if side {
            self.handle_side_session_opened(id, parent_id);
        }
        self.open_session(id, state.session.title.clone());
        self.apply_transcript_execution(state);
        self.focus = Focus::Composer;
        if let Some(draft) = draft {
            self.request_submit_message(id, draft, None);
        }
    }

    pub(crate) fn handle_commit_command(&mut self, args: &str) {
        let message = args.trim();
        if message.is_empty() {
            self.flash_warning(self.i18n.text_args(
                "flash-command-usage",
                &agena_tui::fl_args!("usage" => "/commit <message>"),
            ));
            return;
        }

        let message = message.to_string();
        self.dispatch_backend_operation(
            move |application| async move {
                crate::app_backend::plugin_effects::create_commit(&application, message).await
            },
            |app, result| match result {
                Ok((commit, summary)) => app.flash_success(ui_text::commit_created_message(
                    &app.i18n,
                    &commit[..commit.len().min(12)],
                    summary.as_str(),
                )),
                Err(error) => app.flash_error(error),
            },
        );
    }

    pub(crate) fn handle_pr_command(&mut self, args: &str) {
        let trimmed = args.trim();
        if trimmed.is_empty() {
            self.flash_warning(self.i18n.text_args(
                "flash-command-usage",
                &agena_tui::fl_args!("usage" => "/pr <title> [--body <text>] [--base <branch>] [--head <branch>]"),
            ));
            return;
        }

        let (title, body, base, head) = match parse_pr_command_args(trimmed) {
            Ok(parsed) => parsed,
            Err(error) => {
                let usage = self.i18n.text_args(
                    "flash-command-usage",
                    &agena_tui::fl_args!("usage" => "/pr <title> [--body <text>] [--base <branch>] [--head <branch>]"),
                );
                self.flash_warning(format!(
                    "{usage}: {}",
                    agena_failure::diagnostic::format_error_chain(error.as_ref())
                ));
                return;
            }
        };

        self.dispatch_backend_operation(
            move |application| async move {
                crate::app_backend::plugin_effects::create_pr(&application, title, body, base, head)
                    .await
            },
            |app, result| match result {
                Ok(url) => app.flash_success(ui_text::pull_request_created_message(
                    &app.i18n,
                    url.as_str(),
                )),
                Err(error) => app.flash_error(error),
            },
        );
    }

    pub(crate) fn handle_export_command(&mut self, args: &str) {
        let requested_path = non_empty_owned(args.to_string()).map(|value| {
            let path = Path::new(value.as_str());
            if path.is_absolute() {
                path.to_path_buf()
            } else {
                std::env::current_dir()
                    .unwrap_or_else(|_| std::env::temp_dir())
                    .join(path)
            }
        });
        self.pending_ui_action = Some(UiAction::ExportTranscript {
            path: requested_path,
        });
    }

    pub(crate) fn submit_session_rename(&mut self, title: &str) -> bool {
        let trimmed = title.trim();
        if trimmed.is_empty() {
            self.flash_warning(ui_text::t(&self.i18n, "flash-session-title-empty"));
            return false;
        }
        let Some(session_id) = self.current_or_selected_session_id() else {
            self.flash_warning(ui_text::t(&self.i18n, "flash-command-requires-session"));
            return false;
        };
        self.request_session_rename(session_id, trimmed.to_string());
        true
    }

    pub(crate) fn toggle_current_session_favorite(&mut self) {
        let selected = self
            .sessions
            .current_selected()
            .map(|session| (session.session_id, session.favorite, session.title.clone()));
        let current = self.transcript.execution.as_ref().map(|execution| {
            (
                execution.session.id,
                execution.session.favorite,
                execution.session.title.clone(),
            )
        });
        let target = current.or(selected);
        let Some((session_id, favorite, _title)) = target else {
            self.flash_warning(ui_text::t(&self.i18n, "flash-command-requires-session"));
            return;
        };
        self.toggle_session_favorite(session_id, favorite);
    }

    pub(crate) fn handle_dirs_command(&mut self, args: &str) {
        let Some(session_id) = self.current_or_selected_session_id() else {
            self.flash_warning(ui_text::t(&self.i18n, "flash-command-requires-session"));
            return;
        };
        let action = match parse_dirs_command_args(args) {
            Ok(action) => action,
            Err(reason) => {
                self.flash_warning(format!(
                    "/dirs [add <path> [readonly|readwrite|inherit] | remove <path>]: {reason}"
                ));
                return;
            }
        };
        match action {
            DirsCommandAction::List => {
                self.dispatch_backend_operation(
                    move |application| async move { application.working_directories(session_id).await },
                    |app, result| match result {
                        Ok(view) => {
                            let mut parts = Vec::new();
                            if let Some(primary) = view.primary {
                                parts.push(format!("primary: {}", primary.display()));
                            }
                            if view.entries.is_empty() {
                                parts.push("additional: none".to_owned());
                            } else {
                                let mounted = view
                                    .entries
                                    .iter()
                                    .map(|entry| {
                                        format!("{} [{}]", entry.path.display(), entry.access)
                                    })
                                    .collect::<Vec<_>>()
                                    .join(", ");
                                parts.push(format!("additional: {mounted}"));
                            }
                            app.flash_success(parts.join(" · "));
                        }
                        Err(error) => app.flash_error(error.to_string()),
                    },
                );
            }
            DirsCommandAction::Add { path, access } => {
                self.dispatch_backend_operation(
                    move |application| async move {
                        application
                            .register_working_directory(session_id, path, access)
                            .await
                    },
                    |app, result| match result {
                        Ok(reg) => {
                            let status = if reg.added {
                                "Added"
                            } else if reg.updated {
                                "Updated"
                            } else {
                                "Already covered"
                            };
                            app.flash_success(format!(
                                "{status} working directory: {} [{}] ({} mounted)",
                                reg.directory.display(),
                                reg.access,
                                reg.entries.len()
                            ));
                        }
                        Err(error) => app.flash_error(error.to_string()),
                    },
                );
            }
            DirsCommandAction::Remove { path } => {
                self.dispatch_backend_operation(
                    move |application| async move {
                        application.remove_working_directory(session_id, path).await
                    },
                    |app, result| match result {
                        Ok(removal) => {
                            if removal.removed {
                                app.flash_success(format!(
                                    "Removed working directory: {} ({} remaining)",
                                    removal.directory.display(),
                                    removal.entries.len()
                                ));
                            } else {
                                app.flash_warning(format!(
                                    "Working directory was not mounted: {}",
                                    removal.directory.display()
                                ));
                            }
                        }
                        Err(error) => app.flash_error(error.to_string()),
                    },
                );
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum DirsCommandAction {
    List,
    Add {
        path: std::path::PathBuf,
        access: agena_domain::SessionWorkingDirectoryAccess,
    },
    Remove {
        path: std::path::PathBuf,
    },
}

fn split_dirs_tokens(raw: &str) -> Result<Vec<String>, String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let mut in_token = false;
    for ch in raw.chars() {
        if escaped {
            current.push(ch);
            escaped = false;
            in_token = true;
            continue;
        }
        match quote {
            Some(q) if ch == q => {
                quote = None;
                in_token = true;
            }
            Some('"') if ch == '\\' => {
                escaped = true;
            }
            Some(_) => {
                current.push(ch);
                in_token = true;
            }
            None => match ch {
                '\\' => {
                    escaped = true;
                }
                '\'' | '"' => {
                    quote = Some(ch);
                    in_token = true;
                }
                c if c.is_whitespace() => {
                    if in_token {
                        tokens.push(std::mem::take(&mut current));
                        in_token = false;
                    }
                }
                c => {
                    current.push(c);
                    in_token = true;
                }
            },
        }
    }
    if escaped || quote.is_some() {
        return Err("unterminated quote or escape".to_owned());
    }
    if in_token {
        tokens.push(current);
    }
    Ok(tokens)
}

fn parse_dirs_command_args(raw: &str) -> Result<DirsCommandAction, String> {
    use agena_domain::SessionWorkingDirectoryAccess;
    let tokens = split_dirs_tokens(raw.trim())?;
    if tokens.is_empty() || (tokens.len() == 1 && tokens[0].eq_ignore_ascii_case("list")) {
        return Ok(DirsCommandAction::List);
    }
    let head = tokens[0].to_ascii_lowercase();
    if matches!(head.as_str(), "remove" | "rm" | "del" | "delete") {
        if tokens.len() != 2 || tokens[1].trim().is_empty() {
            return Err("expected `remove <path>`".to_owned());
        }
        return Ok(DirsCommandAction::Remove {
            path: std::path::PathBuf::from(&tokens[1]),
        });
    }
    let slice = if head == "add" {
        &tokens[1..]
    } else {
        &tokens[..]
    };
    if slice.is_empty() {
        return Err("expected a directory path".to_owned());
    }
    let mut path: Option<String> = None;
    let mut access = SessionWorkingDirectoryAccess::Inherit;
    let mut idx = 0;
    while idx < slice.len() {
        let token = &slice[idx];
        if token == "--access" {
            let Some(val) = slice.get(idx + 1) else {
                return Err("missing value for --access".to_owned());
            };
            access = val.parse()?;
            idx += 2;
        } else if let Some(val) = token.strip_prefix("--access=") {
            access = val.parse()?;
            idx += 1;
        } else if path.is_none() {
            path = Some(token.clone());
            idx += 1;
        } else {
            access = token.parse()?;
            idx += 1;
        }
    }
    let Some(path) = path.filter(|p| !p.trim().is_empty()) else {
        return Err("expected a directory path".to_owned());
    };
    Ok(DirsCommandAction::Add {
        path: std::path::PathBuf::from(path),
        access,
    })
}

#[cfg(test)]
mod dirs_command_tests {
    use super::*;
    use agena_domain::SessionWorkingDirectoryAccess;

    #[test]
    fn parses_list_add_shorthand_quoted_and_remove_forms() {
        assert_eq!(parse_dirs_command_args("").unwrap(), DirsCommandAction::List);
        assert_eq!(
            parse_dirs_command_args("list").unwrap(),
            DirsCommandAction::List
        );
        assert_eq!(
            parse_dirs_command_args("add ../shared readonly").unwrap(),
            DirsCommandAction::Add {
                path: "../shared".into(),
                access: SessionWorkingDirectoryAccess::ReadOnly,
            }
        );
        assert_eq!(
            parse_dirs_command_args("\"../my repo\" --access=rw").unwrap(),
            DirsCommandAction::Add {
                path: "../my repo".into(),
                access: SessionWorkingDirectoryAccess::ReadWrite,
            }
        );
        assert_eq!(
            parse_dirs_command_args("remove \"../my repo\"").unwrap(),
            DirsCommandAction::Remove {
                path: "../my repo".into(),
            }
        );
        assert!(parse_dirs_command_args("remove").is_err());
        assert!(parse_dirs_command_args("add ../shared bogus").is_err());
    }
}

/// Which fork flavor a `/fork` or `/side` invocation runs. Both commands
/// create the same real fork (full history clone) and open it for the user;
/// `/side` additionally tracks the fork as an open side conversation so the
/// main session keeps running untouched in the background.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ForkKind {
    Fork,
    Side,
}

use crate::app_backend::PluginCommandEffect;
use crate::commands::ClientCommand;
use crate::{
    App, AppMessage, ComposerDraft, DraftSlot, Path, RunActivityTarget, RunOperation,
    TIMELINE_EVENT_LIMIT, UiAction, non_empty_owned, parse_pr_command_args, ui_text,
};
use agena_api::client_command::ClientCommandAction;
use agena_plugin_sdk::CommandStatus;
use agena_tui::main_focus::Focus;
