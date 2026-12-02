use super::super::{
    permission_config_from_json_value, permission_override_summary,
    settings_studio_activity_kind_items, settings_studio_activity_tool_items,
    settings_studio_field_items, settings_studio_mcp_items, settings_studio_permission_items,
    settings_studio_plugin_items, settings_studio_provider_approval_model_item,
    settings_studio_provider_items, settings_studio_workspace_provider_approval_model_item,
};

impl App {
    pub(crate) fn request_file_attachment(&mut self, images_only: bool) {
        // Keep file selection entirely inside the TUI. The attachment target
        // is a directory browser rather than a workspace-wide search: it
        // opens at the workspace root and refreshes as its path is edited.
        let title_key = if images_only {
            "overlay-attach-image-title"
        } else {
            "overlay-attach-title"
        };
        let prompt_key = if images_only {
            "overlay-attach-image-browser-prompt"
        } else {
            "overlay-attach-browser-prompt"
        };
        let empty_key = if images_only {
            "overlay-attach-image-no-match"
        } else {
            "overlay-attach-no-match"
        };
        let overlay = self.build_path_browser_overlay(
            ui_text::t(&self.i18n, title_key),
            ui_text::t(&self.i18n, prompt_key),
            ui_text::t(&self.i18n, "overlay-attach-browser-footer"),
            ui_text::t(&self.i18n, empty_key),
            PathBrowserMode::AnyPath,
            self.application.workspace_root().display().to_string(),
            PathBrowserTarget::FileAttachment { images_only },
        );
        let directory = overlay.current_directory.clone();
        self.overlay = Some(Overlay::PathBrowser(overlay));
        self.request_path_browser_directory_refresh(directory);
    }

    pub(crate) fn open_rename_session_overlay(&mut self) {
        let Some(title) = self.current_or_selected_session_title() else {
            self.flash_warning(ui_text::t(&self.i18n, "flash-command-requires-session"));
            return;
        };
        self.overlay = Some(Overlay::SessionRename(
            self.build_session_rename_overlay(title),
        ));
    }

    pub(crate) fn open_timeline_overlay(&mut self, limit: u64) {
        let Some(session_id) = self.current_or_selected_session_id() else {
            self.flash_warning(ui_text::t(&self.i18n, "flash-command-requires-session"));
            return;
        };
        self.current_route = Route::Timeline(self.build_timeline_overlay(session_id));
        self.request_timeline(session_id, limit);
    }

    pub(crate) fn open_settings_studio(&mut self) {
        self.open_settings_studio_at(None, SettingsStudioFocus::Navigation);
    }

    fn open_settings_studio_at(
        &mut self,
        section: Option<SettingsStudioSectionId>,
        focus: SettingsStudioFocus,
    ) {
        self.request_settings_async_context();
        match self.build_settings_studio_overlay(section, None, focus) {
            Ok(dialog) => {
                self.route_stack.clear();
                self.current_route = Route::SettingsStudio(dialog);
            }
            Err(error) => self.flash_error(error),
        }
    }

    pub(crate) fn request_settings_async_context(&mut self) {
        let session_id = self.current_or_selected_session_id();
        self.dispatch_backend_operation(
            move |application| async move {
                let (config, catalog, plugins, providers, aws_profiles, mcp) = tokio::join!(
                    application.refresh_config_sources(),
                    application.refresh_model_catalog_cache("", 0, 1),
                    application.refresh_plugin_presentation_snapshot(),
                    application.refresh_provider_runtime_snapshot(),
                    application.refresh_aws_profiles(),
                    application.refresh_mcp_server_control(),
                );
                config?;
                catalog?;
                plugins?;
                providers?;
                aws_profiles?;
                let _ = mcp;
                let permission = match session_id {
                    Some(session_id) => Some(
                        crate::app_backend::permission_studio::get_session_permission_studio_state(
                            &application,
                            session_id,
                        )
                        .await?,
                    ),
                    None => None,
                };
                let runtime_summary =
                    crate::app_backend::inspector::runtime_snapshot_summary(&application).await?;
                Ok::<_, anyhow::Error>((session_id, permission, runtime_summary))
            },
            |app, result| match result {
                Ok((session_id, permission, runtime_summary)) => {
                    app.settings_runtime_snapshot_summary = Some(runtime_summary);
                    app.settings_session_permission = session_id.zip(permission);
                    app.refresh_current_route_after_local_edit();
                }
                Err(error) => app.flash_error(error),
            },
        );
    }

    pub(crate) fn build_settings_studio_overlay(
        &self,
        preferred_section: Option<SettingsStudioSectionId>,
        preferred_item_label: Option<&str>,
        focus: SettingsStudioFocus,
    ) -> UiResult<SettingsStudioOverlay> {
        let sources = crate::app_backend::config::config_json_sources(&self.application)
            .map_err(crate::UiFailure::internal)?;
        let configured_providers = self.application.provider_summaries();
        let global_permission = permission_config_from_json_value(
            &get_json_path(&sources.file, Some("permission")).unwrap_or(JsonValue::Null),
        )?;
        let workspace_permission = permission_config_from_json_value(
            &get_json_path(&sources.project_file, Some("permission")).unwrap_or(JsonValue::Null),
        )?;
        let effective_permission = permission_config_from_json_value(
            &get_json_path(&sources.effective, Some("permission")).unwrap_or(JsonValue::Null),
        )?;
        let current_session_permission =
            self.current_or_selected_session_id()
                .and_then(|session_id| {
                    self.settings_session_permission
                        .as_ref()
                        .filter(|(cached_session_id, _)| *cached_session_id == session_id)
                        .map(|(_, permission)| permission)
                });
        let model_catalog = crate::app_backend::provider_mappings::list_model_catalog_models(
            &self.application,
            "",
            0,
            1,
        )
        .map_err(crate::UiFailure::internal)?;

        let plugin_items = settings_studio_plugin_items(&self.i18n, &sources);
        let mcp_items = settings_studio_mcp_items(&self.i18n, &self.application);
        let mut provider_items =
            settings_studio_provider_items(&self.i18n, &sources, &configured_providers);
        provider_items.push(settings_studio_provider_approval_model_item(
            &self.i18n,
            &sources,
            &global_permission,
            &effective_permission,
        ));
        provider_items.push(settings_studio_workspace_provider_approval_model_item(
            &self.i18n,
            &sources,
            &workspace_permission,
            &effective_permission,
        ));
        provider_items.extend(settings_studio_model_catalog_items(
            &self.i18n,
            &model_catalog,
        ));
        let mut diagnostic_items =
            settings_studio_field_items(&self.i18n, &sources, SettingsStudioSectionId::Diagnostics);
        diagnostic_items.extend(settings_studio_file_items(&self.i18n, &sources));
        diagnostic_items.push(SettingsStudioItem::new(
            ui_text::t(&self.i18n, "terminal-diagnostics-title"),
            self.settings_runtime_snapshot_summary
                .clone()
                .unwrap_or_else(|| "Loading runtime snapshot…".to_string()),
            ui_text::t(&self.i18n, "command-diagnostics-summary"),
            SettingsPickerAction::OpenTerminalDiagnostics,
        ));
        let mut ui_items =
            settings_studio_field_items(&self.i18n, &sources, SettingsStudioSectionId::Interface);
        ui_items.extend(settings_studio_activity_kind_items(
            &self.i18n,
            &self.application,
            &sources,
        ));
        ui_items.extend(settings_studio_activity_tool_items(
            &self.i18n,
            &self.application,
            &sources,
        ));
        let mut runtime_session_items = vec![SettingsStudioItem::new(
            ui_text::t(&self.i18n, "settings-client-versions-entry-label"),
            ui_text::t(&self.i18n, "settings-client-versions-entry-value"),
            self.i18n.text_args(
                "settings-client-versions-entry-detail",
                &agena_tui::fl_args!("user_agent" => agena_domain::AGENA_USER_AGENT),
            ),
            SettingsPickerAction::OpenProviderClientVersions,
        )];
        runtime_session_items.extend(settings_studio_field_items(
            &self.i18n,
            &sources,
            SettingsStudioSectionId::RuntimeSession,
        ));
        if let Some(session_id) = self.current_or_selected_session_id() {
            let profile = self
                .transcript
                .execution
                .as_ref()
                .filter(|state| state.session.id == session_id)
                .and_then(|state| state.execution.profile.clone());
            runtime_session_items.push(SettingsStudioItem::new(
                ui_text::t(&self.i18n, "settings-agent-profile-label"),
                profile
                    .unwrap_or_else(|| ui_text::t(&self.i18n, "settings-agent-profile-unselected")),
                ui_text::t(&self.i18n, "settings-agent-profile-detail"),
                SettingsPickerAction::EditSessionProfile(session_id),
            ));
            runtime_session_items.push(SettingsStudioItem::new(
                self.i18n.text("prompt-studio-title"),
                self.i18n.text("prompt-studio-order"),
                self.i18n.text("prompt-studio-settings-detail"),
                SettingsPickerAction::EditSessionPrompts(session_id),
            ));
        }
        let permission_items = settings_studio_permission_items(
            &self.i18n,
            &sources,
            &global_permission,
            &workspace_permission,
            &effective_permission,
            current_session_permission,
        );
        let mut sections = vec![
            SettingsStudioSection {
                id: SettingsStudioSectionId::ModelsProviders,
                label: ui_text::t(&self.i18n, "overlay-settings-section-providers-label"),
                summary: self.i18n.text_args(
                    "overlay-settings-section-providers-summary",
                    &agena_tui::fl_args!("count" => configured_providers.len() as i64),
                ),
                description: ui_text::t(
                    &self.i18n,
                    "overlay-settings-section-providers-description",
                ),
                items: provider_items,
            },
            SettingsStudioSection {
                id: SettingsStudioSectionId::Permissions,
                label: ui_text::t(&self.i18n, "overlay-settings-section-permissions-label"),
                summary: current_session_permission
                    .as_ref()
                    .map(|state| {
                        permission_override_summary(&self.i18n, &state.effective_permission)
                    })
                    .unwrap_or_else(|| permission_override_summary(&self.i18n, &global_permission)),
                description: ui_text::t(
                    &self.i18n,
                    "overlay-settings-section-permissions-description",
                ),
                items: permission_items,
            },
            SettingsStudioSection {
                id: SettingsStudioSectionId::PluginsTools,
                label: ui_text::t(&self.i18n, "overlay-settings-section-plugins-label"),
                summary: ui_text::t(&self.i18n, "overlay-settings-section-plugins-summary"),
                description: ui_text::t(&self.i18n, "overlay-settings-section-plugins-description"),
                items: plugin_items,
            },
            SettingsStudioSection {
                id: SettingsStudioSectionId::McpConnections,
                label: "MCP connections".to_owned(),
                summary: "Connect external MCP services".to_owned(),
                description: "Manage the MCP services Agena connects to, their credentials, and available capabilities.".to_owned(),
                items: vec![SettingsStudioItem::new(
                    "External services",
                    "Open workbench",
                    "Add or edit stdio and HTTP connections, inspect capabilities, and manage connection health.",
                    SettingsPickerAction::OpenMcpWorkbench,
                )],
            },
            SettingsStudioSection {
                id: SettingsStudioSectionId::McpServer,
                label: ui_text::t(&self.i18n, "settings-mcp-server-label"),
                summary: ui_text::t(&self.i18n, "settings-mcp-server-detail"),
                description: ui_text::t(&self.i18n, "settings-mcp-auth-detail"),
                items: mcp_items,
            },
            SettingsStudioSection {
                id: SettingsStudioSectionId::Skills,
                label: "Skills".to_owned(),
                summary: "Manage standard skill packages".to_owned(),
                description:
                    "Create, edit, enable, and install skills for this workspace or every project."
                        .to_owned(),
                items: vec![SettingsStudioItem::new(
                    "Skill library",
                    "Open workbench",
                    "Browse metadata and resources, edit SKILL.md, or install skills from GitHub, archives, and folders.",
                    SettingsPickerAction::OpenSkillsWorkbench,
                )],
            },
            SettingsStudioSection {
                id: SettingsStudioSectionId::RuntimeSession,
                label: ui_text::t(&self.i18n, "overlay-settings-section-runtime-session-label"),
                summary: ui_text::t(
                    &self.i18n,
                    "overlay-settings-section-runtime-session-summary",
                ),
                description: ui_text::t(
                    &self.i18n,
                    "overlay-settings-section-runtime-session-description",
                ),
                items: runtime_session_items,
            },
            SettingsStudioSection {
                id: SettingsStudioSectionId::Interface,
                label: ui_text::t(&self.i18n, "overlay-settings-section-ui-label"),
                summary: ui_text::t(&self.i18n, "overlay-settings-section-ui-summary"),
                description: ui_text::t(&self.i18n, "overlay-settings-section-ui-description"),
                items: ui_items,
            },
            SettingsStudioSection {
                id: SettingsStudioSectionId::Diagnostics,
                label: ui_text::t(&self.i18n, "terminal-diagnostics-title"),
                summary: ui_text::t(&self.i18n, "overlay-settings-section-tracing-summary"),
                description: ui_text::t(&self.i18n, "command-diagnostics-summary"),
                items: diagnostic_items,
            },
        ];

        let selected_section = preferred_section
            .and_then(|target| sections.iter().position(|section| section.id == target))
            .unwrap_or(0);
        let mut selected_item = preferred_item_label
            .and_then(|label| {
                sections
                    .get(selected_section)
                    .and_then(|section| section.items.iter().position(|item| item.label == label))
            })
            .unwrap_or(0);
        if sections
            .get(selected_section)
            .is_none_or(|section| section.items.is_empty())
        {
            selected_item = 0;
        } else {
            selected_item = min(
                selected_item,
                sections[selected_section].items.len().saturating_sub(1),
            );
        }

        Ok(SettingsStudioOverlay {
            title: ui_text::t(&self.i18n, "overlay-settings-title"),
            state: SettingsStudioPresentation::new(
                std::mem::take(&mut sections),
                selected_section,
                selected_item,
                focus,
            ),
        })
    }

    pub(crate) fn rebuild_settings_studio_overlay(
        &self,
        dialog: &SettingsStudioOverlay,
    ) -> UiResult<SettingsStudioOverlay> {
        let mut rebuilt = self.build_settings_studio_overlay(
            dialog.state.selected_section().map(|section| section.id),
            dialog.state.selected_item().map(|item| item.label.as_str()),
            dialog.state.focus(),
        )?;
        rebuilt.state.restore_view(&dialog.state);
        Ok(rebuilt)
    }

    pub(crate) fn refresh_settings_studio_overlay(&mut self, dialog: &mut SettingsStudioOverlay) {
        match self.rebuild_settings_studio_overlay(dialog) {
            Ok(updated) => *dialog = updated,
            Err(error) => self.flash_error(error),
        }
    }

    pub(crate) fn build_client_versions_studio_overlay(&self) -> UiResult<SettingsStudioOverlay> {
        let sources = crate::app_backend::config::config_json_sources(&self.application)
            .map_err(crate::UiFailure::internal)?;
        let items = settings_studio_field_items(
            &self.i18n,
            &sources,
            SettingsStudioSectionId::ProviderClientVersions,
        );
        let sections = vec![SettingsStudioSection {
            id: SettingsStudioSectionId::ProviderClientVersions,
            label: self.i18n.text_args(
                "settings-client-versions-section-label",
                &agena_tui::fl_args!("user_agent" => agena_domain::AGENA_USER_AGENT),
            ),
            summary: self.i18n.text_args(
                "settings-client-versions-section-summary",
                &agena_tui::fl_args!("user_agent" => agena_domain::AGENA_USER_AGENT),
            ),
            description: ui_text::t(&self.i18n, "settings-client-versions-section-description"),
            items,
        }];
        Ok(SettingsStudioOverlay {
            title: ui_text::t(&self.i18n, "overlay-client-versions-title"),
            state: SettingsStudioPresentation::new(sections, 0, 0, SettingsStudioFocus::Items),
        })
    }

    pub(crate) fn rebuild_client_versions_studio_overlay(
        &self,
        dialog: &SettingsStudioOverlay,
    ) -> UiResult<SettingsStudioOverlay> {
        let mut rebuilt = self.build_client_versions_studio_overlay()?;
        rebuilt.state.set_indices(
            dialog.state.selected_section_index(),
            dialog.state.selected_item_index(),
        );
        rebuilt.state.set_focus(dialog.state.focus());
        rebuilt.state.restore_view(&dialog.state);
        Ok(rebuilt)
    }

    pub(crate) fn open_client_versions_studio(&mut self) {
        match self.build_client_versions_studio_overlay() {
            Ok(dialog) => self.current_route = Route::ClientVersionsStudio(dialog),
            Err(error) => self.flash_error(error),
        }
    }

    pub(crate) fn refresh_client_versions_studio_overlay(
        &mut self,
        dialog: &mut SettingsStudioOverlay,
    ) {
        match self.rebuild_client_versions_studio_overlay(dialog) {
            Ok(updated) => *dialog = updated,
            Err(error) => self.flash_error(error),
        }
    }
}
use crate::{
    App, JsonValue, Overlay, PathBrowserMode, PathBrowserTarget, Route, SettingsPickerAction,
    SettingsStudioFocus, SettingsStudioItem, SettingsStudioOverlay, SettingsStudioPresentation,
    SettingsStudioSection, SettingsStudioSectionId, UiResult, get_json_path, min,
    settings_studio_file_items, settings_studio_model_catalog_items, ui_text,
};
