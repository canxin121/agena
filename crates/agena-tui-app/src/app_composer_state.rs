const MAX_RESOURCE_ATTACHMENTS_PER_MESSAGE: usize = 8;
const MAX_SKILL_REFERENCES_PER_MESSAGE: usize = 8;
const MAX_CLIPBOARD_UPLOAD_BYTES: u64 = 20 * 1024 * 1024;
const MAX_CLIPBOARD_UPLOAD_TOTAL_BYTES: u64 = 40 * 1024 * 1024;

#[derive(Debug)]
struct ClipboardUploadCandidate {
    path: PathBuf,
    temporary: bool,
    image_info: Option<PastedImageInfo>,
    placeholder: String,
}

#[derive(Debug)]
struct UploadedClipboardAttachment {
    resource: agena_api::resource::WorkspaceFileUploadResource,
    image_info: Option<PastedImageInfo>,
    placeholder: String,
}

#[derive(Debug, Default)]
struct ClipboardUploadBatch {
    uploaded: Vec<UploadedClipboardAttachment>,
    failures: Vec<(String, String)>,
}

struct PendingComposerRemoval {
    start: usize,
    end: usize,
    cursor: usize,
}

impl App {
    pub(crate) fn jump_search_match(&mut self, forward: bool) {
        self.transcript.jump_search_match(
            self.layout.transcript_body.width,
            self.layout.transcript_body.height,
            forward,
        );
    }

    pub(crate) fn refresh_input_derived_state(&mut self) {
        self.input_derived_refresh_at = Instant::now();
        self.refresh_exit_menu();
        self.sync_composer_suggestions();
        if let Route::SessionModelChooser(dialog) = &mut self.current_route {
            agena_tui::model_chooser::refresh(dialog, false);
        }
        if let Some(overlay) = &mut self.overlay {
            match overlay {
                Overlay::Choice(dialog) => {
                    // Ticks and unrelated key events must not re-apply the committed
                    // value after the user has moved the result selection.
                    agena_tui::choice::refresh(&mut dialog.presentation);
                }
                Overlay::PathBrowser(dialog) => {
                    Self::refresh_path_browser_overlay(&self.application, dialog);
                }
                _ => {}
            }
        }
    }

    pub(crate) fn try_stage_pasted_path(&mut self, pasted: &str) -> bool {
        let Some(path) = normalize_pasted_path(pasted) else {
            return false;
        };
        let resolved = self.resolve_workspace_path(path.as_path());
        if self
            .application
            .workspace_path_metadata(resolved.as_path())
            .is_none_or(|metadata| metadata.is_directory)
        {
            return false;
        }

        match self.stage_attachment_from_path(path.as_path()) {
            Ok(()) => true,
            Err(error) => {
                self.flash_warning(error);
                true
            }
        }
    }

    pub(crate) fn stage_attachment_from_path(&mut self, path: &Path) -> UiResult<()> {
        let resource = self.prepare_workspace_resource(path, false)?;
        self.stage_resource(path, resource)
    }

    /// Commits a browser choice as a server workspace path reference. Neither files nor
    /// directories are read, archived, or Base64-encoded into the message.
    pub(crate) fn stage_file_browser_attachment(
        &mut self,
        path: &Path,
        images_only: bool,
    ) -> UiResult<()> {
        let resource = self.prepare_workspace_resource(path, images_only)?;
        self.stage_resource(path, resource)
    }

    fn prepare_workspace_resource(
        &self,
        path: &Path,
        images_only: bool,
    ) -> UiResult<agena_domain::ResourceActivity> {
        let resolved = self.resolve_workspace_path(path);
        let metadata = self
            .application
            .workspace_path_metadata(resolved.as_path())
            .ok_or_else(|| {
                crate::UiFailure::message(self.i18n.text_args(
                    "composer-error-attachment-path",
                    &agena_tui::fl_args!("path" => resolved.display().to_string()),
                ))
            })?;
        let is_directory = metadata.is_directory;
        let kind = if is_directory {
            AttachmentKind::File
        } else {
            AttachmentKind::detect("", resolved.file_name().and_then(|name| name.to_str()))
        };
        // A selected directory remains a workspace path reference even from the
        // image browser; it is not image content and must not be read.
        if images_only && !is_directory && kind != AttachmentKind::Image {
            return Err(crate::UiFailure::message(ui_text::t(
                &self.i18n,
                "flash-attach-images-only",
            )));
        }
        let relative = resolved
            .strip_prefix(self.application.workspace_root())
            .map_err(|_| {
                crate::UiFailure::message(ui_text::t(
                    &self.i18n,
                    "composer-error-attachment-outside-workspace",
                ))
            })?;
        let name = resolved
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| relative.display().to_string());
        Ok(agena_domain::ResourceActivity {
            delivery: if !is_directory && !matches!(kind, AttachmentKind::File) {
                agena_domain::ResourceDelivery::ModelInput
            } else {
                agena_domain::ResourceDelivery::Reference
            },
            kind: if is_directory {
                agena_domain::ResourceKind::Directory
            } else {
                match kind {
                    AttachmentKind::Image => agena_domain::ResourceKind::Image,
                    AttachmentKind::Audio => agena_domain::ResourceKind::Audio,
                    AttachmentKind::Video => agena_domain::ResourceKind::Video,
                    AttachmentKind::Pdf => agena_domain::ResourceKind::Pdf,
                    AttachmentKind::File => agena_domain::ResourceKind::File,
                }
            },
            reference: agena_domain::ResourceReference::WorkspacePath {
                path: relative.to_string_lossy().replace('\\', "/"),
            },
            name,
            media_type: is_directory.then_some("inode/directory".to_owned()),
            size_bytes: (!is_directory).then_some(metadata.size.unwrap_or_default()),
            width: None,
            height: None,
            duration_ms: None,
            page_count: None,
        })
    }

    /// Reserve one in-flight media part. The reservation is an ordinary
    /// composer item whose payload already describes the resource it will
    /// become; only its `state` marks it as still preparing.
    pub(crate) fn reserve_pending_composer_media(
        &mut self,
        resource: agena_domain::ResourceActivity,
        recovery_text: Option<String>,
    ) -> String {
        let label = sanitize_editor_text(&format!(
            "[preparing: {}]",
            resource.name.chars().take(80).collect::<String>()
        ));
        let placeholder = self.make_unique_composer_placeholder(label);
        self.composer.insert_element(placeholder.as_str());
        self.composer_items.push(ComposerItem {
            activity: agena_domain::ComposerActivity {
                id: agena_domain::ActivityId::new(),
                payload: agena_domain::ActivityPayload::Resource(resource),
                provenance: Default::default(),
            },
            placeholder: placeholder.clone(),
            state: agena_api::part::PartExecutionStatusResource::InProgress,
            recovery_text,
        });
        placeholder
    }

    fn remove_pending_composer_media(
        &mut self,
        placeholder: &str,
    ) -> (Option<PendingComposerRemoval>, Option<String>) {
        let fallback = self
            .composer_items
            .iter()
            .position(|item| item.placeholder() == placeholder)
            .and_then(|index| self.composer_items.remove(index).recovery_text);
        let range = self
            .composer
            .draft_elements()
            .into_iter()
            .find(|range| self.composer.text().get(range.clone()) == Some(placeholder));
        if let Some(range) = range {
            let removal = PendingComposerRemoval {
                start: range.start,
                end: range.end,
                cursor: self.composer.cursor(),
            };
            self.composer.remove_range(range.start, range.end);
            (Some(removal), fallback)
        } else {
            (None, fallback)
        }
    }

    fn restore_cursor_after_pending_media(&mut self, removal: PendingComposerRemoval) {
        let inserted = self.composer.cursor().saturating_sub(removal.start);
        let position = if removal.cursor <= removal.start {
            removal.cursor
        } else if removal.cursor >= removal.end {
            removal.cursor - (removal.end - removal.start) + inserted
        } else {
            removal.start + inserted
        };
        self.composer.set_cursor(position);
    }

    pub(crate) fn stage_long_paste_text_file(&mut self, text: String) {
        if text.len() > 1024 * 1024 {
            self.flash_warning(ui_text::t(&self.i18n, "composer-error-paste-limit"));
            return;
        }
        if self.remaining_resource_attachment_slots() == 0 {
            self.composer.insert_str(&text);
            self.after_composer_text_mutated();
            self.flash_warning(ui_text::t(&self.i18n, "composer-notice-paste-as-text"));
            return;
        }
        let epoch = self.composer_media_epoch;
        let slot = self.current_draft_slot();
        let filename = format!("clipboard-paste-{}.txt", uuid::Uuid::new_v4().simple());
        let placeholder = self.reserve_pending_composer_media(
            agena_domain::ResourceActivity {
                delivery: agena_domain::ResourceDelivery::Reference,
                kind: agena_domain::ResourceKind::File,
                reference: agena_domain::ResourceReference::WorkspacePath {
                    path: filename.clone(),
                },
                name: filename.clone(),
                media_type: Some("text/plain; charset=utf-8".to_owned()),
                size_bytes: Some(text.len() as u64),
                width: None,
                height: None,
                duration_ms: None,
                page_count: None,
            },
            Some(text.clone()),
        );
        self.after_composer_text_mutated();
        self.dispatch_backend_operation(
            move |application| async move {
                application
                    .upload_session_attachment(
                        match slot {
                            DraftSlot::Session(id) => Some(id),
                            DraftSlot::NewSession => None,
                        },
                        &filename,
                        text.as_bytes(),
                        Some("text/plain; charset=utf-8"),
                    )
                    .await
            },
            move |app, result| {
                if app.composer_media_epoch != epoch || app.current_draft_slot() != slot {
                    return;
                }
                let (removal, fallback) = app.remove_pending_composer_media(&placeholder);
                let mut successful = removal.is_some();
                if let Some(removal) = removal {
                    match result {
                        Ok(uploaded) => {
                            if let Err(error) = app.stage_uploaded_attachment(uploaded, None) {
                                if let Some(text) = fallback {
                                    app.composer.insert_str(&text);
                                }
                                app.flash_warning(error);
                                successful = false;
                            }
                        }
                        Err(error) => {
                            if let Some(text) = fallback {
                                app.composer.insert_str(&text);
                            }
                            app.flash_error(error.to_string());
                            successful = false;
                        }
                    }
                    app.restore_cursor_after_pending_media(removal);
                    app.after_composer_text_mutated();
                }
                app.composer_media_finished(successful);
            },
        );
    }

    fn stage_resource(
        &mut self,
        path: &Path,
        resource: agena_domain::ResourceActivity,
    ) -> UiResult<()> {
        let resolved = self.resolve_workspace_path(path);
        let metadata = self
            .application
            .workspace_path_metadata(resolved.as_path())
            .ok_or_else(|| {
                crate::UiFailure::message(self.i18n.text_args(
                    "composer-error-attachment-unavailable",
                    &agena_tui::fl_args!("path" => resolved.display().to_string()),
                ))
            })?;
        self.stage_resource_with_metadata(
            resolved.as_path(),
            resource,
            metadata.is_directory,
            metadata.size.unwrap_or_default(),
            "workspace",
            resolved.display().to_string(),
        )
    }

    pub(crate) fn stage_skill_reference(
        &mut self,
        skill: &agena_api::skills::SkillSummary,
    ) -> UiResult<()> {
        let source = skill
            .source
            .as_ref()
            .filter(|source| skill.invocation.is_some() && source.kind == "plugin")
            .map_or_else(|| "agena.skills".to_owned(), |source| source.location.clone());
        self.stage_skill_activity(agena_domain::SkillReferenceActivity {
            name: skill.name.clone(),
            description: skill.description.clone(),
            content_hash: skill.revision.clone(),
            source,
            external_agent: None,
            skill_id: Some(skill.id.clone()),
            aliases: Vec::new(),
        })
    }

    pub(crate) fn stage_skill_activity(
        &mut self,
        skill: agena_domain::SkillReferenceActivity,
    ) -> UiResult<()> {
        let references = self
            .composer_items
            .iter()
            .filter(|item| {
                matches!(
                    item.payload(),
                    agena_domain::ActivityPayload::SkillReference(_)
                )
            })
            .count();
        if references >= MAX_SKILL_REFERENCES_PER_MESSAGE {
            return Err(crate::UiFailure::message(self.i18n.text_args(
                "flash-skill-count-limit",
                &agena_tui::fl_args!("count" => MAX_SKILL_REFERENCES_PER_MESSAGE as i64),
            )));
        }

        let name = skill.name.clone();
        let provenance = agena_domain::ActivityProvenance {
            source: Some(skill.source.clone()),
            content_hash: (!skill.content_hash.is_empty()).then(|| skill.content_hash.clone()),
            plugin_id: skill.external_agent.is_none().then(|| skill.source.clone()),
        };
        let payload = agena_domain::ActivityPayload::SkillReference(skill);
        let placeholder =
            crate::composer_state_impls::composer_activity_presentation(&payload, &self.i18n).0;
        let placeholder = self.make_unique_composer_placeholder(placeholder);
        self.composer.insert_element(placeholder.as_str());
        self.composer_items.push(ComposerItem {
            activity: agena_domain::ComposerActivity {
                id: agena_domain::ActivityId::new(),
                payload,
                provenance,
            },
            placeholder,
            state: agena_api::part::PartExecutionStatusResource::Completed,
            recovery_text: None,
        });
        self.after_composer_text_mutated();
        self.flash_success(
            self.i18n
                .text_args("flash-skill-attached", &agena_tui::fl_args!("name" => name)),
        );
        Ok(())
    }

    pub(crate) fn stage_uploaded_attachment(
        &mut self,
        uploaded: agena_api::resource::WorkspaceFileUploadResource,
        image_info: Option<&agena_tui_platform::clipboard::PastedImageInfo>,
    ) -> UiResult<()> {
        let mime = uploaded.mime.clone().unwrap_or_default();
        let kind = AttachmentKind::detect(mime.as_str(), Some(uploaded.name.as_str()));
        let display_name = uploaded.name.clone();
        let resource = agena_domain::ResourceActivity {
            delivery: agena_domain::ResourceDelivery::ModelInput,
            kind: match kind {
                AttachmentKind::Image => agena_domain::ResourceKind::Image,
                AttachmentKind::Audio => agena_domain::ResourceKind::Audio,
                AttachmentKind::Video => agena_domain::ResourceKind::Video,
                AttachmentKind::Pdf => agena_domain::ResourceKind::Pdf,
                AttachmentKind::File => agena_domain::ResourceKind::File,
            },
            reference: if uploaded
                .session_id
                .is_some_and(agena_domain::is_acp_session_id)
            {
                agena_domain::ResourceReference::Url {
                    url: uploaded.path.clone(),
                }
            } else {
                agena_domain::ResourceReference::WorkspacePath {
                    path: uploaded.path.clone(),
                }
            },
            name: uploaded.name,
            media_type: uploaded.mime,
            size_bytes: Some(uploaded.size_bytes),
            width: image_info.map(|info| info.width),
            height: image_info.map(|info| info.height),
            duration_ms: None,
            page_count: None,
        };
        let checksum = uploaded.sha256.clone();
        self.stage_resource_with_metadata(
            Path::new(display_name.as_str()),
            resource,
            false,
            uploaded.size_bytes,
            "clipboard",
            uploaded.path,
        )?;
        if let Some(item) = self.composer_items.last_mut() {
            item.activity.provenance.content_hash = checksum;
        }
        Ok(())
    }

    /// Number of media parts still being prepared. Derived from the items
    /// themselves so it can never drift from the composer document.
    pub(crate) fn pending_composer_media_count(&self) -> usize {
        self.composer_items
            .iter()
            .filter(|item| item.state != agena_api::part::PartExecutionStatusResource::Completed)
            .count()
    }

    pub(crate) fn remaining_resource_attachment_slots(&self) -> usize {
        let used = self
            .composer_items
            .iter()
            .filter(|item| matches!(item.payload(), agena_domain::ActivityPayload::Resource(_)))
            .count();
        MAX_RESOURCE_ATTACHMENTS_PER_MESSAGE.saturating_sub(used)
    }

    fn stage_resource_with_metadata(
        &mut self,
        display_path: &Path,
        resource: agena_domain::ResourceActivity,
        is_directory: bool,
        size_bytes: u64,
        provenance_source: &str,
        attached_path: String,
    ) -> UiResult<()> {
        let existing_bytes = self
            .composer_items
            .iter()
            .filter_map(|item| match &item.activity.payload {
                agena_domain::ActivityPayload::Resource(resource) => resource.size_bytes,
                _ => None,
            })
            .fold(0u64, u64::saturating_add);
        if size_bytes > MAX_CLIPBOARD_UPLOAD_BYTES
            || existing_bytes.saturating_add(size_bytes) > MAX_CLIPBOARD_UPLOAD_TOTAL_BYTES
        {
            return Err(crate::UiFailure::message(ui_text::t(
                &self.i18n,
                "composer-error-attachment-budget",
            )));
        }
        if self.remaining_resource_attachment_slots() == 0 {
            return Err(crate::UiFailure::message(self.i18n.text_args(
                "flash-attachment-count-limit",
                &agena_tui::fl_args!("count" => MAX_RESOURCE_ATTACHMENTS_PER_MESSAGE as i64),
            )));
        }
        let kind = match resource.kind {
            agena_domain::ResourceKind::Image => AttachmentKind::Image,
            agena_domain::ResourceKind::Audio => AttachmentKind::Audio,
            agena_domain::ResourceKind::Video => AttachmentKind::Video,
            agena_domain::ResourceKind::Pdf => AttachmentKind::Pdf,
            _ => AttachmentKind::File,
        };
        let placeholder = self.make_unique_composer_placeholder(attachment_placeholder_base(
            &self.i18n,
            display_path,
            kind,
            is_directory,
        ));

        self.composer.insert_element(placeholder.as_str());
        self.composer_items.push(ComposerItem {
            placeholder,
            state: agena_api::part::PartExecutionStatusResource::Completed,
            recovery_text: None,
            activity: agena_domain::ComposerActivity {
                id: agena_domain::ActivityId::new(),
                payload: agena_domain::ActivityPayload::Resource(resource),
                provenance: agena_domain::ActivityProvenance {
                    source: Some(provenance_source.to_owned()),
                    content_hash: None,
                    plugin_id: None,
                },
            },
        });
        self.flash_success(self.i18n.text_args(
            "flash-attached",
            &agena_tui::fl_args!("path" => attached_path),
        ));
        Ok(())
    }

    pub(crate) fn make_unique_composer_placeholder(&self, base: String) -> String {
        let mut existing = self
            .composer_items
            .iter()
            .map(|item| item.placeholder().to_string())
            .collect::<HashSet<_>>();
        existing.extend(self.composer.element_texts());
        unique_composer_placeholder_text(base.as_str(), &mut existing)
    }

    pub(crate) fn sync_composer_items_with_editor(&mut self) {
        let items = std::mem::take(&mut self.composer_items);
        self.composer_items =
            sync_composer_items_with_editor_texts(&self.composer.element_texts(), items);
    }

    pub(crate) fn current_draft_slot(&self) -> DraftSlot {
        self.transcript
            .session_id
            .map(DraftSlot::Session)
            .unwrap_or(DraftSlot::NewSession)
    }

    pub(crate) fn current_slot_has_in_flight_draft(&self) -> bool {
        if !self.composer.text().trim().is_empty() || !self.composer_items.is_empty() {
            return false;
        }

        match self.current_draft_slot() {
            DraftSlot::Session(session_id) => self.run_activity.has_operation(
                RunActivityTarget::Session(session_id),
                RunOperation::SubmitMessage,
            ),
            DraftSlot::NewSession => self
                .run_activity
                .has_operation(RunActivityTarget::NewSession, RunOperation::CreateSession),
        }
    }

    pub(crate) fn clear_composer_state(&mut self) {
        self.composer_media_epoch = self.composer_media_epoch.wrapping_add(1);
        self.session_composer.pending_submit = None;
        self.composer.clear();
        self.composer_items.clear();
        self.slash_command_suggestions = None;
        self.slash_command_suggestion_actions.clear();
        self.dismissed_slash_command_suggestions_for = None;
        self.file_mention_suggestions = None;
        self.file_mention_suggestion_actions.clear();
        self.dismissed_file_mention_suggestions_for = None;
        self.prompt_history_search = None;
        self.composer_item_selection.clear();
    }

    pub(crate) fn current_composer_draft(&mut self) -> ComposerDraft {
        self.sync_composer_items_with_editor();
        ComposerDraft {
            document: composer_document_from_editor(
                self.composer.text(),
                self.composer.draft_elements().as_slice(),
                self.composer_items.as_slice(),
            ),
        }
    }

    pub(crate) fn sync_current_draft_slot(&mut self) {
        self.draft_sync_last_at = Instant::now();
        if self.current_slot_has_in_flight_draft() {
            return;
        }
        let slot = self.current_draft_slot();
        let draft = self.current_composer_draft();
        self.set_draft_for_slot(slot, draft);
    }

    pub(crate) fn set_draft_for_slot(&mut self, slot: DraftSlot, draft: ComposerDraft) {
        if self.draft_store.set(slot, draft) {
            self.mark_draft_store_dirty();
        }
    }

    pub(crate) fn clear_draft_for_slot(&mut self, slot: DraftSlot) {
        if self.draft_store.clear(slot) {
            self.mark_draft_store_dirty();
        }
    }

    fn mark_draft_store_dirty(&mut self) {
        self.draft_store_dirty = true;
        self.draft_store_revision = self.draft_store_revision.wrapping_add(1);
        self.draft_persist_revision.store(
            self.draft_store_revision,
            std::sync::atomic::Ordering::Release,
        );
    }

    pub(crate) fn restore_draft_for_slot(&mut self, slot: DraftSlot) {
        self.composer_media_epoch = self.composer_media_epoch.wrapping_add(1);
        self.session_composer.pending_submit = None;
        if let DraftSlot::Session(session_id) = slot
            && self.run_activity.has_operation(
                RunActivityTarget::Session(session_id),
                RunOperation::SubmitMessage,
            )
        {
            return;
        }
        if let Some(draft) = self.draft_store.get(slot).cloned() {
            self.restore_composer_draft(draft);
        }
    }

    pub(crate) fn try_persist_draft_store(&mut self, force: bool) -> UiResult<()> {
        if !self.draft_store_dirty {
            return Ok(());
        }
        if !force
            && self.draft_store_last_persist_at.elapsed()
                < Duration::from_millis(DRAFT_PERSIST_INTERVAL_MS)
        {
            return Ok(());
        }

        if !force && tokio::runtime::Handle::try_current().is_ok() {
            if self.draft_persist_in_flight {
                return Ok(());
            }
            self.draft_persist_in_flight = true;
            self.draft_store_last_persist_at = Instant::now();
            let store = self.draft_store.clone();
            let path = self.draft_store_path.clone();
            let lock = self.draft_persist_lock.clone();
            let revision = self.draft_store_revision;
            let shared_revision = self.draft_persist_revision.clone();
            let tx = self.tx.clone();
            tokio::spawn(async move {
                let result = tokio::task::spawn_blocking(move || {
                    let _guard = lock
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if shared_revision.load(std::sync::atomic::Ordering::Acquire) != revision {
                        return Ok(false);
                    }
                    store.persist(&path).map(|()| true)
                })
                .await
                .map_err(crate::UiFailure::internal)
                .and_then(|result| result);
                let _ = tx
                    .send(crate::AppMessage::AsyncOperationCompleted(Box::new(
                        move |app| {
                            app.draft_persist_in_flight = false;
                            match result {
                                Ok(wrote) if wrote && app.draft_store_revision == revision => {
                                    app.draft_store_dirty = false;
                                    app.draft_store_reported_error = None;
                                }
                                Ok(_) => {} // Replaced by a newer revision.
                                Err(error) => app.report_draft_store_error(error),
                            }
                        },
                    )))
                    .await;
            });
            return Ok(());
        }

        // Submission and shutdown require a durable write before proceeding.
        // The lock ensures a prior periodic write cannot overwrite that state.
        let lock = self.draft_persist_lock.clone();
        let _guard = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.draft_store.persist(&self.draft_store_path)?;
        self.draft_store_dirty = false;
        self.draft_store_last_persist_at = Instant::now();
        self.draft_store_reported_error = None;
        Ok(())
    }

    pub(crate) fn persist_draft_store_with_feedback(&mut self, force: bool) {
        if let Err(error) = self.try_persist_draft_store(force) {
            self.report_draft_store_error(error);
        }
    }

    pub(crate) fn report_draft_store_error(&mut self, error: crate::UiFailure) {
        let message = error.to_string();
        let should_report = self.draft_store_reported_error.as_deref() != Some(message.as_str());
        self.draft_store_reported_error = Some(message.clone());
        if should_report {
            self.flash_error(message);
        }
    }

    pub(crate) fn record_prompt_history_from_draft(&mut self, draft: &ComposerDraft) {
        if draft.activities().next().is_some() {
            return;
        }
        let text = draft.text();
        let Some(text) = PromptHistory::normalized_text(text.as_str()) else {
            return;
        };
        self.reset_prompt_history_recall();
        if !self.prompt_history.push(text) {
            return;
        }
        self.prompt_history_dirty = true;
        self.prompt_history_revision = self.prompt_history_revision.wrapping_add(1);
        self.prompt_history_persist_revision.store(
            self.prompt_history_revision,
            std::sync::atomic::Ordering::Release,
        );
        self.persist_prompt_history_with_feedback();
    }

    /// The backend's turn acknowledgement must not block TUI input while an
    /// atomic prompt-history write performs fsync. Concurrent acknowledgements
    /// are ordered by revision, with a final durable flush on App shutdown.
    fn persist_prompt_history_with_feedback(&mut self) {
        if !self.prompt_history_dirty || self.prompt_history_persist_in_flight {
            return;
        }
        if tokio::runtime::Handle::try_current().is_err() {
            let lock = self.prompt_history_persist_lock.clone();
            let _guard = lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match self.prompt_history.persist(&self.prompt_history_path) {
                Ok(()) => {
                    self.prompt_history_dirty = false;
                    self.prompt_history_reported_error = None;
                }
                Err(error) => self.report_prompt_history_error(error),
            }
            return;
        }

        self.prompt_history_persist_in_flight = true;
        let history = self.prompt_history.clone();
        let path = self.prompt_history_path.clone();
        let lock = self.prompt_history_persist_lock.clone();
        let revision = self.prompt_history_revision;
        let shared_revision = self.prompt_history_persist_revision.clone();
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let result = tokio::task::spawn_blocking(move || {
                let _guard = lock
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if shared_revision.load(std::sync::atomic::Ordering::Acquire) != revision {
                    return Ok(false);
                }
                history.persist(&path).map(|()| true)
            })
            .await
            .map_err(crate::UiFailure::internal)
            .and_then(|result| result);
            let _ = tx
                .send(crate::AppMessage::AsyncOperationCompleted(Box::new(
                    move |app| {
                        app.prompt_history_persist_in_flight = false;
                        let retry_stale = match result {
                            Ok(wrote) => {
                                if wrote && app.prompt_history_revision == revision {
                                    app.prompt_history_dirty = false;
                                    app.prompt_history_reported_error = None;
                                }
                                true
                            }
                            Err(error) => {
                                app.report_prompt_history_error(error);
                                false // No unbounded retries on persistent disk errors.
                            }
                        };
                        if retry_stale && app.prompt_history_dirty {
                            app.persist_prompt_history_with_feedback();
                        }
                    },
                )))
                .await;
        });
    }

    pub(crate) fn report_prompt_history_error(&mut self, error: crate::UiFailure) {
        let message = error.to_string();
        let should_report = self.prompt_history_reported_error.as_deref() != Some(message.as_str());
        self.prompt_history_reported_error = Some(message.clone());
        if should_report {
            self.flash_error(message);
        }
    }

    pub(crate) fn reset_prompt_history_recall(&mut self) {
        self.prompt_history_search = None;
    }

    pub(crate) fn replace_composer_draft(&mut self, draft: ComposerDraft) {
        self.clear_composer_state();
        self.restore_composer_draft(draft);
    }

    pub(crate) fn take_composer_draft(&mut self) -> ComposerDraft {
        let draft = self.current_composer_draft();
        self.clear_composer_state();
        draft
    }

    pub(crate) fn restore_composer_draft(&mut self, draft: ComposerDraft) {
        if self.composer.text().trim().is_empty() && self.composer_items.is_empty() {
            let (text, elements, items) = rebuild_placeholders(draft.document, &self.i18n);
            self.composer.set_text(text);
            self.composer.set_elements(elements);
            self.composer_items = items;
            self.sync_composer_items_with_editor();
            self.sync_composer_suggestions();
        }
    }

    /// Keep both messages when a send fails after the user has begun another
    /// draft. Rebuild the editor without advancing the media epoch so an
    /// attachment currently being prepared for the newer draft still lands.
    pub(crate) fn restore_failed_composer_draft(&mut self, failed: ComposerDraft) {
        self.sync_composer_items_with_editor();
        // Preserve in-flight placeholders here. The normal draft projection
        // substitutes fallback text, which would remove their editor anchors.
        let current = ComposerDraft {
            document: composer_document_from_editor(
                self.composer.text(),
                self.composer.draft_elements().as_slice(),
                self.composer_items.as_slice(),
            ),
        };
        if current.is_empty() {
            self.restore_composer_draft(failed);
            return;
        }
        let mut document = failed.document;
        document.0.push(agena_domain::ComposerNode::Text {
            text: "\n\n".to_owned(),
        });
        document.0.extend(current.document.0);
        let (text, mut elements, items) = rebuild_placeholders(document, &self.i18n);
        for pending in self
            .composer_items
            .iter()
            .filter(|item| !item.is_completed())
        {
            if let Some(range) = find_placeholder_occurrence(&text, &pending.placeholder, &elements)
            {
                elements.push(range);
            }
        }
        self.composer.set_text(text);
        self.composer.set_elements(elements);
        self.composer_items = items;
        self.sync_composer_suggestions();
    }

    pub(crate) fn apply_external_editor_text(&mut self, text: String) {
        let mut occupied = Vec::new();
        let mut retained = Vec::new();
        for item in std::mem::take(&mut self.composer_items) {
            if let Some(range) =
                find_placeholder_occurrence(text.as_str(), item.placeholder(), &occupied)
            {
                occupied.push(range.clone());
                retained.push((range, item));
            }
        }

        retained.sort_by_key(|(range, _)| range.start);
        let ranges = retained
            .iter()
            .map(|(range, _)| range.clone())
            .collect::<Vec<_>>();
        let kept = retained
            .into_iter()
            .map(|(_, item)| item)
            .collect::<Vec<_>>();

        self.composer.set_text(text);
        self.composer.set_elements(ranges);
        self.composer_items = kept;
        self.sync_composer_suggestions();
    }

    pub(crate) fn build_submission_document(
        &self,
        draft: &ComposerDraft,
    ) -> UiResult<agena_domain::ComposerDocument> {
        if draft.document.is_empty() {
            return Err(crate::UiFailure::message(ui_text::t(
                &self.i18n,
                "composer-error-empty-message",
            )));
        }
        Ok(draft.document.clone())
    }

    pub(crate) fn run_ui_action(
        &mut self,
        action: UiAction,
        terminal: &mut TerminalRuntime,
    ) -> Result<()> {
        match action {
            UiAction::CopyText { text, success } => {
                let context = terminal.context().clone();
                self.copy_text_without_blocking(text, success, context);
                Ok(())
            }
            UiAction::WriteClipboard { sequence, success } => {
                match terminal.write_protocol(&sequence) {
                    Ok(()) => self.flash_clipboard_copy_success(
                        agena_tui_platform::clipboard::ClipboardCopyMethod::Osc52,
                        success,
                    ),
                    Err(error) => self.flash_error(self.i18n.text_args(
                        "flash-clipboard-copy-failed",
                        &agena_tui::fl_args!("error" => error.to_string()),
                    )),
                }
                Ok(())
            }
            UiAction::PasteClipboard => {
                self.paste_without_blocking(terminal.context().clone());
                Ok(())
            }
            UiAction::PreparedClipboardPaste {
                snapshot,
                epoch,
                slot,
            } => {
                if self.accepts_clipboard_read(epoch, slot) {
                    self.paste_from_clipboard(terminal, snapshot)
                } else {
                    Ok(())
                }
            }
            UiAction::EditComposerExternally => self.edit_composer_externally(terminal),
            UiAction::ExportTranscript { path } => {
                self.request_transcript_export(path.as_deref());
                Ok(())
            }
            UiAction::PreparedTranscript {
                session_id,
                file,
                destination,
            } => self.open_prepared_transcript(terminal, session_id, file, destination),
            UiAction::OpenPath { path } => self.open_path_in_editor(terminal, path.as_path()),
            UiAction::PageTranscript => {
                self.request_transcript_pager();
                Ok(())
            }
        }
    }

    fn paste_from_clipboard(
        &mut self,
        terminal: &mut TerminalRuntime,
        mut snapshot: crate::app_clipboard::ClipboardSnapshot,
    ) -> Result<()> {
        let context = terminal.context().clone();
        let available_slots = self.remaining_resource_attachment_slots();
        let mut failures = Vec::new();

        if let Some(files) = snapshot.files.take() {
            match files {
                Ok(paths) => {
                    let mut candidates = paths
                        .into_iter()
                        .map(|path| ClipboardUploadCandidate {
                            path,
                            temporary: false,
                            image_info: None,
                            placeholder: String::new(),
                        })
                        .collect::<Vec<_>>();
                    if !candidates.is_empty() {
                        if available_slots == 0 {
                            self.flash_warning(self.i18n.text_args(
                                "flash-attachment-count-limit",
                                &agena_tui::fl_args!("count" => MAX_RESOURCE_ATTACHMENTS_PER_MESSAGE as i64),
                            ));
                            return Ok(());
                        }
                        if candidates.len() > available_slots {
                            candidates.truncate(available_slots);
                            self.flash_warning(self.i18n.text_args(
                                "flash-clipboard-attachments-truncated",
                                &agena_tui::fl_args!("count" => available_slots as i64),
                            ));
                        }
                        self.dispatch_clipboard_uploads(candidates, None);
                        return Ok(());
                    }
                }
                Err(error) => failures.push(self.i18n.text_args(
                    "composer-clipboard-files",
                    &agena_tui::fl_args!("error" => error.to_string()),
                )),
            }
        }

        let acquisition = match snapshot.image.take() {
            Some(Ok(acquisition)) => Ok(acquisition),
            native => {
                if let Some(Err(error)) = native {
                    failures.push(error);
                }
                acquire_terminal_clipboard_image(&context, terminal)?
            }
        };
        match acquisition {
            Ok(acquisition) => {
                if available_slots == 0 {
                    crate::app_clipboard::ClipboardSnapshot::discard_image(acquisition);
                    self.flash_warning(self.i18n.text_args(
                        "flash-attachment-count-limit",
                        &agena_tui::fl_args!("count" => MAX_RESOURCE_ATTACHMENTS_PER_MESSAGE as i64),
                    ));
                    return Ok(());
                }
                let candidates = acquisition
                    .items
                    .into_iter()
                    .take(available_slots)
                    .map(|item| ClipboardUploadCandidate {
                        path: item.path,
                        temporary: item.temporary,
                        image_info: item.image_info,
                        placeholder: String::new(),
                    })
                    .collect::<Vec<_>>();
                if !candidates.is_empty() {
                    if let Some(Ok(text)) = snapshot.text.as_ref()
                        && !text.is_empty()
                        && text.len() <= 1024 * 1024
                    {
                        self.composer.insert_str(text);
                        self.after_composer_text_mutated();
                    }
                    self.dispatch_clipboard_uploads(candidates, acquisition.cleanup_root);
                    return Ok(());
                }
            }
            Err(error) => failures.push(self.i18n.text_args(
                "composer-clipboard-image",
                &agena_tui::fl_args!("error" => error.to_string()),
            )),
        }

        match snapshot
            .text
            .take()
            .unwrap_or_else(|| Err("native clipboard text is unavailable".into()))
        {
            Ok(text) if !text.is_empty() => {
                self.handle_paste(text);
                return Ok(());
            }
            Ok(_) => failures.push(ui_text::t(&self.i18n, "composer-clipboard-text-empty")),
            Err(error) => failures.push(self.i18n.text_args(
                "composer-clipboard-text",
                &agena_tui::fl_args!("error" => error.to_string()),
            )),
        }

        self.flash_warning(self.i18n.text_args(
            "flash-clipboard-paste-failed",
            &agena_tui::fl_args!("error" => failures.join("; ")),
        ));
        Ok(())
    }

    fn dispatch_clipboard_uploads(
        &mut self,
        mut candidates: Vec<ClipboardUploadCandidate>,
        cleanup_root: Option<PathBuf>,
    ) {
        for candidate in &mut candidates {
            let name = candidate
                .path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("file");
            let kind = AttachmentKind::detect(
                "",
                candidate.path.file_name().and_then(|name| name.to_str()),
            );
            candidate.placeholder = self.reserve_pending_composer_media(
                agena_domain::ResourceActivity {
                    delivery: if kind == AttachmentKind::File {
                        agena_domain::ResourceDelivery::Reference
                    } else {
                        agena_domain::ResourceDelivery::ModelInput
                    },
                    kind: match kind {
                        AttachmentKind::Image => agena_domain::ResourceKind::Image,
                        AttachmentKind::Audio => agena_domain::ResourceKind::Audio,
                        AttachmentKind::Video => agena_domain::ResourceKind::Video,
                        AttachmentKind::Pdf => agena_domain::ResourceKind::Pdf,
                        AttachmentKind::File => agena_domain::ResourceKind::File,
                    },
                    reference: agena_domain::ResourceReference::WorkspacePath {
                        path: name.to_owned(),
                    },
                    name: name.to_owned(),
                    media_type: None,
                    size_bytes: None,
                    width: candidate.image_info.as_ref().map(|info| info.width),
                    height: candidate.image_info.as_ref().map(|info| info.height),
                    duration_ms: None,
                    page_count: None,
                },
                None,
            );
        }
        self.after_composer_text_mutated();
        let placeholders = candidates
            .iter()
            .map(|candidate| candidate.placeholder.clone())
            .collect::<Vec<_>>();
        let cleanup_files = candidates
            .iter()
            .filter(|candidate| candidate.temporary)
            .map(|candidate| candidate.path.clone())
            .collect::<Vec<_>>();
        let epoch = self.composer_media_epoch;
        let slot = self.current_draft_slot();
        let remaining_bytes = 40_u64 * 1024 * 1024
            - self
                .composer_items
                .iter()
                .filter_map(|item| match &item.activity.payload {
                    agena_domain::ActivityPayload::Resource(resource) => resource.size_bytes,
                    _ => None,
                })
                .sum::<u64>()
                .min(40 * 1024 * 1024);
        let i18n = self.i18n.clone();
        self.dispatch_backend_operation(
            move |application| async move {
                let _cleanup=ClipboardUploadCleanup {files:cleanup_files,root:cleanup_root};
                let mut batch = ClipboardUploadBatch::default();
                let mut accepted_bytes = 0u64;
                for candidate in candidates {
                    let upload = async {
                        let metadata = tokio::fs::metadata(candidate.path.as_path()).await?;
                        if !metadata.is_file() {
                            anyhow::bail!(i18n.text_args(
                                "composer-error-clipboard-attachment-not-file",
                                &agena_tui::fl_args!(
                                    "path" => candidate.path.display().to_string()
                                ),
                            ));
                        }
                        if metadata.len() > MAX_CLIPBOARD_UPLOAD_BYTES {
                            anyhow::bail!(i18n.text_args(
                                "composer-error-clipboard-attachment-too-large",
                                &agena_tui::fl_args!(
                                    "path" => candidate.path.display().to_string()
                                ),
                            ));
                        }
                        if accepted_bytes.saturating_add(metadata.len())
                            > remaining_bytes
                        {
                            anyhow::bail!(ui_text::t(
                                &i18n,
                                "composer-error-clipboard-attachments-budget",
                            ));
                        }
                        use tokio::io::AsyncReadExt as _;
                        let file=tokio::fs::File::open(candidate.path.as_path()).await?;
                        let mut bytes=Vec::new();
                        file.take(MAX_CLIPBOARD_UPLOAD_BYTES+1).read_to_end(&mut bytes).await?;
                        if bytes.len() as u64>MAX_CLIPBOARD_UPLOAD_BYTES || accepted_bytes.saturating_add(bytes.len() as u64)>remaining_bytes {anyhow::bail!(ui_text::t(&i18n, "composer-error-clipboard-file-changed"));}
                        if bytes.is_empty() {
                            anyhow::bail!(i18n.text_args(
                                "composer-error-clipboard-attachment-empty",
                                &agena_tui::fl_args!(
                                    "path" => candidate.path.display().to_string()
                                ),
                            ));
                        }
                        let filename = candidate
                            .path
                            .file_name()
                            .and_then(|name| name.to_str())
                            .map(str::to_owned)
                            .ok_or_else(|| {
                                anyhow::anyhow!(i18n.text_args(
                                    "composer-error-clipboard-attachment-filename",
                                    &agena_tui::fl_args!(
                                        "path" => candidate.path.display().to_string()
                                    ),
                                ))
                            })?;
                        let mime = mime_guess::from_path(candidate.path.as_path())
                            .first_raw()
                            .map(str::to_owned);
                        application
                            .upload_session_attachment(
                                match slot { DraftSlot::Session(id) => Some(id), DraftSlot::NewSession => None },
                                filename.as_str(),
                                bytes.as_slice(),
                                mime.as_deref(),
                            )
                            .await
                    }
                    .await;
                    match upload {
                        Ok(resource) => {
                            accepted_bytes = accepted_bytes.saturating_add(resource.size_bytes);
                            batch.uploaded.push(UploadedClipboardAttachment {
                                resource,
                                image_info: candidate.image_info,
                                placeholder: candidate.placeholder,
                            });
                        }
                        Err(error) => {
                            batch
                                .failures
                                .push((candidate.placeholder, format!("{}: {}", candidate.path.display(), error)))
                        }
                    }
                }

                Ok::<_, anyhow::Error>(batch)
            },
            move |app, result| {
                if app.composer_media_epoch!=epoch || app.current_draft_slot()!=slot { return; }
                let mut successful = true;
                match result {
                Ok(mut batch) => {
                    let mut staged = 0usize;
                    for attachment in batch.uploaded {
                        let (removal, _) = app.remove_pending_composer_media(&attachment.placeholder);
                        let Some(removal) = removal else { successful = false; continue; };
                        let staged_result = app.stage_uploaded_attachment(
                            attachment.resource,
                            attachment.image_info.as_ref(),
                        );
                        app.restore_cursor_after_pending_media(removal);
                        match staged_result {
                            Ok(()) => staged += 1,
                            Err(error) => batch.failures.push((String::new(), error.to_string())),
                        }
                    }
                    for (placeholder, _) in &batch.failures {
                        if !placeholder.is_empty() {
                            let (removal, _) = app.remove_pending_composer_media(placeholder);
                            if let Some(removal) = removal { app.restore_cursor_after_pending_media(removal); }
                        }
                    }
                    if staged > 0 || !batch.failures.is_empty() { app.after_composer_text_mutated(); }
                    if !batch.failures.is_empty() {
                        successful = false;
                        app.flash_warning(app.i18n.text_args(
                            "flash-clipboard-paste-failed",
                            &agena_tui::fl_args!("error" => batch.failures.into_iter().map(|(_, message)| message).collect::<Vec<_>>().join("; ")),
                        ));
                    }
                }
                Err(error) => {
                    successful = false;
                    for placeholder in &placeholders {
                        let (removal, _) = app.remove_pending_composer_media(placeholder);
                        if let Some(removal) = removal { app.restore_cursor_after_pending_media(removal); }
                    }
                    app.after_composer_text_mutated();
                    app.flash_error(app.i18n.text_args(
                        "flash-clipboard-paste-failed",
                        &agena_tui::fl_args!("error" => error.to_string()),
                    ));
                }
                }
                app.composer_media_finished(successful);
            },
        );
    }

    pub(crate) fn edit_composer_externally(
        &mut self,
        terminal: &mut TerminalRuntime,
    ) -> Result<()> {
        let result = terminal.with_suspended(SuspendReason::ExternalEditor, || {
            edit_text(self.composer.text())
        })?;
        match result {
            Ok(text) => {
                self.apply_external_editor_text(text);
                self.focus = Focus::Composer;
                self.flash_success(ui_text::t(&self.i18n, "flash-composer-updated"));
            }
            Err(error) => self.flash_error(self.i18n.text_args(
                "flash-external-editor-failed",
                &agena_tui::fl_args!("error" => error.to_string()),
            )),
        }
        Ok(())
    }

    pub(crate) fn open_path_in_editor(
        &mut self,
        terminal: &mut TerminalRuntime,
        path: &Path,
    ) -> Result<()> {
        let result = terminal.with_suspended(SuspendReason::OpenPath, || open_path(path))?;
        if let Err(error) = result {
            self.flash_error(self.i18n.text_args(
                "flash-external-editor-failed",
                &agena_tui::fl_args!("error" => error.to_string()),
            ));
        }
        Ok(())
    }
}

/// Keep only the composer items whose placeholder still exists as an editor
/// element. Items whose placeholder was deleted or edited away are removed so
/// their activity cannot leak a stale reference into the submitted document;
/// the placeholder then degrades to ordinary body text, which is the
/// user-visible signal that the attachment was removed.
pub(crate) fn sync_composer_items_with_editor_texts(
    element_texts: &[String],
    items: Vec<ComposerItem>,
) -> Vec<ComposerItem> {
    let mut by_placeholder = items
        .into_iter()
        .map(|item| (item.placeholder().to_string(), item))
        .collect::<BTreeMap<_, _>>();

    let mut synced = Vec::new();
    for placeholder in element_texts {
        if let Some(item) = by_placeholder.remove(placeholder.as_str()) {
            synced.push(item);
        }
    }

    synced
}

/// Capture the composer document from the editor projection. Completed items
/// contribute their activity payload; items still preparing contribute only
/// their recovery text, so a draft never persists a provisional part.
pub(crate) fn composer_document_from_editor(
    text: &str,
    element_ranges: &[std::ops::Range<usize>],
    items: &[ComposerItem],
) -> agena_domain::ComposerDocument {
    let mut nodes = Vec::new();
    let mut cursor = 0usize;
    for range in element_ranges {
        let start = range.start.min(text.len());
        let end = range.end.min(text.len());
        if start < cursor
            || end <= start
            || !text.is_char_boundary(start)
            || !text.is_char_boundary(end)
        {
            continue;
        }
        if cursor < start {
            nodes.push(agena_domain::ComposerNode::Text {
                text: text[cursor..start].to_owned(),
            });
        }
        let placeholder = &text[start..end];
        if let Some(item) = items.iter().find(|item| item.placeholder() == placeholder) {
            if item.is_completed() {
                nodes.push(agena_domain::ComposerNode::activity(item.activity.clone()));
            } else if let Some(recovery) = &item.recovery_text {
                nodes.push(agena_domain::ComposerNode::Text {
                    text: recovery.clone(),
                });
            }
        } else {
            nodes.push(agena_domain::ComposerNode::Text {
                text: placeholder.to_owned(),
            });
        }
        cursor = end;
    }
    if cursor < text.len() {
        nodes.push(agena_domain::ComposerNode::Text {
            text: text[cursor..].to_owned(),
        });
    }
    agena_domain::ComposerDocument(nodes)
}

/// Rebuild the editor projection (text, element ranges, composer items) from a
/// saved draft document. Placeholders are regenerated from activity payloads,
/// so identical activities (e.g. the same large block pasted twice) must be
/// disambiguated here — otherwise `sync_composer_items_with_editor` would match
/// both elements to one item and the second placeholder would degrade into
/// literal body text on send.
pub(crate) fn rebuild_placeholders(
    document: agena_domain::ComposerDocument,
    i18n: &I18n,
) -> (String, Vec<std::ops::Range<usize>>, Vec<ComposerItem>) {
    let mut text = String::new();
    let mut items = Vec::new();
    let mut elements = Vec::new();
    let mut used = std::collections::HashSet::new();
    for node in document.0 {
        match node {
            agena_domain::ComposerNode::Text { text: value } => text.push_str(&value),
            agena_domain::ComposerNode::Activity { activity } => {
                let base_placeholder = crate::composer_state_impls::composer_activity_presentation(
                    &activity.payload,
                    i18n,
                )
                .0;
                let placeholder = unique_composer_placeholder_text(&base_placeholder, &mut used);
                let start = text.len();
                text.push_str(&placeholder);
                elements.push(start..text.len());
                items.push(ComposerItem {
                    activity: *activity,
                    placeholder,
                    state: agena_api::part::PartExecutionStatusResource::Completed,
                    recovery_text: None,
                });
            }
        }
    }
    (text, elements, items)
}

/// Pick `base` unless it is already taken, then `stem #2]`, `stem #3]`, …
/// matching `make_unique_composer_placeholder`'s suffix scheme.
///
/// The base is sanitized exactly like the editor sanitizes inserted text
/// (`sanitize_editor_text` strips ANSI escapes, control characters, tabs and
/// Unicode bidi isolation marks). i18n placeholders such as the zh-CN
/// `attachment-placeholder` wrap their interpolated variables in U+2068/U+2069
/// isolation marks, so without this step the stored item placeholder would
/// never equal the editor element text and `sync_composer_items_with_editor`
/// would drop the attachment, leaking the literal placeholder into the body.
fn unique_composer_placeholder_text(
    base: &str,
    used: &mut std::collections::HashSet<String>,
) -> String {
    let base = sanitize_editor_text(base);
    if used.insert(base.clone()) {
        return base;
    }
    let stem = base.strip_suffix(']').unwrap_or(&base);
    for index in 2.. {
        let candidate = if base.ends_with(']') {
            format!("{stem} #{index}]")
        } else {
            format!("{stem} #{index}")
        };
        if used.insert(candidate.clone()) {
            return candidate;
        }
    }
    unreachable!("at least one numbered suffix is always available")
}

use crate::Result;
use crate::{
    App, AttachmentKind, BTreeMap, ComposerDraft, ComposerItem, DRAFT_PERSIST_INTERVAL_MS,
    DraftSlot, Duration, HashSet, I18n, Instant, Overlay, Path, PathBuf, PromptHistory, Route,
    RunActivityTarget, RunOperation, TerminalRuntime, UiAction, UiResult,
    attachment_placeholder_base, edit_text, find_placeholder_occurrence, normalize_pasted_path,
    open_path, ui_text,
};
use agena_tui::main_focus::Focus;
use agena_tui::terminal_lifecycle::SuspendReason;
use agena_tui_components::sanitize_editor_text;
use agena_tui_platform::{
    attachment_source::acquire_terminal_clipboard_image, clipboard::PastedImageInfo,
};

struct ClipboardUploadCleanup {
    files: Vec<PathBuf>,
    root: Option<PathBuf>,
}
impl Drop for ClipboardUploadCleanup {
    fn drop(&mut self) {
        for path in &self.files {
            if let Err(error) = std::fs::remove_file(path)
                && error.kind() != std::io::ErrorKind::NotFound
            {
                tracing::warn!(%error,"clipboard temporary file cleanup failed");
            }
        }
        if let Some(root) = &self.root
            && let Err(error) = std::fs::remove_dir_all(root)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(%error,"clipboard temporary directory cleanup failed");
        }
    }
}
