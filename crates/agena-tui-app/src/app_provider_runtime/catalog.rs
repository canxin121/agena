impl App {
    pub(crate) fn open_provider_list(&mut self, query: &str) {
        let dialog = self.build_provider_list_overlay(query, true);
        self.current_route = Route::SelectionPicker(dialog);
        self.request_providers(ProviderPickerPurpose::Configure);
    }

    pub(crate) fn build_provider_list_overlay(
        &self,
        query: &str,
        loading: bool,
    ) -> SelectionPickerOverlay {
        let rows = if loading {
            Vec::new()
        } else {
            let mut rows = vec![provider_list_create_item(&self.i18n)];
            rows.extend(
                self.application
                    .provider_summaries()
                    .into_iter()
                    .map(|provider| {
                        let label = provider.provider_id.clone();
                        let detail = i18n_provider_list_detail(&self.i18n, &provider);
                        (
                            agena_tui::selection_picker::SelectionPickerItem::new(
                                format!("provider:{}", provider.provider_id),
                                label.clone(),
                                detail.clone(),
                                format!("{label} {detail}"),
                            ),
                            SelectionPickerCommand::Provider {
                                provider_id: provider.provider_id,
                            },
                        )
                    }),
            );
            rows
        };
        let mut dialog = self.build_selection_picker_overlay(
            ui_text::t(&self.i18n, "overlay-provider-list-title"),
            ui_text::t(&self.i18n, "overlay-provider-list-prompt"),
            ui_text::t(&self.i18n, "overlay-provider-list-footer"),
            ui_text::t(
                &self.i18n,
                if loading {
                    "overlay-picker-loading"
                } else {
                    "overlay-picker-empty"
                },
            ),
            query.trim().to_string(),
            SelectionPickerQuery::Providers(ProviderPickerPurpose::Configure),
            loading,
        );
        dialog.actions = rows
            .iter()
            .map(|(item, action)| (item.key.clone(), action.clone()))
            .collect();
        dialog
            .presentation
            .replace_items(rows.into_iter().map(|(item, _)| item).collect());
        dialog
    }

    pub(crate) fn open_session_model_chooser(&mut self) {
        if let Some((session_id, agent, _)) = self.external_agent_commands() {
            self.request_external_agent_options(session_id, agent, None);
            return;
        }
        self.open_model_chooser(SessionModelChooserPurpose::RuntimeOverride);
    }

    pub(crate) fn open_global_default_model_chooser(&mut self) {
        self.open_model_chooser(SessionModelChooserPurpose::GlobalDefault);
    }

    pub(crate) fn open_workspace_default_model_chooser(&mut self) {
        self.open_model_chooser(SessionModelChooserPurpose::WorkspaceDefault);
    }

    pub(crate) fn open_auxiliary_model_chooser(&mut self, workspace: bool) {
        self.open_model_chooser(if workspace {
            SessionModelChooserPurpose::WorkspaceAuxiliary
        } else {
            SessionModelChooserPurpose::Auxiliary
        });
    }

    pub(crate) fn open_permission_approval_model_chooser(&mut self) {
        self.open_model_chooser(SessionModelChooserPurpose::PermissionApproval);
    }

    pub(crate) fn open_workspace_permission_approval_model_chooser(&mut self) {
        self.open_model_chooser(SessionModelChooserPurpose::WorkspacePermissionApproval);
    }

    fn open_model_chooser(&mut self, purpose: SessionModelChooserPurpose) {
        self.open_model_chooser_with_source(purpose, false);
    }

    pub(crate) fn open_model_chooser_with_source(
        &mut self,
        purpose: SessionModelChooserPurpose,
        explicit_local: bool,
    ) {
        // The runtime override (`/model`) must work without an open session:
        // with no session it edits the run-options model stack used by the
        // next created session. When a session exists, keep the busy guard so
        // a running session cannot be re-targeted mid-flight.
        if purpose == SessionModelChooserPurpose::RuntimeOverride
            && let Some(session_id) = self.transcript.session_id
            && self.session_is_busy(session_id)
        {
            self.flash_warning(ui_text::t(&self.i18n, "flash-session-busy"));
            return;
        }
        let mut dialog = self.build_session_model_chooser_overlay(purpose);
        dialog.meta.explicit_local = explicit_local;
        dialog.meta.editable = self.settings_model_editable(purpose, explicit_local);
        if explicit_local {
            dialog.prompt = format!(
                "{}\n{}",
                ui_text::t(&self.i18n, "overlay-session-model-prompt"),
                self.settings_model_source_prompt(purpose, true)
            );
        }
        if !dialog.meta.editable {
            let session = purpose == SessionModelChooserPurpose::RuntimeOverride;
            dialog.prompt.push_str(&format!(
                "\n{}",
                crate::settings_inherited_locked_message(&self.i18n, session)
            ));
        }
        dialog.set_loading(false);
        dialog.empty_message = ui_text::t(&self.i18n, "overlay-picker-empty");
        match self.session_model_chooser_items() {
            Ok(mut items) => {
                let current_model = match purpose {
                    SessionModelChooserPurpose::RuntimeOverride => self.current_session_model_ref(),
                    SessionModelChooserPurpose::GlobalDefault => {
                        self.current_global_default_model_ref()
                    }
                    SessionModelChooserPurpose::WorkspaceDefault => {
                        self.current_workspace_default_model_ref()
                    }
                    SessionModelChooserPurpose::Auxiliary => {
                        self.current_auxiliary_model_ref(false)
                    }
                    SessionModelChooserPurpose::WorkspaceAuxiliary => {
                        self.current_auxiliary_model_ref(true)
                    }
                    SessionModelChooserPurpose::PermissionApproval => {
                        self.current_permission_approval_model_ref()
                    }
                    SessionModelChooserPurpose::WorkspacePermissionApproval => {
                        self.current_workspace_permission_approval_model_ref()
                    }
                };
                mark_current_session_model_choice(&self.i18n, &mut items, current_model.as_ref());
                for item in &mut items {
                    item.disabled = !dialog.meta.editable;
                }
                dialog.replace_items(items);
                agena_tui::model_chooser::refresh(&mut dialog, true);
            }
            Err(error) => self.flash_error(error),
        }
        self.current_route = Route::SessionModelChooser(dialog);
    }

    pub(crate) fn open_provider_studio(&mut self, initial_provider: Option<&str>) {
        let providers = self.application.provider_summaries();
        let provider_rows = provider_studio_provider_rows(&self.i18n, providers.as_slice());
        let selected_provider = initial_provider
            .and_then(|provider_id| {
                provider_rows
                    .iter()
                    .position(|row| row.provider_id.as_deref() == Some(provider_id.trim()))
            })
            .unwrap_or(0);
        let draft_prefill = initial_provider
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .filter(|provider_id| {
                !providers
                    .iter()
                    .any(|provider| provider.provider_id == *provider_id)
            })
            .map(str::to_owned);
        let mut overlay = ProviderStudioOverlay {
            title: ui_text::t(&self.i18n, "overlay-provider-studio-title"),
            footer: ui_text::t(&self.i18n, "overlay-provider-studio-footer"),
            show_provider_list: false,
            providers: SelectableListState::new(provider_rows, selected_provider),
            selection: DashboardSelectionState::new(
                [
                    ProviderStudioFocus::Fields,
                    ProviderStudioFocus::Adapters,
                    ProviderStudioFocus::Models,
                ],
                ProviderStudioFocus::Fields,
                0,
                0,
                0,
            ),
            draft: self
                .application
                .provider_config_draft(None)
                .unwrap_or_else(|_| ProviderConfigDraft::new_empty()),
            adapter_models: Vec::new(),
            catalog_matches: BTreeMap::new(),
            catalog_selections: BTreeMap::new(),
            catalog_match_generation: 0,
            catalog_matches_loading: false,
            catalog_match_error: None,
            configured_adapter_ids: BTreeSet::new(),
            adapter_candidate_ids: Vec::new(),
            selected_adapter_ids: BTreeSet::new(),
            selected_model_keys: BTreeSet::new(),
            listing_adapter_models: false,
            save_request: None,
            pending_adapter_models_key: None,
            pending_auth_key: None,
            next_auth_poll_at: None,
            detail_page: None,
            model_page: None,
            editor: None,
        };
        let selected_id = overlay
            .providers
            .selected_item()
            .and_then(|row| row.provider_id.clone());
        self.load_provider_studio_draft(&mut overlay, selected_id.as_deref(), draft_prefill);
        self.current_route = Route::ProviderStudio(Box::new(overlay));
    }

    pub(crate) fn load_provider_studio_draft(
        &mut self,
        dialog: &mut ProviderStudioOverlay,
        provider_id: Option<&str>,
        prefill_new_id: Option<String>,
    ) {
        match self.application.provider_config_draft(provider_id) {
            Ok(mut draft) => {
                if provider_id.is_none()
                    && let Some(prefill) = prefill_new_id
                {
                    draft.provider_id = prefill;
                    draft.normalize_shape();
                }
                dialog.draft = draft;
                dialog.selection.set_top_selected(0);
                dialog.adapter_models =
                    crate::app_backend::provider_mappings::configured_provider_adapter_models(
                        &self.application,
                        provider_id,
                    );
                dialog.catalog_matches.clear();
                dialog.catalog_selections.clear();
                dialog.catalog_matches_loading = false;
                dialog.catalog_match_error = None;
                let configured_adapters = provider_id
                    .and_then(|id| {
                        self.application
                            .provider_summaries()
                            .into_iter()
                            .find(|provider| provider.provider_id == id)
                    })
                    .map(|provider| provider.adapters)
                    .unwrap_or_default();
                let configured_adapter_ids = configured_adapters
                    .iter()
                    .map(|adapter| adapter.adapter_id.clone())
                    .collect::<BTreeSet<_>>();
                let enabled_adapter_ids = configured_adapters
                    .into_iter()
                    .filter(|adapter| adapter.enabled)
                    .map(|adapter| adapter.adapter_id)
                    .collect::<BTreeSet<_>>();
                dialog.configured_adapter_ids = configured_adapter_ids.clone();
                dialog.selection.set_left_selected(0);
                dialog.selection.set_right_selected(0);
                dialog.pending_adapter_models_key = None;
                dialog.pending_auth_key = None;
                dialog.detail_page = None;
                dialog.model_page = None;
                dialog.listing_adapter_models = false;
                dialog.selected_adapter_ids = enabled_adapter_ids;
                dialog.selected_model_keys =
                    crate::app_backend::provider_mappings::configured_provider_model_routes(
                        &self.application,
                        provider_id,
                    )
                    .into_iter()
                    .map(|(adapter_id, model_id)| {
                        provider_studio_model_key(adapter_id.as_str(), model_id.as_str())
                    })
                    .collect();
                self.sync_provider_studio_shape(dialog);
                self.request_provider_studio_catalog_matches(dialog);
                if let Some(first_selected) = dialog
                    .adapter_candidate_ids
                    .iter()
                    .position(|candidate| dialog.selected_adapter_ids.contains(candidate.as_str()))
                {
                    dialog.selection.set_left_selected(first_selected);
                }
            }
            Err(error) => self.flash_error(crate::UiFailure::invalid_with_diagnostic(
                "The provider catalog selection is invalid.",
                error,
            )),
        }
    }

    pub(crate) fn open_model_catalog_studio(&mut self) {
        let dialog = ModelCatalogStudioOverlay {
            summary: ModelCatalogResponse {
                refreshing: false,
                last_refresh_at: None,
                last_successful_source: None,
                last_failure: None,
                model_count: 0,
            },
            presentation: ModelCatalogPresentation::new(
                ui_text::t(&self.i18n, "overlay-model-catalog-title"),
                ui_text::t(&self.i18n, "overlay-model-catalog-footer"),
                50,
            ),
            editor: None,
            model_target: None,
            rows: Vec::new(),
        };
        self.request_model_catalog_page(String::new(), 0);
        self.current_route = Route::ModelCatalogStudio(dialog.clone());
    }

    pub(crate) fn request_model_catalog_page(&mut self, query: String, offset: usize) {
        let application = self.application.clone();
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let result = crate::app_backend::provider_mappings::catalog_page(
                &application,
                query.as_str(),
                offset,
                50,
            )
            .await
            .map_err(crate::UiFailure::internal);
            let _ = tx
                .send(AppMessage::ModelCatalogLoaded {
                    query,
                    offset,
                    result,
                })
                .await;
        });
    }

    pub(crate) fn open_provider_studio_catalog_picker(&mut self, dialog: &ProviderStudioOverlay) {
        let Some(page) = dialog.model_page.as_ref() else {
            return;
        };
        let query = page
            .selected_catalog
            .as_ref()
            .map(|catalog| catalog.model_id.clone())
            .unwrap_or_default();
        let mut presentation = ModelCatalogPresentation::new(
            ui_text::t(&self.i18n, "overlay-provider-studio-catalog-picker-title"),
            ui_text::t(&self.i18n, "overlay-provider-studio-catalog-picker-footer"),
            50,
        );
        let _ = presentation.begin_query(query.clone());
        self.overlay = Some(crate::Overlay::ModelCatalogStudio(
            ModelCatalogStudioOverlay {
                summary: self.application.model_catalog().summary,
                presentation,
                editor: None,
                model_target: Some((page.adapter_id.clone(), page.original_model_id.clone())),
                rows: Vec::new(),
            },
        ));
        self.request_model_catalog_page(query, 0);
    }

    pub(crate) fn request_provider_studio_catalog_matches(
        &mut self,
        dialog: &mut ProviderStudioOverlay,
    ) {
        dialog.catalog_match_generation += 1;
        let generation = dialog.catalog_match_generation;
        dialog.catalog_matches.clear();
        if let Some(page) = dialog.model_page.as_mut()
            && !page.catalog_selection_manual
        {
            page.selected_catalog = None;
        }
        dialog.catalog_matches_loading = true;
        dialog.catalog_match_error = None;
        // Pinned catalog ids travel with the request so a route's stored match
        // is part of the result set even though it is not the automatic
        // suggestion for that model id.
        let mut model_ids = dialog
            .adapter_models
            .iter()
            .flat_map(|adapter| adapter.models.iter().map(|model| model.id.clone()))
            .collect::<BTreeSet<_>>();
        model_ids.extend(
            dialog
                .model_page
                .as_ref()
                .and_then(|page| page.draft.catalog_model_id.clone()),
        );
        let model_ids = model_ids.into_iter().collect::<Vec<_>>();
        if model_ids.is_empty() {
            dialog.catalog_matches_loading = false;
            return;
        }
        let application = self.application.clone();
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let result = application
                .match_model_catalog_models(&model_ids)
                .await
                .map_err(crate::UiFailure::internal);
            let _ = tx
                .send(AppMessage::ProviderStudioCatalogMatchesLoaded { generation, result })
                .await;
        });
    }

    pub(crate) fn request_model_catalog_refresh(&mut self) {
        let application = self.application.clone();
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let result = crate::app_backend::provider_mappings::refresh_model_catalog(&application)
                .await
                .map_err(crate::UiFailure::internal);
            if let Err(error) = tx.send(AppMessage::ModelCatalogRefreshed { result }).await {
                tracing::debug!(
                    diagnostic = %error,
                    "model catalog refresh result receiver was dropped"
                );
            }
        });
    }

    pub(crate) fn request_provider_studio_adapter_models(
        &mut self,
        dialog: &mut ProviderStudioOverlay,
    ) {
        let adapter_ids = provider_studio_request_adapter_ids(dialog);
        if adapter_ids.is_empty() {
            self.flash_warning(ui_text::t(
                &self.i18n,
                "flash-provider-studio-adapter-required",
            ));
            return;
        }
        if !provider_studio_can_request_adapter_models(dialog) {
            self.flash_warning(provider_studio_live_listing_unavailable_message(
                &self.i18n,
                &dialog.draft.auth_kind,
            ));
            return;
        }

        if dialog.draft.auth_kind.supports_draft_model_listing() {
            let unsupported = adapter_ids
                .iter()
                .filter(|adapter_id| {
                    provider_studio_adapter_rule(dialog, adapter_id.as_str())
                        .map(|rule| !rule.supports_draft_model_listing)
                        .unwrap_or(true)
                })
                .cloned()
                .collect::<Vec<_>>();
            if !unsupported.is_empty() {
                self.flash_error(provider_studio_draft_listing_unsupported_message(
                    &self.i18n,
                    unsupported.as_slice(),
                ));
                return;
            }
        }

        let request_key = provider_studio_request_key(&dialog.draft, &adapter_ids);
        dialog.pending_adapter_models_key = Some(request_key.clone());
        dialog.listing_adapter_models = true;
        let application = self.application.clone();
        let i18n = self.i18n.clone();
        let tx = self.tx.clone();
        let draft = dialog.draft.clone();
        tokio::spawn(async move {
            let result = if draft.auth_kind.supports_draft_model_listing() {
                application
                    .list_draft_provider_adapter_models(&draft, &adapter_ids)
                    .await
                    .map_err(|error| match error {
                        ProviderStudioSaveFailure::Validation(problem) => {
                            crate::UiFailure::message(provider_studio_save_validation_message(
                                &i18n, &problem,
                            ))
                        }
                        ProviderStudioSaveFailure::Other(problem) => {
                            crate::UiFailure::from_failure(problem.into())
                        }
                    })
            } else if let Some(provider_id) = draft.source_provider_id.as_deref() {
                application
                    .list_saved_provider_adapter_models(provider_id, &adapter_ids)
                    .await
                    .map_err(crate::UiFailure::internal)
            } else {
                Err(crate::UiFailure::message(
                    provider_studio_listing_auth_required_message(&i18n, &draft.auth_kind),
                ))
            };
            let _ = tx
                .send(AppMessage::ProviderStudioAdapterModelsLoaded {
                    request_key,
                    result,
                })
                .await;
        });
    }

    pub(crate) fn request_provider_studio_start_auth(
        &mut self,
        dialog: &mut ProviderStudioOverlay,
    ) {
        if dialog.pending_auth_key.is_some() {
            return;
        }
        let request_key = provider_studio_auth_request_key(&dialog.draft, "start");
        dialog.pending_auth_key = Some(request_key.clone());
        let application = self.application.clone();
        let tx = self.tx.clone();
        let mut draft = dialog.draft.clone();
        draft.adapter_user_agents.clear();
        tokio::spawn(async move {
            let result = crate::provider_studio::provider_auth::start_provider_draft_auth(
                &application,
                draft,
            )
            .await;
            let _ = tx
                .send(AppMessage::ProviderStudioAuthCompleted {
                    request_key,
                    result,
                })
                .await;
        });
    }

    pub(crate) fn request_provider_studio_continue_auth(
        &mut self,
        dialog: &mut ProviderStudioOverlay,
    ) {
        if dialog.pending_auth_key.is_some() {
            return;
        }
        let request_key = provider_studio_auth_request_key(&dialog.draft, "continue");
        dialog.pending_auth_key = Some(request_key.clone());
        let application = self.application.clone();
        let tx = self.tx.clone();
        let mut draft = dialog.draft.clone();
        draft.adapter_user_agents.clear();
        tokio::spawn(async move {
            let result = crate::provider_studio::provider_auth::continue_provider_draft_auth(
                &application,
                draft,
            )
            .await;
            let _ = tx
                .send(AppMessage::ProviderStudioAuthCompleted {
                    request_key,
                    result,
                })
                .await;
        });
    }
}
use crate::app_backend::ProviderStudioSaveFailure;
use crate::app_provider_text::provider_studio_save_validation_message;
use crate::{
    App, AppMessage, BTreeMap, BTreeSet, DashboardSelectionState, ModelCatalogResponse,
    ModelCatalogStudioOverlay, ProviderConfigDraft, ProviderPickerPurpose, ProviderStudioFocus,
    ProviderStudioOverlay, Route, SelectableListState, SelectionPickerCommand,
    SelectionPickerOverlay, SelectionPickerQuery, SessionModelChooserPurpose,
    i18n_provider_list_detail, mark_current_session_model_choice, provider_list_create_item,
    provider_studio_adapter_rule, provider_studio_auth_request_key,
    provider_studio_can_request_adapter_models, provider_studio_draft_listing_unsupported_message,
    provider_studio_listing_auth_required_message,
    provider_studio_live_listing_unavailable_message, provider_studio_model_key,
    provider_studio_provider_rows, provider_studio_request_adapter_ids,
    provider_studio_request_key, ui_text,
};
use agena_tui::model_catalog::ModelCatalogPresentation;
