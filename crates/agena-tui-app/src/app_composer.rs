fn tool_detail_api_section(
    section: agena_tui_transcript::TranscriptActivitySection,
) -> Option<agena_api::live::ToolDetailSection> {
    match section {
        agena_tui_transcript::TranscriptActivitySection::Metadata => {
            Some(agena_api::live::ToolDetailSection::Metadata)
        }
        agena_tui_transcript::TranscriptActivitySection::Input => {
            Some(agena_api::live::ToolDetailSection::Input)
        }
        agena_tui_transcript::TranscriptActivitySection::Output => {
            Some(agena_api::live::ToolDetailSection::Output)
        }
        // Presentation is present in every transcript snapshot and is open by
        // default, so reopening it never needs a detail request.
        agena_tui_transcript::TranscriptActivitySection::Presentation => None,
        _ => None,
    }
}

impl App {
    pub(crate) fn heal_tool_detail_reads(&mut self) {
        let main = self.current_route_is_main();
        if !self.transcript.tool_detail_tasks.is_empty() {
            let expanded = if main {
                let width = self.layout.transcript_body.width;
                self.transcript
                    .rendered(width)
                    .nodes
                    .iter()
                    .filter(|node| node.expanded)
                    .filter_map(|node| match node.key {
                        agena_tui_transcript::TranscriptNodeKey::ActivitySection {
                            content_id: agena_tui_transcript::TranscriptContentId::StoredPart(id),
                            section,
                            ..
                        } => tool_detail_api_section(section).map(|section| (id, section)),
                        _ => None,
                    })
                    .collect::<std::collections::BTreeSet<_>>()
            } else {
                std::collections::BTreeSet::new()
            };
            let cancelled = self
                .transcript
                .tool_detail_tasks
                .keys()
                .filter(|key| {
                    !expanded.contains(key) || !self.transcript.tool_detail_loads.contains_key(key)
                })
                .copied()
                .collect::<Vec<_>>();
            for key in cancelled {
                if let Some(task) = self.transcript.tool_detail_tasks.remove(&key) {
                    task.abort();
                }
                self.transcript.tool_detail_loads.remove(&key);
                if !main {
                    self.transcript.tool_detail_pending.insert(key);
                } else {
                    self.transcript.tool_detail_pending.remove(&key);
                }
            }
        }
        if self.transcript.tool_detail_pending.is_empty() || !main {
            return;
        }
        let now = std::time::Instant::now();
        let ready = self
            .transcript
            .tool_detail_pending
            .iter()
            .filter(|key| {
                !self.transcript.tool_detail_loads.contains_key(key)
                    && self
                        .transcript
                        .tool_detail_allowed_at
                        .get(key)
                        .is_none_or(|at| *at <= now)
            })
            .copied()
            .collect::<Vec<_>>();
        if ready.is_empty() {
            return;
        }
        for key in &ready {
            self.transcript.tool_detail_pending.remove(key);
            if let Some(part) = self
                .transcript
                .parts
                .iter_mut()
                .find(|part| part.part_id == key.0)
            {
                part.sections.retain(|loaded| loaded.section != key.1);
            }
        }
        let ids = ready.into_iter().map(|(id, _)| id).collect::<Vec<_>>();
        // Closed disclosures consume no requests and no recurring work.
        self.request_expanded_tool_details(&ids);
    }

    pub(crate) fn request_expanded_tool_details(&mut self, changed_parts: &[i64]) {
        let width = self.layout.transcript_body.width;
        let sections = self
            .transcript
            .rendered(width)
            .nodes
            .iter()
            .filter(|node| node.expanded)
            .filter_map(|node| {
                let agena_tui_transcript::TranscriptNodeKey::ActivitySection {
                    content_id: agena_tui_transcript::TranscriptContentId::StoredPart(part_id),
                    section,
                    ..
                } = node.key
                else {
                    return None;
                };
                if !changed_parts.is_empty() && !changed_parts.contains(&part_id) {
                    return None;
                }
                tool_detail_api_section(section).map(|section| (part_id, section))
            })
            .collect::<Vec<_>>();
        for (part_id, section) in sections {
            self.request_tool_detail(part_id, section);
        }
    }

    pub(crate) fn enter_insert_mode(&mut self) {
        self.focus = Focus::Composer;
    }

    /// Opens the unified, cursor-preserving insertion palette. Every option
    /// stages an atomic user message part at the current composer cursor.
    pub(crate) fn open_insert_content_picker(&mut self) {
        let workspace_id = self.application.workspace_id();
        let draft_slot = self.current_draft_slot();
        let request_id = uuid::Uuid::new_v4();
        let file = ChoiceItem {
            label: ui_text::t(&self.i18n, "insert-content-file-label"),
            detail: ui_text::t(&self.i18n, "insert-content-file-detail"),
            value: "file".to_owned(),
            search_text: "file folder path attachment document image".to_owned(),
            current: false,
        };
        let mut builtin_items = vec![file];
        if let Some((_, agent, commands)) = self.external_agent_commands() {
            let label = ui_text::t(&self.i18n, "insert-content-skill-label");
            builtin_items.extend(commands.iter().filter(|command| command.skill_inline).map(
                |command| ChoiceItem {
                    label: format!("{label}: {}", command.name),
                    detail: format!("{} · {}", agent.label(), command.description),
                    value: format!("native-skill:{}", command.name),
                    search_text: format!(
                        "{} {} {}",
                        command.name,
                        agent.label(),
                        command.description
                    ),
                    current: false,
                },
            ));
        }
        let mut dialog = self.build_choice_overlay(
            ui_text::t(&self.i18n, "overlay-insert-content-title"),
            ui_text::t(&self.i18n, "overlay-insert-content-prompt"),
            None,
            builtin_items.clone(),
            ChoiceOverlayAction::InsertContent {
                workspace_id,
                draft_slot,
                request_id,
                skills: Vec::new(),
            },
            false,
            agena_tui::choice::ChoicePresentationStyle::SearchableSelect,
        );
        dialog.presentation.set_loading(true);
        self.open_choice_overlay(dialog);
        self.dispatch_backend_operation(
            move |application| async move {
                let client = application.client();
                Ok::<_, anyhow::Error>(match draft_slot {
                    crate::DraftSlot::Session(session_id) => client.list_session_skills(session_id).await?,
                    crate::DraftSlot::NewSession => client.list_skills(workspace_id).await?,
                })
            },
            move |app, result| {
                if app.application.workspace_id() != workspace_id
                    || app.current_draft_slot() != draft_slot
                {
                    return;
                }
                let Some(crate::Overlay::Choice(dialog)) = &mut app.overlay else {
                    return;
                };
                let ChoiceOverlayAction::InsertContent {
                    request_id: active_request,
                    skills,
                    ..
                } = &mut dialog.action
                else {
                    return;
                };
                if *active_request != request_id {
                    return;
                }
                dialog.presentation.set_loading(false);
                match result {
                    Ok(mut catalog) => {
                        catalog.skills.retain(|skill| {
                            skill.enabled
                                && skill.valid
                                && !skill.shadowed
                                && skill.invocation.is_none_or(|policy| policy.user_invocable)
                        });
                        catalog.skills.sort_by(|left, right| {
                            left.name.cmp(&right.name).then(left.id.cmp(&right.id))
                        });
                        let label = ui_text::t(&app.i18n, "insert-content-skill-label");
                        let mut items = builtin_items;
                        items.extend(catalog.skills.iter().map(|skill| {
                            let scope = match skill.scope {
                                agena_api::skills::SkillScope::Workspace => "Workspace",
                                agena_api::skills::SkillScope::Global => "Global",
                            };
                            ChoiceItem {
                                label: format!("{label}: {}", skill.name),
                                detail: format!("{scope} · {}", skill.description),
                                value: format!("skill:{}", skill.id),
                                search_text: format!(
                                    "{} {} {scope} {}",
                                    skill.name, skill.description, skill.path
                                ),
                                current: false,
                            }
                        }));
                        *skills = catalog.skills;
                        dialog.presentation.replace_items(items);
                    }
                    Err(error) => dialog.presentation.set_error(
                        format!(
                            "Could not load skills: {error}. Close and reopen this picker to retry."
                        ),
                        true,
                    ),
                }
            },
        );
    }

    pub(crate) fn toggle_transcript_cursor_node(&mut self, reveal_count: Option<usize>) {
        let width = self.layout.transcript_body.width;
        let height = self.layout.transcript_body.height;
        if !self.transcript.has_navigation_target() {
            self.flash_warning(ui_text::t(&self.i18n, "flash-transcript-no-selection"));
            return;
        }
        let current_node = self.transcript.current_cursor_node_cloned(width);
        let tool_detail = current_node.as_ref().and_then(|node| {
            let agena_tui_transcript::TranscriptNodeKey::ActivitySection {
                content_id,
                section,
                ..
            } = &node.key
            else {
                return None;
            };
            let agena_tui_transcript::TranscriptContentId::StoredPart(part_id) = content_id else {
                return None;
            };
            let should_fetch = matches!(
                section,
                agena_tui_transcript::TranscriptActivitySection::Metadata
                    | agena_tui_transcript::TranscriptActivitySection::Input
                    | agena_tui_transcript::TranscriptActivitySection::Output
            );
            should_fetch.then_some((*part_id, *section))
        });
        let Some((kind, expanded)) =
            self.transcript
                .toggle_cursor_node_expansion_by(width, height, reveal_count)
        else {
            return;
        };
        if expanded
            && let Some((part_id, section)) = tool_detail
            && let Some(section) = tool_detail_api_section(section)
        {
            self.request_tool_detail(part_id, section);
        }
        if expanded {
            self.request_expanded_tool_details(&[]);
        }
        self.flash_info(self.i18n.text_args(
            if expanded {
                "flash-transcript-node-expanded"
            } else {
                "flash-transcript-node-collapsed"
            },
            &agena_tui::fl_args!("kind" => transcript_node_kind_label(&self.i18n, kind)),
        ));
    }

    pub(crate) fn flash_clipboard_copy_success(
        &mut self,
        method: ClipboardCopyMethod,
        success: String,
    ) {
        if method.is_unconfirmed_terminal_request() {
            self.flash_info(ui_text::t(&self.i18n, "flash-clipboard-osc52-sent"));
        } else {
            self.flash_success(success);
        }
    }

    pub(crate) fn request_clipboard_copy(&mut self, text: String, success: String) {
        self.pending_ui_action = Some(UiAction::CopyText { text, success });
    }

    pub(crate) fn copy_transcript_cursor_node(&mut self) {
        let width = self.layout.transcript_body.width;
        if let Some(text) = self.transcript.current_selected_line_text(width) {
            let text = text.replace(
                transcript_spinner_placeholder(),
                spinner_frame(current_spinner_millis()),
            );
            self.request_clipboard_copy(
                text,
                ui_text::t(&self.i18n, "flash-transcript-line-copied"),
            );
            return;
        }
        let Some(node) = self.transcript.current_cursor_node_cloned(width) else {
            if !self.transcript.has_navigation_target() {
                self.flash_warning(ui_text::t(&self.i18n, "flash-transcript-no-selection"));
            }
            return;
        };
        let success = self.i18n.text_args(
            "flash-transcript-node-copied",
            &agena_tui::fl_args!("kind" => transcript_node_kind_label(&self.i18n, node.kind)),
        );
        self.request_clipboard_copy(node.copy_text.to_string(), success);
    }

    pub(crate) fn handle_composer_key(&mut self, key: KeyEvent) {
        if self.handle_prompt_history_search_key(key) {
            return;
        }
        if self.handle_file_mention_suggestion_key(key) {
            return;
        }
        if self.handle_slash_command_suggestion_key(key) {
            return;
        }
        if self.handle_selected_composer_item_key(key) {
            return;
        }
        if composer_slash_opens_command_palette(key, self.composer.text(), self.composer.cursor()) {
            self.reset_prompt_history_recall();
            self.open_command_palette();
            return;
        }
        if composer_up_opens_prompt_history(key, self.composer.cursor()) {
            self.open_prompt_history_search();
            return;
        }
        // Esc handling is special — double-tap clears the input. We track
        // it before consulting the configurable bindings.
        let composer_key = resolve_tui_key(KeyContext::Composer, key);
        if composer_key == Some(KeyAction::EnterView) {
            self.focus = Focus::Transcript;
            self.sync_composer_suggestions();
            return;
        }
        if key.code == KeyCode::Enter
            && key.modifiers == KeyModifiers::ALT
            && self.steer_external_agent_from_composer()
        {
            return;
        }
        // Configurable bindings define the composer map. The defaults preserve
        // the user's stated preference:
        // Enter / Ctrl+Enter = server admission, Shift+Enter / Ctrl+J = newline.
        if let Some(action) = self.keybindings.match_action(&key) {
            match action {
                ComposerAction::Submit => {
                    self.submit_or_steer();
                    return;
                }
                ComposerAction::Queue => {
                    self.queue_or_submit();
                    return;
                }
                ComposerAction::Newline => {
                    self.reset_prompt_history_recall();
                    self.composer.insert_explicit_newline();
                    self.after_composer_text_mutated();
                    return;
                }
                ComposerAction::EditQueue => {
                    if self.edit_first_queued_message() {
                        self.reset_prompt_history_recall();
                        self.after_composer_text_mutated();
                        return;
                    }
                    // No pending message leaves Ctrl+P as a no-op. Bare Up
                    // keeps its normal cursor movement except at position
                    // zero, where it opens prompt history.
                }
                ComposerAction::CancelPending => {
                    self.cancel_pending_message();
                    return;
                }
                ComposerAction::ClearInput => {
                    self.reset_prompt_history_recall();
                    self.clear_composer_state();
                    return;
                }
                ComposerAction::FocusItems => {
                    if self.toggle_composer_item_selection() {
                        return;
                    }
                }
                ComposerAction::InsertContent => {
                    self.open_insert_content_picker();
                    return;
                }
                ComposerAction::AttachFile => {
                    self.reset_prompt_history_recall();
                    self.request_file_attachment(false);
                    return;
                }
                ComposerAction::ExternalEditor => {
                    self.reset_prompt_history_recall();
                    self.pending_ui_action = Some(UiAction::EditComposerExternally);
                    return;
                }
                ComposerAction::AttachImage => {
                    self.reset_prompt_history_recall();
                    self.pending_ui_action = Some(UiAction::PasteClipboard);
                    return;
                }
                ComposerAction::OpenPendingUserInput => {
                    self.open_user_input_overlay();
                    return;
                }
                ComposerAction::OpenPendingPermission => {
                    self.open_permission_overlay();
                    return;
                }
            }
        }
        if composer_shell_edit_shortcut_is_disabled(key) {
            return;
        }
        self.reset_prompt_history_recall();
        self.composer.handle_multiline_input_key(key);
        self.after_composer_text_mutated();
    }

    pub(crate) fn after_composer_text_mutated(&mut self) {
        // Editing invalidates any mouse selection over the composer editor;
        // the stored cell range no longer maps to the same text.
        self.cancel_surface_selection();
        self.sync_composer_items_with_editor();
        self.clamp_selected_composer_item();
        self.sync_composer_suggestions();
    }

    pub(crate) fn sync_composer_suggestions(&mut self) {
        if self.prompt_history_search.is_some() {
            self.slash_command_suggestions = None;
            self.slash_command_suggestion_actions.clear();
            self.file_mention_suggestions = None;
            self.file_mention_suggestion_actions.clear();
            return;
        }
        self.sync_file_mention_suggestions();
        self.sync_slash_command_suggestions();
    }

    pub(crate) fn toggle_composer_item_selection(&mut self) -> bool {
        self.composer_item_selection
            .toggle(self.composer_items.len())
    }

    pub(crate) fn clamp_selected_composer_item(&mut self) {
        self.composer_item_selection
            .clamp(self.composer_items.len());
    }

    pub(crate) fn handle_selected_composer_item_key(&mut self, key: KeyEvent) -> bool {
        let action = match resolve_tui_key(KeyContext::ComposerItem, key) {
            Some(KeyAction::Close) => ComposerItemAction::Close,
            Some(KeyAction::Previous) => ComposerItemAction::Previous,
            Some(KeyAction::Next) => ComposerItemAction::Next,
            Some(KeyAction::Delete) => ComposerItemAction::Delete,
            Some(KeyAction::Open) => ComposerItemAction::Open,
            _ => return false,
        };
        match self
            .composer_item_selection
            .reduce(action, self.composer_items.len())
        {
            ComposerItemEffect::Ignored => false,
            ComposerItemEffect::Consumed => true,
            ComposerItemEffect::Remove(index) => {
                self.remove_composer_item(index);
                true
            }
            ComposerItemEffect::Open(index) => {
                self.open_selected_composer_item(index);
                true
            }
        }
    }

    pub(crate) fn remove_composer_item(&mut self, index: usize) {
        let Some(item) = self.composer_items.get(index) else {
            return;
        };
        let placeholder = item.placeholder().to_owned();
        let Some(range) =
            self.composer.draft_elements().into_iter().find(|range| {
                self.composer.text().get(range.clone()) == Some(placeholder.as_str())
            })
        else {
            return;
        };
        self.composer.remove_range(range.start, range.end);
        self.after_composer_text_mutated();
    }

    pub(crate) fn open_selected_composer_item(&mut self, index: usize) {
        let Some(item) = self.composer_items.get(index) else {
            return;
        };
        match item.payload() {
            agena_domain::ActivityPayload::Resource(resource) => {
                if let agena_domain::ResourceReference::WorkspacePath { path } = &resource.reference
                {
                    let path = path.clone();
                    if self
                        .application
                        .workspace_path_metadata(std::path::Path::new(path.as_str()))
                        .is_some_and(|metadata| metadata.is_directory)
                    {
                        self.flash_info(ui_text::t(&self.i18n, "flash-large-paste-no-file-view"));
                        return;
                    }
                    self.dispatch_backend_operation(
                        move |application| async move {
                            let (filename, bytes) =
                                application.download_workspace_file(&path).await?;
                            let local_path = std::env::temp_dir().join(format!(
                                "agena-open-{}-{filename}",
                                uuid::Uuid::new_v4().simple()
                            ));
                            tokio::fs::write(local_path.as_path(), bytes)
                                .await
                                .map_err(|error| {
                                    anyhow::anyhow!(
                                        "failed to stage server file for editing: {error}"
                                    )
                                })?;
                            Ok::<_, anyhow::Error>(local_path)
                        },
                        |app, result| match result {
                            Ok(path) => {
                                app.pending_ui_action = Some(UiAction::OpenPath { path });
                            }
                            Err(error) => app.flash_error(error),
                        },
                    );
                } else {
                    self.flash_info(ui_text::t(&self.i18n, "flash-large-paste-no-file-view"));
                }
            }
            agena_domain::ActivityPayload::TextArtifact(_) => {
                self.flash_info(ui_text::t(&self.i18n, "flash-large-paste-no-file-view"));
            }
            agena_domain::ActivityPayload::SkillReference(_) => {
                self.flash_info(ui_text::t(&self.i18n, "flash-skill-no-file-view"));
            }
            _ => self.flash_info(ui_text::t(&self.i18n, "flash-large-paste-no-file-view")),
        }
    }

    pub(crate) fn handle_prompt_history_search_key(&mut self, key: KeyEvent) -> bool {
        let Some(mut search) = self.prompt_history_search.take() else {
            return false;
        };
        match agena_tui::prompt_history::handle_key(&mut search, key) {
            agena_tui::prompt_history::PromptHistoryPickerEffect::KeepOpen => {
                self.prompt_history_search = Some(search);
            }
            agena_tui::prompt_history::PromptHistoryPickerEffect::Close => {}
            agena_tui::prompt_history::PromptHistoryPickerEffect::UseText(text) => {
                self.replace_composer_draft(ComposerDraft {
                    document: agena_domain::ComposerDocument(vec![
                        agena_domain::ComposerNode::Text { text },
                    ]),
                });
            }
        }
        true
    }

    pub(crate) fn open_prompt_history_search(&mut self) {
        self.sync_composer_items_with_editor();
        if !self.composer_items.is_empty() {
            self.flash_warning(ui_text::t(&self.i18n, "flash-prompt-history-items"));
            return;
        }
        if self.prompt_history.is_empty() {
            self.flash_info(ui_text::t(&self.i18n, "flash-prompt-history-empty"));
            return;
        }
        self.after_composer_text_mutated();
        let config = SearchPickerConfig::searchable();
        let mut search = PromptHistorySearchState::new(
            ui_text::t(&self.i18n, "composer-prompt-history-title"),
            String::new(),
            String::new(),
            ui_text::t(&self.i18n, "composer-prompt-history-no-matches"),
            Editor::default(),
            config,
            None,
            (),
        );
        Self::refresh_prompt_history_search(&self.prompt_history, &mut search);
        self.slash_command_suggestions = None;
        self.slash_command_suggestion_actions.clear();
        self.file_mention_suggestions = None;
        self.file_mention_suggestion_actions.clear();
        self.composer_item_selection.clear();
        self.prompt_history_search = Some(search);
    }

    pub(crate) fn refresh_prompt_history_search(
        prompt_history: &PromptHistory,
        search: &mut PromptHistorySearchState,
    ) {
        search.replace_items(
            prompt_history
                .items
                .iter()
                .enumerate()
                .rev()
                .map(|(history_index, text)| PromptHistorySearchResult {
                    history_index,
                    text: text.clone(),
                })
                .collect(),
        );
    }

    pub(crate) fn handle_file_mention_suggestion_key(&mut self, key: KeyEvent) -> bool {
        let Some(mut state) = self.file_mention_suggestions.take() else {
            return false;
        };

        match agena_tui::file_mentions::handle_key(&mut state, key) {
            agena_tui::file_mentions::FileMentionSuggestionEffect::KeepOpen => {
                self.file_mention_suggestions = Some(state);
                true
            }
            agena_tui::file_mentions::FileMentionSuggestionEffect::Dismiss => {
                self.file_mention_suggestions = Some(state);
                self.dismiss_file_mention_suggestions();
                true
            }
            agena_tui::file_mentions::FileMentionSuggestionEffect::Refresh { query } => {
                let (items, actions) = self.file_mention_suggestion_items(query.as_str());
                state.replace_items(items);
                self.file_mention_suggestion_actions = actions;
                self.file_mention_suggestions = Some(state);
                true
            }
            agena_tui::file_mentions::FileMentionSuggestionEffect::Select { key } => {
                self.complete_file_mention_suggestion(key);
                true
            }
            agena_tui::file_mentions::FileMentionSuggestionEffect::Unhandled => {
                self.file_mention_suggestions = Some(state);
                false
            }
        }
    }

    pub(crate) fn dismiss_file_mention_suggestions(&mut self) {
        if let Some(state) = self.file_mention_suggestions.take() {
            self.dismissed_file_mention_suggestions_for = Some(state.meta.fingerprint);
        }
        self.file_mention_suggestion_actions.clear();
    }

    pub(crate) fn complete_file_mention_suggestion(&mut self, key: String) {
        let Some(action) = self
            .file_mention_suggestion_actions
            .get(key.as_str())
            .cloned()
        else {
            self.file_mention_suggestions = None;
            self.file_mention_suggestion_actions.clear();
            return;
        };
        let Some(context) = self.file_mention_suggestion_context() else {
            self.file_mention_suggestions = None;
            self.file_mention_suggestion_actions.clear();
            return;
        };

        self.file_mention_suggestions = None;
        self.file_mention_suggestion_actions.clear();
        self.dismissed_file_mention_suggestions_for = None;
        self.composer
            .remove_range(context.mention_range.start, context.mention_range.end);
        if let Err(error) = self.stage_attachment_from_path(action.path.as_path()) {
            self.flash_error(error);
            return;
        }
        let after_cursor_is_space = self.composer.text()[self.composer.cursor()..]
            .chars()
            .next()
            .is_some_and(char::is_whitespace);
        if !after_cursor_is_space {
            self.composer.insert_char(' ');
        }
        self.after_composer_text_mutated();
    }

    pub(crate) fn sync_file_mention_suggestions(&mut self) {
        let Some(context) = self.file_mention_suggestion_context() else {
            self.file_mention_suggestions = None;
            self.file_mention_suggestion_actions.clear();
            return;
        };
        if self.dismissed_file_mention_suggestions_for.as_deref()
            == Some(context.fingerprint.as_str())
        {
            self.file_mention_suggestions = None;
            self.file_mention_suggestion_actions.clear();
            return;
        }

        // The remote file index can change while this client stays open.
        // Refresh only while suggestions are used, coalescing keystrokes and
        // bounding tree reads to one per ten seconds (also on failures).
        if !self.file_index_refresh_in_flight
            && self
                .file_index_refreshed_at
                .is_none_or(|at| at.elapsed() >= std::time::Duration::from_secs(10))
        {
            self.file_index_refresh_in_flight = true;
            self.file_index_refreshed_at = Some(std::time::Instant::now());
            let application = self.application.clone();
            let tx = self.tx.clone();
            tokio::spawn(async move {
                let refreshed = application.refresh_workspace_file_tree().await.is_ok();
                let _ = tx
                    .send(crate::AppMessage::AsyncOperationCompleted(Box::new(
                        move |app| {
                            app.file_index_refresh_in_flight = false;
                            if refreshed {
                                app.file_mention_suggestions = None;
                                app.sync_file_mention_suggestions();
                            }
                        },
                    )))
                    .await;
            });
        }

        if self
            .file_mention_suggestions
            .as_ref()
            .is_some_and(|state| state.meta.fingerprint == context.fingerprint)
        {
            return;
        }

        let (items, actions) = self.file_mention_suggestion_items(context.query.as_str());
        let mut state = agena_tui::file_mentions::new_state(
            ui_text::t(&self.i18n, "overlay-attach-title"),
            ui_text::t(&self.i18n, "overlay-attach-prompt"),
            ui_text::t(&self.i18n, "overlay-attach-footer"),
            ui_text::t(&self.i18n, "overlay-attach-no-match"),
            context.query,
            context.fingerprint,
        );
        state.replace_items(items);
        self.file_mention_suggestions = Some(state);
        self.file_mention_suggestion_actions = actions;
    }

    pub(crate) fn file_mention_suggestion_context(&self) -> Option<FileMentionSuggestionContext> {
        if self.focus != Focus::Composer || self.overlay.is_some() || !self.current_route_is_main()
        {
            return None;
        }
        if self.prompt_history_search.is_some() {
            return None;
        }
        file_mention_suggestion_context_for_text(self.composer.text(), self.composer.cursor())
    }

    pub(crate) fn file_mention_suggestion_items(
        &self,
        query: &str,
    ) -> (
        Vec<FileMentionSuggestionItem>,
        BTreeMap<String, FileMentionSuggestionAction>,
    ) {
        let mut items = Vec::new();
        let mut actions = BTreeMap::new();
        for (index, path) in crate::app_backend::file_index::search_workspace_files(
            &self.application,
            query,
            MAX_FILE_MENTION_SUGGESTIONS,
        )
        .unwrap_or_default()
        .into_iter()
        .enumerate()
        {
            let key = format!("path:{index}");
            let label = path
                .file_name()
                .and_then(|name| name.to_str())
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| path.display().to_string());
            actions.insert(
                key.clone(),
                FileMentionSuggestionAction { path: path.clone() },
            );
            items.push(FileMentionSuggestionItem {
                key,
                detail: path.display().to_string(),
                label,
            });
        }
        (items, actions)
    }

    pub(crate) fn handle_slash_command_suggestion_key(&mut self, key: KeyEvent) -> bool {
        let Some(mut state) = self.slash_command_suggestions.take() else {
            return false;
        };
        if resolve_tui_key(KeyContext::Suggestion, key) == Some(KeyAction::Accept)
            && self.external_agent_commands().is_some()
            && agena_domain::external_agent_command_input(self.composer.text()).is_some()
            && !state
                .selected_item()
                .is_some_and(|row| row.key.starts_with("external:"))
        {
            self.slash_command_suggestion_actions.clear();
            return false;
        }

        match agena_tui::slash_commands::handle_key(&mut state, key) {
            agena_tui::slash_commands::SlashCommandSuggestionEffect::KeepOpen => {
                self.slash_command_suggestions = Some(state);
                true
            }
            agena_tui::slash_commands::SlashCommandSuggestionEffect::Dismiss => {
                self.slash_command_suggestions = Some(state);
                self.dismiss_slash_command_suggestions();
                true
            }
            agena_tui::slash_commands::SlashCommandSuggestionEffect::Fill { key } => {
                self.complete_slash_command_suggestion(key, false);
                true
            }
            agena_tui::slash_commands::SlashCommandSuggestionEffect::Accept { key } => {
                self.complete_slash_command_suggestion(key, true);
                true
            }
            agena_tui::slash_commands::SlashCommandSuggestionEffect::Unhandled => {
                self.slash_command_suggestions = Some(state);
                false
            }
        }
    }

    pub(crate) fn dismiss_slash_command_suggestions(&mut self) {
        if let Some(state) = self.slash_command_suggestions.take() {
            self.dismissed_slash_command_suggestions_for = Some(state.meta.fingerprint);
        }
        self.slash_command_suggestion_actions.clear();
    }

    pub(crate) fn complete_slash_command_suggestion(&mut self, key: String, submit: bool) {
        let Some(action) = self
            .slash_command_suggestion_actions
            .get(key.as_str())
            .cloned()
        else {
            // A catalog refresh can invalidate a picker key between key
            // handling and completion. Drop both halves together so the App
            // never retains action metadata for a vanished TUI row.
            self.slash_command_suggestions = None;
            self.slash_command_suggestion_actions.clear();
            return;
        };

        let submit = submit && action.can_submit_without_arguments;
        let needs_space = !submit || !key.starts_with("external:");
        self.apply_slash_command_completion(&action, needs_space);
        if submit {
            self.submit_composer();
        } else {
            self.sync_composer_suggestions();
        }
    }

    fn apply_slash_command_completion(
        &mut self,
        action: &SlashCommandSuggestionAction,
        needs_space: bool,
    ) {
        let Some(context) = self.slash_command_suggestion_context() else {
            return;
        };

        let replacement = format!("/{}", action.slash_name);
        self.slash_command_suggestions = None;
        self.slash_command_suggestion_actions.clear();
        self.dismissed_slash_command_suggestions_for = None;

        self.composer
            .remove_range(context.name_range.start, context.name_range.end);
        self.composer
            .insert_str_at(context.name_range.start, replacement.as_str());

        let after_cursor_is_space = self.composer.text()[self.composer.cursor()..]
            .chars()
            .next()
            .is_some_and(char::is_whitespace);
        if needs_space && !after_cursor_is_space {
            self.composer.insert_char(' ');
        }
        self.after_composer_text_mutated();
    }

    pub(crate) fn sync_slash_command_suggestions(&mut self) {
        let Some(context) = self.slash_command_suggestion_context() else {
            self.slash_command_suggestions = None;
            self.slash_command_suggestion_actions.clear();
            return;
        };
        if self.dismissed_slash_command_suggestions_for.as_deref()
            == Some(context.fingerprint.as_str())
        {
            self.slash_command_suggestions = None;
            self.slash_command_suggestion_actions.clear();
            return;
        }

        self.load_external_agent_command_preview();
        if self
            .slash_command_suggestions
            .as_ref()
            .is_some_and(|state| state.meta.fingerprint == context.fingerprint)
        {
            return;
        }

        let (items, actions) = self.slash_command_suggestion_items("");
        if items.is_empty() {
            self.slash_command_suggestions = None;
            self.slash_command_suggestion_actions.clear();
            return;
        }

        let config = SearchPickerConfig::searchable();
        let mut state = SlashCommandSuggestionState::new(
            ui_text::t(&self.i18n, "overlay-commands-title"),
            ui_text::t(&self.i18n, "overlay-commands-prompt"),
            ui_text::t(&self.i18n, "overlay-picker-footer"),
            ui_text::t(&self.i18n, "overlay-picker-empty"),
            Editor::from_text(context.query),
            config,
            None,
            SlashCommandSuggestionMeta {
                fingerprint: context.fingerprint,
            },
        );
        state.replace_items(items);
        self.slash_command_suggestions = Some(state);
        self.slash_command_suggestion_actions = actions;
    }

    pub(crate) fn refresh_slash_command_suggestions(&mut self) {
        if let Some(mut suggestions) = self.slash_command_suggestions.take() {
            let (items, actions) = self.slash_command_suggestion_items("");
            suggestions.replace_items(items);
            self.slash_command_suggestions = Some(suggestions);
            self.slash_command_suggestion_actions = actions;
        } else {
            self.sync_slash_command_suggestions();
        }
    }

    pub(crate) fn slash_command_suggestion_context(&self) -> Option<SlashCommandSuggestionContext> {
        if self.focus != Focus::Composer || self.overlay.is_some() || !self.current_route_is_main()
        {
            return None;
        }

        let context = slash_command_suggestion_context_for_text(
            self.composer.text(),
            self.composer.cursor(),
        )?;
        Some(context)
    }

    pub(crate) fn slash_command_suggestion_items(
        &self,
        query: &str,
    ) -> (
        Vec<SlashCommandSuggestionItem>,
        BTreeMap<String, SlashCommandSuggestionAction>,
    ) {
        let query = query.trim().to_ascii_lowercase();
        let mut items = Vec::new();
        let mut actions = BTreeMap::new();
        let external_agent = self.external_agent_commands().is_some();
        for command in commands::client_command_suggestions(
            self.application.plugin_catalog().as_ref(),
            query.as_str(),
            self.is_bot_session(),
        )
        .into_iter()
        .filter(|command| {
            !external_agent || commands::command_applies_to_external_agent(command.action())
        }) {
            let name = command.name();
            let key = format!("command:{}", command.id());
            actions.insert(
                key.clone(),
                SlashCommandSuggestionAction {
                    slash_name: name.clone(),
                    can_submit_without_arguments: !command.requires_arguments(),
                },
            );
            items.push(SlashCommandSuggestionItem {
                key,
                label: format!("/{name}"),
                detail: commands::docs_summary(&self.i18n, command.docs(), command.id()),
            });
        }
        for entry in self
            .plugin_slash_commands()
            .into_iter()
            .filter(|entry| plugin_command_matches_slash_query(entry, &query))
        {
            let Some(slash_name) = plugin_command_slash_name(&entry) else {
                // A plugin may legally declare a command without a slash
                // name; skip rather than assume the suggestion source
                // pre-filtered it out.
                continue;
            };
            let key = format!("plugin-operation:{}:{}", entry.plugin_id, entry.command.id);
            actions.insert(
                key.clone(),
                SlashCommandSuggestionAction {
                    slash_name: slash_name.clone(),
                    can_submit_without_arguments: plugin_command_accepts_empty_arguments(&entry),
                },
            );
            items.push(SlashCommandSuggestionItem {
                key,
                label: format!("/{slash_name}"),
                detail: plugin_command_detail(&entry),
            });
        }
        if let Some((_, agent, commands)) = self.external_agent_command_catalog() {
            for command in commands {
                let slash_name = command.qualified_name();
                let detail = crate::app_command_helpers::external_command_detail(
                    &self.i18n, &agent, command,
                );
                if !format!("{slash_name} {detail}")
                    .to_ascii_lowercase()
                    .contains(&query)
                {
                    continue;
                }
                let key = format!("external:{slash_name}");
                items.push(SlashCommandSuggestionItem {
                    key: key.clone(),
                    label: format!("/{slash_name}"),
                    detail,
                });
                actions.insert(
                    key,
                    SlashCommandSuggestionAction {
                        slash_name,
                        can_submit_without_arguments: !command.skill
                            && command.argument_hint.is_none(),
                    },
                );
            }
        }
        (items, actions)
    }

    /// Editing and dropping pending input are conditional backend mutations.
    pub(crate) fn edit_first_queued_message(&mut self) -> bool {
        self.request_first_queued_message_action(true)
    }

    pub(crate) fn cancel_pending_message(&mut self) {
        if !self.request_first_queued_message_action(false) {
            self.flash_info(ui_text::t(&self.i18n, "flash-no-pending-message"));
        }
    }
}
use crate::{
    App, BTreeMap, ChoiceItem, ChoiceOverlayAction, ClipboardCopyMethod, ComposerDraft, Editor,
    FileMentionSuggestionAction, FileMentionSuggestionContext, FileMentionSuggestionItem, KeyEvent,
    MAX_FILE_MENTION_SUGGESTIONS, PromptHistory, PromptHistorySearchResult,
    PromptHistorySearchState, SlashCommandSuggestionAction, SlashCommandSuggestionContext,
    SlashCommandSuggestionItem, SlashCommandSuggestionMeta, SlashCommandSuggestionState, UiAction,
    commands, current_spinner_millis, file_mention_suggestion_context_for_text,
    plugin_command_accepts_empty_arguments, plugin_command_detail,
    plugin_command_matches_slash_query, plugin_command_slash_name,
    slash_command_suggestion_context_for_text, spinner_frame, transcript_node_kind_label,
    transcript_spinner_placeholder, ui_text,
};
use agena_tui::keymap::{KeyAction, KeyContext, resolve as resolve_tui_key};
use agena_tui::main_focus::Focus;
use agena_tui::{
    composer::{ComposerItemAction, ComposerItemEffect},
    input::ComposerAction,
};
use agena_tui_components::SearchPickerConfig;
use crossterm::event::{KeyCode, KeyModifiers};

fn composer_slash_opens_command_palette(key: KeyEvent, text: &str, cursor: usize) -> bool {
    key.code == KeyCode::Char('/')
        && key.modifiers == KeyModifiers::NONE
        && text.is_empty()
        && cursor == 0
}

fn composer_up_opens_prompt_history(key: KeyEvent, cursor: usize) -> bool {
    key.code == KeyCode::Up && key.modifiers == KeyModifiers::NONE && cursor == 0
}

/// The composer deliberately uses standard terminal/editor movement and
/// deletion keys rather than the shell-style Ctrl chord family. Keep these
/// chords inert here so the help surface and actual editing behavior agree.
fn composer_shell_edit_shortcut_is_disabled(key: KeyEvent) -> bool {
    key.modifiers == KeyModifiers::CONTROL
        && matches!(
            key.code,
            KeyCode::Char('a' | 'e' | 'b' | 'f' | 'p' | 'n' | 'd' | 'w' | 'u' | 'k' | 'y')
        )
}
