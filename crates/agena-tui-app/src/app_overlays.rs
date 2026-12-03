impl App {
    pub(crate) fn handle_choice_overlay_key(
        &mut self,
        key: KeyEvent,
        dialog: &mut ChoiceOverlay,
    ) -> bool {
        if resolve_tui_key(KeyContext::SessionModel, key) == Some(KeyAction::SettingsSource)
            && let crate::ChoiceOverlayAction::SessionModelMode { step, .. } = dialog.action
        {
            self.open_session_model_mode_source(step);
            return false;
        }
        let action = match resolve_tui_key(KeyContext::Choice, key) {
            Some(KeyAction::Accept) => agena_tui::choice::ChoicePresentationAction::Accept,
            _ => agena_tui::choice::ChoicePresentationAction::Input(key),
        };
        match agena_tui::choice::reduce(&mut dialog.presentation, action) {
            agena_tui::choice::ChoicePresentationEffect::Close => true,
            agena_tui::choice::ChoicePresentationEffect::KeepOpen => false,
            agena_tui::choice::ChoicePresentationEffect::Commit(selection) => {
                self.commit_choice_overlay(dialog, selection)
            }
        }
    }

    pub(crate) fn handle_session_search_overlay_key(
        &mut self,
        key: KeyEvent,
        dialog: &mut SessionSearchOverlay,
    ) -> bool {
        use agena_tui_components::{SearchPickerFocus, SearchPickerPhase};
        use crossterm::event::{KeyCode, KeyModifiers};
        let results = dialog.focus == SearchPickerFocus::Results;
        let action = resolve_tui_key(KeyContext::SessionSearch, key);
        let ready = !matches!(
            dialog.phase,
            SearchPickerPhase::Searching { .. }
                | SearchPickerPhase::Error {
                    keep_results: false
                }
        );
        match action {
            Some(KeyAction::Open) => {
                if ready && let Some(session) = dialog.selected_item().cloned() {
                    self.open_session(session.session_id, session.title);
                    self.focus = Focus::Composer;
                    return true;
                }
            }
            Some(KeyAction::HubTogglePinned | KeyAction::ToggleFavorite)
                if results || key.modifiers.contains(KeyModifiers::ALT) =>
            {
                if ready && let Some(session) = dialog.selected_item() {
                    if action == Some(KeyAction::HubTogglePinned) {
                        let session_id = session.session_id;
                        let pinned = self.toggle_session_pin(session_id, session.pinned);
                        dialog.meta.remember_marks(session_id, Some(pinned), None);
                    } else {
                        let session_id = session.session_id;
                        let favorite = self.toggle_session_favorite(session_id, session.favorite);
                        dialog.meta.remember_marks(session_id, None, Some(favorite));
                    }
                    for item in &mut dialog.items {
                        dialog.meta.apply_marks(item);
                    }
                }
            }
            Some(KeyAction::SearchForward)
                if results || key.modifiers.contains(KeyModifiers::CONTROL) =>
            {
                dialog.focus = SearchPickerFocus::Input;
                dialog.meta.advance_after_load = None;
            }
            Some(KeyAction::NextTab) => {
                dialog.focus = if results {
                    SearchPickerFocus::Input
                } else {
                    SearchPickerFocus::Results
                };
                dialog.meta.advance_after_load = None;
            }
            Some(KeyAction::PageUp | KeyAction::PageDown) => {
                dialog.focus = SearchPickerFocus::Results;
                self.page_session_search(dialog, action == Some(KeyAction::PageDown));
            }
            Some(KeyAction::Home | KeyAction::End) if results => {
                dialog.meta.advance_after_load = None;
                if action == Some(KeyAction::Home) {
                    dialog.move_selection_home();
                } else {
                    dialog.move_selection_end();
                }
            }
            Some(KeyAction::Refresh) => {
                if !dialog.is_loading() {
                    if dialog.meta.has_more && dialog.error_message.is_some() {
                        let target = dialog.selected.saturating_add(dialog.page_size());
                        self.request_more_session_search_results(dialog, target);
                    } else {
                        self.reset_session_search_query(
                            dialog,
                            dialog.input.text().trim().to_string(),
                        );
                    }
                }
            }
            _ if results
                && key.modifiers.is_empty()
                && matches!(key.code, KeyCode::Left | KeyCode::Right) =>
            {
                self.page_session_search(dialog, key.code == KeyCode::Right);
            }
            _ if !results && key.code == KeyCode::Esc && key.modifiers.is_empty() => {
                dialog.focus = SearchPickerFocus::Results;
                dialog.meta.advance_after_load = None;
            }
            _ => {
                if results
                    && key.code == KeyCode::Down
                    && dialog.is_loading()
                    && dialog.selected.saturating_add(1) >= dialog.items.len()
                {
                    return false;
                }
                let selected_before = dialog.selected;
                dialog.meta.advance_after_load = None;
                match dialog.handle_input_key(key) {
                    SearchPickerInputResult::Close => return true,
                    SearchPickerInputResult::Navigated => {
                        if results
                            && dialog.selected == selected_before
                            && key.code == KeyCode::Down
                        {
                            self.request_more_session_search_results(
                                dialog,
                                selected_before.saturating_add(1),
                            );
                        }
                    }
                    SearchPickerInputResult::Edited { changed } => {
                        if changed {
                            self.reset_session_search_query(
                                dialog,
                                dialog.input.text().trim().to_string(),
                            );
                        }
                    }
                }
            }
        }
        false
    }

    fn page_session_search(&mut self, dialog: &mut SessionSearchOverlay, forward: bool) {
        if forward && dialog.is_loading() && dialog.current_page() + 1 == dialog.page_count() {
            return;
        }
        dialog.meta.advance_after_load = None;
        if forward && dialog.current_page() + 1 == dialog.page_count() {
            let target = dialog.selected.saturating_add(dialog.page_size());
            self.request_more_session_search_results(dialog, target);
        } else {
            dialog.move_selection_page(if forward { 1 } else { -1 });
        }
    }

    fn request_more_session_search_results(
        &mut self,
        dialog: &mut SessionSearchOverlay,
        target: usize,
    ) {
        if dialog.is_loading()
            || !dialog.meta.has_more
            || dialog.meta.mode == SessionViewMode::Subtree
        {
            return;
        }
        let Some(SessionSearchEffect::LoadPage { page_index, cursor }) =
            dialog.meta.request_next_page()
        else {
            return;
        };
        dialog.meta.advance_after_load =
            dialog.selected_item().map(|item| (item.session_id, target));
        dialog.clear_error();
        dialog.begin_append();
        dialog.footer = self.session_search_footer(dialog);
        dialog.meta.request_id = self.request_session_search_page(
            dialog.meta.mode,
            dialog.input.text().trim().to_string(),
            page_index,
            cursor,
        );
    }

    pub(crate) fn update_session_search_marks(
        &mut self,
        session_id: i64,
        pinned: Option<bool>,
        favorite: Option<bool>,
    ) {
        let Some((host, mut dialog)) = self.take_session_search_dialog() else {
            return;
        };
        dialog.meta.remember_marks(session_id, pinned, favorite);
        for item in &mut dialog.items {
            dialog.meta.apply_marks(item);
        }
        self.restore_session_search_dialog(host, dialog);
    }

    pub(crate) fn reset_session_search_query(
        &mut self,
        dialog: &mut SessionSearchOverlay,
        query: String,
    ) {
        let _ = dialog.meta.reset_for_query();
        dialog.selected = 0;
        dialog.replace_items(Vec::new());
        dialog.clear_error();
        dialog.set_loading(true);
        dialog.footer = self.session_search_footer(dialog);
        match dialog.meta.mode {
            SessionViewMode::Subtree => {
                if let Some(session_id) = dialog.meta.scope_session_id {
                    dialog.meta.request_id = self.request_session_search_subtree(session_id, query);
                }
            }
            SessionViewMode::All | SessionViewMode::Roots => {
                dialog.meta.request_id =
                    self.request_session_search_page(dialog.meta.mode, query, 0, None);
            }
        }
    }

    pub(crate) fn refresh_session_search_overlay_local(&self, dialog: &mut SessionSearchOverlay) {
        let query = dialog.input.text().trim();
        let filtered = dialog
            .meta
            .all_items
            .iter()
            .filter(|session| session.matches_query(query))
            .cloned()
            .collect::<Vec<_>>();
        let _ = dialog.meta.reset_for_query();
        dialog.replace_items(filtered);
        dialog.set_loading(false);
        dialog.footer = self.session_search_footer(dialog);
    }

    pub(crate) fn session_search_footer(&self, dialog: &SessionSearchOverlay) -> String {
        let scope = match dialog.meta.mode {
            SessionViewMode::All => ui_text::t(&self.i18n, "overlay-session-search-scope-all"),
            SessionViewMode::Roots => ui_text::t(&self.i18n, "overlay-session-search-scope-roots"),
            SessionViewMode::Subtree => {
                ui_text::t(&self.i18n, "overlay-session-search-scope-subtree")
            }
        };
        if dialog.meta.mode == SessionViewMode::Subtree {
            let total = dialog
                .meta
                .all_items
                .iter()
                .filter(|session| session.matches_query(dialog.input.text().trim()))
                .count();
            return self.i18n.text_args(
                "overlay-session-search-footer-local",
                &agena_tui::fl_args!(
                    "scope" => scope,
                    "total" => total as i64,
                ),
            );
        }

        let end_state = if dialog.meta.has_more {
            ui_text::t(&self.i18n, "overlay-session-search-tail-more")
        } else {
            ui_text::t(&self.i18n, "overlay-session-search-tail-end")
        };
        self.i18n.text_args(
            "overlay-session-search-footer-remote",
            &agena_tui::fl_args!(
                "scope" => scope,
                "loaded" => dialog.items.len() as i64,
                "tail" => end_state,
            ),
        )
    }

    pub(crate) fn handle_selection_picker_key(
        &mut self,
        key: KeyEvent,
        dialog: &mut SelectionPickerOverlay,
    ) -> bool {
        let action = match resolve_tui_key(KeyContext::Picker, key) {
            Some(KeyAction::Accept) => agena_tui::selection_picker::SelectionPickerAction::Accept,
            _ => agena_tui::selection_picker::SelectionPickerAction::Input(key),
        };
        match agena_tui::selection_picker::reduce(&mut dialog.presentation, action) {
            agena_tui::selection_picker::SelectionPickerEffect::Close => true,
            agena_tui::selection_picker::SelectionPickerEffect::KeepOpen => false,
            agena_tui::selection_picker::SelectionPickerEffect::Activate { key } => {
                let Some(action) = dialog.actions.get(key.as_str()).cloned() else {
                    return false;
                };
                match action {
                    SelectionPickerCommand::ProviderCreate => {
                        self.route_stack
                            .push(Route::SelectionPicker(dialog.clone()));
                        self.open_provider_studio(None);
                        false
                    }
                    SelectionPickerCommand::Provider { provider_id } => {
                        self.route_stack
                            .push(Route::SelectionPicker(dialog.clone()));
                        self.open_provider_studio(Some(provider_id.as_str()));
                        false
                    }
                }
            }
        }
    }

    pub(crate) fn handle_command_palette_key(
        &mut self,
        key: KeyEvent,
        dialog: &mut CommandPaletteOverlay,
    ) -> bool {
        let accept = resolve_tui_key(KeyContext::Picker, key) == Some(KeyAction::Accept);
        let action = if accept {
            agena_tui::command_palette::CommandPaletteAction::Accept
        } else {
            agena_tui::command_palette::CommandPaletteAction::Input(key)
        };
        match agena_tui::command_palette::reduce(&mut dialog.presentation, action) {
            agena_tui::command_palette::CommandPaletteEffect::Close => true,
            agena_tui::command_palette::CommandPaletteEffect::KeepOpen => {
                if !accept || self.external_agent_commands().is_none() {
                    return false;
                }
                // A known native command can start the conversation before
                // the agent has advertised its catalog.
                let input = format!("/{}", dialog.presentation.input.text());
                if agena_domain::external_agent_command_input(&input).is_none() {
                    return false;
                }
                self.composer.set_text(input);
                self.focus = Focus::Composer;
                self.submit_composer();
                true
            }
            agena_tui::command_palette::CommandPaletteEffect::Activate { key } => {
                let Some(action) = dialog.actions.get(key.as_str()).cloned() else {
                    return false;
                };
                match action {
                    CommandPaletteCommand::BuiltIn(command) => {
                        // A required argument cannot be conjured here, so stage
                        // the command in the composer; everything else runs.
                        if command.requires_arguments() {
                            let name = command.name();
                            self.prepare_composer_command(name.as_str());
                        } else {
                            self.execute_command(command.as_ref(), "");
                        }
                    }
                    CommandPaletteCommand::Plugin(entry) => {
                        if plugin_command_accepts_empty_arguments(&entry) {
                            self.execute_plugin_slash_command(*entry, "");
                        } else if let Some(command_name) = plugin_command_slash_name(&entry) {
                            self.prepare_composer_command(command_name.as_str());
                        }
                    }
                    CommandPaletteCommand::NativeAgentBrowser => self.open_native_agent_browser(),
                    CommandPaletteCommand::NativeAgentManagement { session_id } => {
                        self.open_native_agent_management(session_id)
                    }
                    CommandPaletteCommand::NativeAgentAuth { session_id } => {
                        self.open_native_agent_auth(session_id)
                    }
                    CommandPaletteCommand::ExternalAgentActivity { session_id } => {
                        self.open_external_agent_activity(session_id);
                    }
                    CommandPaletteCommand::ExternalAgentWork { session_id } => {
                        self.request_external_agent_work(session_id, None);
                    }
                    CommandPaletteCommand::ExternalAgentSuggestion {
                        session_id,
                        suggestion,
                    } => {
                        if self.composer.text().is_empty()
                            && self.composer_items.is_empty()
                            && self.external_agent_suggestions().is_some_and(
                                |(current, choices)| {
                                    current == session_id && choices.contains(&suggestion)
                                },
                            )
                        {
                            self.reset_prompt_history_recall();
                            self.restore_composer_draft(crate::ComposerDraft {
                                document: suggestion.composer_document(),
                            });
                            self.focus = Focus::Composer;
                            self.after_composer_text_mutated();
                        }
                    }
                    CommandPaletteCommand::External {
                        session_id,
                        command,
                    } => {
                        if self
                            .external_agent_commands()
                            .is_some_and(|(current, _, commands)| {
                                current == session_id && commands.contains(&command)
                            })
                        {
                            let name = command.qualified_name();
                            if command.skill || command.argument_hint.is_some() {
                                self.prepare_composer_command(&name);
                            } else {
                                self.composer.set_text(format!("/{name}"));
                                self.focus = Focus::Composer;
                                self.submit_composer();
                            }
                        }
                    }
                }
                true
            }
        }
    }

    pub(crate) fn handle_session_navigation_key(
        &mut self,
        key: KeyEvent,
        dialog: &mut SessionNavigationOverlay,
    ) -> bool {
        let action = match resolve_tui_key(KeyContext::Picker, key) {
            Some(KeyAction::Accept) => {
                agena_tui_session::session_navigation::SessionNavigationAction::Accept
            }
            _ => agena_tui_session::session_navigation::SessionNavigationAction::Input(key),
        };
        match agena_tui_session::session_navigation::reduce(&mut dialog.presentation, action) {
            agena_tui_session::session_navigation::SessionNavigationEffect::Close => true,
            agena_tui_session::session_navigation::SessionNavigationEffect::KeepOpen => false,
            agena_tui_session::session_navigation::SessionNavigationEffect::Open { key } => {
                let Some(SessionNavigationCommand::OpenSession { session_id }) =
                    dialog.actions.get(key.as_str()).cloned()
                else {
                    return false;
                };
                self.open_session(
                    session_id,
                    ui_text::session_fallback_title(&self.i18n, session_id),
                );
                self.focus = Focus::Transcript;
                true
            }
            agena_tui_session::session_navigation::SessionNavigationEffect::Rewind { key } => {
                let Some(SessionNavigationCommand::Rewind {
                    session_id,
                    at_message_id,
                    message_document,
                    target,
                }) = dialog.actions.get(key.as_str()).cloned()
                else {
                    return false;
                };
                self.open_rewind_mode_picker(session_id, at_message_id, message_document, target);
                true
            }
        }
    }

    pub(crate) fn handle_session_model_chooser_overlay_key(
        &mut self,
        key: KeyEvent,
        dialog: &mut SessionModelChooserOverlay,
    ) -> bool {
        dialog.meta.editable =
            self.settings_model_editable(dialog.meta.purpose, dialog.meta.explicit_local);
        for item in &mut dialog.items {
            item.disabled = !dialog.meta.editable;
        }
        match agena_tui::model_chooser::reduce(
            dialog,
            agena_tui::model_chooser::SessionModelChooserAction::Input(key),
        ) {
            agena_tui::model_chooser::SessionModelChooserReducerEffect::Close => true,
            agena_tui::model_chooser::SessionModelChooserReducerEffect::KeepOpen => false,
            agena_tui::model_chooser::SessionModelChooserReducerEffect::Source => {
                self.open_settings_model_source(dialog.meta.purpose);
                false
            }
            agena_tui::model_chooser::SessionModelChooserReducerEffect::Select {
                purpose,
                identity,
            } => {
                if purpose == SessionModelChooserPurpose::RuntimeOverride {
                    return self.apply_model_override_from_source(
                        model_ref_from_session_model_identity(identity),
                        dialog.meta.explicit_local,
                    );
                }
                // Every other purpose persists the picked model (and its modes)
                // through the settings studio's own layer write.
                let model = model_ref_from_session_model_identity(identity);
                let (thinking_mode, speed_mode, verbosity) =
                    self.settings_model_initial_modes(purpose, &model);
                self.open_model_selection_mode_step_or_finish(
                    purpose,
                    dialog.meta.explicit_local,
                    model,
                    thinking_mode,
                    speed_mode,
                    verbosity,
                    SessionModelModeStep::ThinkingMode,
                );
                false
            }
        }
    }

    pub(crate) fn handle_timeline_overlay_key(
        &mut self,
        key: KeyEvent,
        dialog: &mut TimelineOverlay,
    ) -> bool {
        match dialog.handle_input_key(key) {
            SearchPickerInputResult::Close => true,
            SearchPickerInputResult::Navigated => false,
            SearchPickerInputResult::Edited { .. } => false,
        }
    }

    pub(crate) fn open_provider_studio_user_agent_editor(
        &self,
        dialog: &mut ProviderStudioOverlay,
        adapter_id: String,
    ) {
        let prompt_key = if dialog
            .draft
            .adapters
            .get(&adapter_id)
            .and_then(|adapter| adapter.configured_user_agent.as_ref())
            .is_some_and(|configured| configured.has_extra_user_agent_header)
        {
            "provider-user-agent-extra-header-prompt"
        } else {
            "provider-user-agent-prompt"
        };
        let input = provider_studio_custom_user_agent(&dialog.draft, &adapter_id)
            .unwrap_or_default()
            .replace('\t', USER_AGENT_TAB);
        dialog.editor = Some(ProviderStudioEditor::new(
            self.i18n.text("provider-user-agent-title"),
            self.i18n.text_args(
                prompt_key,
                &agena_tui::fl_args!("adapter" => adapter_id, "user_agent" => agena_domain::AGENA_USER_AGENT),
            ),
            self.i18n.text("overlay-provider-studio-edit-footer"),
            false,
            Editor::from_text(input),
            ProviderStudioEditorAction::AdapterUserAgent { adapter_id },
        ));
    }

    pub(crate) fn paste_provider_studio_editor(editor: &mut ProviderStudioEditor, text: &str) {
        if matches!(
            editor.action,
            ProviderStudioEditorAction::AdapterUserAgent { .. }
        ) {
            editor.input.insert_str(&text.replace('\t', USER_AGENT_TAB));
        } else {
            editor.input.insert_str(text);
        }
    }

    pub(crate) fn handle_provider_studio_overlay_key(
        &mut self,
        key: KeyEvent,
        dialog: &mut ProviderStudioOverlay,
    ) -> bool {
        if let Some(editor) = dialog.editor.as_mut() {
            match drive_editor_dialog_key(editor, key) {
                EditorDialogKeyResult::Continue => return false,
                EditorDialogKeyResult::Close => {
                    dialog.editor = None;
                    return false;
                }
                EditorDialogKeyResult::Submit(action, input) => match action {
                    ProviderStudioEditorAction::Field(field) => {
                        if let Err(error) = self.commit_provider_studio_field(dialog, field, input)
                        {
                            self.flash_error(error);
                            return false;
                        }
                        dialog.editor = None;
                        return false;
                    }
                    ProviderStudioEditorAction::AdapterUserAgent { adapter_id } => {
                        let input = input.replace(USER_AGENT_TAB, "\t");
                        let user_agent = input.trim();
                        let adapter = dialog.draft.adapters.get(&adapter_id);
                        let configured = adapter
                            .and_then(|adapter| adapter.configured_user_agent.as_ref())
                            .and_then(|configured| configured.user_agent.as_deref())
                            .unwrap_or_default();
                        let edit = if user_agent == configured {
                            None
                        } else if user_agent.is_empty() {
                            Some(ProviderDraftUserAgentEdit::Default)
                        } else if agena_provider::is_valid_user_agent(user_agent) {
                            Some(ProviderDraftUserAgentEdit::Custom {
                                user_agent: user_agent.to_owned(),
                            })
                        } else {
                            self.flash_error(self.i18n.text_args(
                                "flash-provider-save-error-invalid-user-agent",
                                &agena_tui::fl_args!("adapter" => adapter_id.as_str()),
                            ));
                            return false;
                        };
                        if adapter.and_then(|adapter| adapter.user_agent_edit.as_ref())
                            != edit.as_ref()
                        {
                            dialog
                                .draft
                                .adapters
                                .entry(adapter_id)
                                .or_default()
                                .user_agent_edit = edit;
                            dialog.mark_dirty();
                        }
                        dialog.editor = None;
                        return false;
                    }
                    ProviderStudioEditorAction::AuthFormField(index) => {
                        match self.commit_provider_studio_auth_form_field(dialog, index, &input) {
                            Ok(()) => dialog.editor = None,
                            Err(error) => self.flash_error(error),
                        }
                        return false;
                    }
                    ProviderStudioEditorAction::AuthCallback => {
                        match self.submit_provider_studio_auth_callback(dialog, &input) {
                            Ok(()) => dialog.editor = None,
                            Err(error) => self.flash_error(error),
                        }
                        return false;
                    }
                    ProviderStudioEditorAction::NewModel { adapter_id } => {
                        let value = input.trim().to_string();
                        match self.add_provider_studio_manual_model(dialog, adapter_id, value) {
                            Ok(()) => dialog.editor = None,
                            Err(error) => self.flash_error(error),
                        }
                        return false;
                    }
                    ProviderStudioEditorAction::ModelField(field) => {
                        let value = input.trim().to_string();
                        if let Err(error) =
                            self.commit_provider_studio_model_field(dialog, field, value)
                        {
                            self.flash_error(error);
                            return false;
                        }
                        dialog.editor = None;
                        return false;
                    }
                },
            }
        }

        if dialog.auth_flow.is_some() {
            self.handle_provider_studio_auth_flow_key(key, dialog);
            return false;
        }

        if dialog.credential_request.is_some() {
            return false;
        }

        if dialog.model_page.is_some() {
            return self.handle_provider_studio_model_page_key(key, dialog);
        }

        if dialog.detail_page.is_some() {
            return self.handle_provider_studio_detail_page_key(key, dialog);
        }

        match resolve_tui_key(KeyContext::ProviderStudio, key) {
            Some(KeyAction::Close) => true,
            Some(KeyAction::NextTab) => {
                dialog.selection.next_focus();
                false
            }
            Some(KeyAction::PreviousTab) => {
                dialog.selection.prev_focus();
                false
            }
            Some(KeyAction::Toggle)
                if dialog.selection.focus() == ProviderStudioFocus::Adapters =>
            {
                self.toggle_provider_studio_selected_adapter(dialog);
                false
            }
            Some(KeyAction::Toggle) if dialog.selection.focus() == ProviderStudioFocus::Models => {
                self.toggle_provider_studio_selected_model(dialog);
                false
            }
            Some(KeyAction::MoveUp) => {
                self.move_provider_studio_selection(dialog, -1);
                false
            }
            Some(KeyAction::MoveDown) => {
                self.move_provider_studio_selection(dialog, 1);
                false
            }
            Some(KeyAction::Delete) if dialog.save_request.is_none() => {
                self.open_provider_studio_delete_selected_confirm(dialog);
                false
            }
            Some(KeyAction::ProviderRefreshModels) => {
                self.request_provider_studio_adapter_models(dialog);
                false
            }
            Some(KeyAction::ProviderAddModel) if dialog.save_request.is_none() => {
                self.open_provider_studio_new_model_editor(dialog);
                false
            }
            Some(KeyAction::ProviderSaveAdapter) if dialog.save_request.is_none() => {
                self.request_provider_studio_save_selected_adapter(dialog);
                false
            }
            Some(KeyAction::ProviderSave) if dialog.save_request.is_none() => {
                self.request_provider_studio_save_draft(dialog);
                false
            }
            Some(KeyAction::Activate) if dialog.save_request.is_none() => {
                self.activate_provider_studio_focus(dialog);
                false
            }
            _ => false,
        }
    }

    pub(crate) fn handle_model_catalog_studio_overlay_key(
        &mut self,
        key: KeyEvent,
        dialog: &mut ModelCatalogStudioOverlay,
    ) -> bool {
        if let Some((adapter_id, model_id)) = dialog.model_target.as_ref()
            && dialog.editor.is_none()
            && !dialog.presentation.loading()
            && key.code == crossterm::event::KeyCode::Enter
        {
            let catalog = dialog.presentation.selected_item().and_then(|item| {
                dialog
                    .rows
                    .iter()
                    .find(|row| row.model_id == item.key)
                    .cloned()
            });
            let Some(catalog) = catalog else {
                return false;
            };
            let Some((host, mut parent)) = self.take_provider_studio_dialog() else {
                self.flash_error(ui_text::t(&self.i18n, "flash-provider-studio-context-lost"));
                return false;
            };
            if parent.model_page.as_ref().is_none_or(|page| {
                page.adapter_id != *adapter_id || page.original_model_id != *model_id
            }) {
                self.restore_provider_studio_dialog(host, parent);
                self.flash_error(ui_text::t(&self.i18n, "flash-provider-studio-context-lost"));
                return false;
            }
            let result = self.apply_provider_studio_catalog_selection(&mut parent, catalog.clone());
            self.restore_provider_studio_dialog(host, parent);
            return match result {
                Ok(()) => {
                    self.flash_success(self.i18n.text_args(
                        "flash-provider-studio-catalog-template-applied",
                        &agena_tui::fl_args!("model" => catalog.model_id),
                    ));
                    true
                }
                Err(error) => {
                    self.flash_error(error);
                    false
                }
            };
        }
        if let Some(editor) = dialog.editor.as_mut() {
            return match drive_input_dialog_key(editor, key) {
                InputDialogKeyResult::Close => {
                    dialog.editor = None;
                    false
                }
                InputDialogKeyResult::Submit(_, value) => {
                    let effect = dialog.presentation.begin_query(value.trim());
                    dialog.editor = None;
                    if let agena_tui::model_catalog::ModelCatalogEffect::LoadPage {
                        query,
                        offset,
                    } = effect
                    {
                        self.request_model_catalog_page(query, offset);
                    }
                    false
                }
                InputDialogKeyResult::Continue => false,
            };
        }

        match agena_tui::model_catalog::handle_key(&mut dialog.presentation, key) {
            agena_tui::model_catalog::ModelCatalogEffect::Close => true,
            agena_tui::model_catalog::ModelCatalogEffect::OpenSearch => {
                dialog.editor =
                    Some(self.build_model_catalog_search_overlay(dialog.presentation.query()));
                false
            }
            agena_tui::model_catalog::ModelCatalogEffect::Refresh => {
                self.request_model_catalog_refresh();
                false
            }
            agena_tui::model_catalog::ModelCatalogEffect::LoadPage { query, offset } => {
                self.request_model_catalog_page(query, offset);
                false
            }
            agena_tui::model_catalog::ModelCatalogEffect::KeepOpen => false,
        }
    }
}

use crate::app_provider_text::USER_AGENT_TAB;
use crate::provider_studio::provider_selection::provider_studio_custom_user_agent;
use crate::{
    App, ChoiceOverlay, CommandPaletteCommand, CommandPaletteOverlay, Editor,
    EditorDialogKeyResult, InputDialogKeyResult, KeyEvent, ModelCatalogStudioOverlay, ModelRef,
    ProviderStudioEditor, ProviderStudioEditorAction, ProviderStudioFocus, ProviderStudioOverlay,
    Route, SearchPickerInputResult, SelectionPickerCommand, SelectionPickerOverlay,
    SessionModelChooserOverlay, SessionModelChooserPurpose, SessionModelModeStep,
    SessionNavigationCommand, SessionNavigationOverlay, SessionSearchOverlay, TimelineOverlay,
    drive_editor_dialog_key, drive_input_dialog_key, plugin_command_accepts_empty_arguments,
    plugin_command_slash_name, ui_text,
};
use agena_provider::draft::ProviderDraftUserAgentEdit;
use agena_tui::keymap::{KeyAction, KeyContext, resolve as resolve_tui_key};
use agena_tui::main_focus::Focus;
use agena_tui::model_chooser::SessionModelIdentity;
use agena_tui_session::{session_search::SessionSearchEffect, session_view::SessionViewMode};

fn model_ref_from_session_model_identity(identity: SessionModelIdentity) -> ModelRef {
    match identity.adapter_id {
        Some(adapter_id) => {
            ModelRef::new_with_adapter(identity.provider_id, adapter_id, identity.model_id)
        }
        None => ModelRef::new(identity.provider_id, identity.model_id),
    }
}
