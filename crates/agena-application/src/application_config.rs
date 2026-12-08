//! Config-setting operations. Previously located in
//! `agena-tui-backend/src/backend_workspace.rs` (config subset) using the JSON
//! helpers from `backend_config.rs` (now in `provider_studio::save`).

use agena_runtime::{
    ConfigSettingsDeleteInput, ConfigSettingsEditOptions, ConfigSettingsEditResponse,
    ConfigSettingsSetInput,
};

use crate::provider_studio::catalog::quoted_settings_segment;
use crate::provider_studio::save::{
    normalize_plugin_record_for_settings_edit, plugin_record_for_settings_edit,
    plugin_settings_setting_target, remove_nested_json_value, set_nested_json_value,
};
use crate::{Application, ApplicationError};

impl Application {
    /// Exact resolved configuration document owned by the live Runtime.
    /// Thin clients use this projection instead of composing a second Runtime
    /// merely to inspect the server's active configuration.
    pub fn resolved_configuration_document(&self) -> Result<serde_json::Value, ApplicationError> {
        self.runtime_configuration()
            .runtime_configuration()
            .map(|configuration| configuration.configuration_document)
            .map_err(|error| ApplicationError::internal_error(&error))
    }

    /// Sets a configuration value in the target settings layer, optionally reloading runtime state.
    pub async fn set_config_setting(
        &self,
        path: &str,
        value: serde_json::Value,
    ) -> Result<ConfigSettingsEditResponse, ApplicationError> {
        if let Some((plugin_id, config_segments)) =
            plugin_settings_setting_target(path).map_err(ApplicationError::internal)?
        {
            return self
                .set_plugin_settings_setting(plugin_id.as_str(), config_segments.as_slice(), value)
                .await;
        }
        self.set_config_setting_direct(path, value).await
    }

    /// Deletes a configuration key from the target settings layer.
    pub async fn delete_config_setting(
        &self,
        path: &str,
    ) -> Result<ConfigSettingsEditResponse, ApplicationError> {
        if let Some((plugin_id, config_segments)) =
            plugin_settings_setting_target(path).map_err(ApplicationError::internal)?
        {
            return self
                .delete_plugin_settings_setting(plugin_id.as_str(), config_segments.as_slice())
                .await;
        }
        let path = path.trim().to_owned();
        let response = self
            .run_blocking(move |app| {
                app.runtime_config_settings()
                    .delete_file_setting(ConfigSettingsDeleteInput {
                        path,
                        options: ConfigSettingsEditOptions {
                            expected_revision: None,
                            dry_run: false,
                            validate: true,
                            reload: true,
                        },
                    })
            })
            .await?
            .map_err(|error| {
                ApplicationError::internal(format!("failed to delete config setting: {error}"))
            })?;

        if response.reload_required {
            self.runtime_control().reload().await.map_err(|error| {
                ApplicationError::runtime_control_error_with_context(
                    "failed to reload runtime after config change",
                    &error,
                )
            })?;
        }
        Ok(response)
    }

    /// Updates a plugin's configuration value in the target settings layer.
    pub async fn set_plugin_settings_setting(
        &self,
        plugin_id: &str,
        config_segments: &[String],
        value: serde_json::Value,
    ) -> Result<ConfigSettingsEditResponse, ApplicationError> {
        let sources = self.config_json_sources_async().await?;
        let mut record = plugin_record_for_settings_edit(&sources, plugin_id);
        let config = normalize_plugin_record_for_settings_edit(&mut record)
            .map_err(ApplicationError::internal)?;
        set_nested_json_value(config, config_segments, value);
        let path = format!("plugins.list.{}", quoted_settings_segment(plugin_id));
        self.set_config_setting_direct(path.as_str(), record).await
    }

    /// Validate the page again inside the blocking mutation and use the file
    /// revision we read when composing the record. A queued stale page cannot
    /// overwrite settings after another edit or plugin activation.
    pub(crate) async fn set_plugin_web_settings_setting(
        &self,
        plugin_id: &str,
        page_id: &str,
        generation: &str,
        value: serde_json::Value,
    ) -> Result<ConfigSettingsEditResponse, ApplicationError> {
        let plugin_id = plugin_id.to_owned();
        let page_id = page_id.to_owned();
        let generation = generation.to_owned();
        let (response, secrets_changed) = self
            .run_blocking(move |app| {
                let current = app.plugin_web_settings(&plugin_id, &page_id, &generation)?;
                current.contract.validate_value(&value).map_err(|error| {
                    ApplicationError::bad_request_with_diagnostic(
                        "The plugin settings are invalid.",
                        error.to_string(),
                    )
                })?;
                let (sanitized, secrets_changed) =
                    crate::application_plugins::extract_and_persist_sensitive_settings(
                        &plugin_id,
                        &current.contract,
                        &value,
                    )?;
                let mut sources = app.config_json_sources()?;
                let persisted = app
                    .runtime_config_settings()
                    .read_file_settings(agena_runtime::ConfigSettingsGetInput::default())
                    .map_err(|error| {
                        ApplicationError::from_failure_with_diagnostic(
                            error.failure().clone(),
                            error.diagnostic(),
                        )
                    })?;
                sources.file = persisted.value;
                let mut record = plugin_record_for_settings_edit(&sources, &plugin_id);
                let settings = normalize_plugin_record_for_settings_edit(&mut record)
                    .map_err(ApplicationError::internal)?;
                set_nested_json_value(settings, &[], sanitized);
                app.plugin_web_settings(&plugin_id, &page_id, &generation)?;
                let edit = app
                    .runtime_config_settings()
                    .set_file_setting(ConfigSettingsSetInput {
                        path: format!("plugins.list.{}", quoted_settings_segment(&plugin_id)),
                        value: record,
                        options: ConfigSettingsEditOptions {
                            expected_revision: persisted.revision,
                            dry_run: false,
                            validate: true,
                            reload: true,
                        },
                    })
                    .map_err(|error| {
                        ApplicationError::from_failure_with_diagnostic(
                            error.failure().clone(),
                            error.diagnostic(),
                        )
                    })?;
                Ok::<_, ApplicationError>((edit, secrets_changed))
            })
            .await??;
        if response.reload_required || secrets_changed {
            self.runtime_control().reload().await.map_err(|error| {
                ApplicationError::runtime_control_error_with_context(
                    "failed to reload runtime after plugin page settings change",
                    &error,
                )
            })?;
        }
        Ok(response)
    }

    /// Deletes a plugin's configuration override from the target settings layer.
    pub async fn delete_plugin_settings_setting(
        &self,
        plugin_id: &str,
        config_segments: &[String],
    ) -> Result<ConfigSettingsEditResponse, ApplicationError> {
        let sources = self.config_json_sources_async().await?;
        let mut record = plugin_record_for_settings_edit(&sources, plugin_id);
        let config = normalize_plugin_record_for_settings_edit(&mut record)
            .map_err(ApplicationError::internal)?;
        remove_nested_json_value(config, config_segments);
        let path = format!("plugins.list.{}", quoted_settings_segment(plugin_id));
        self.set_config_setting_direct(path.as_str(), record).await
    }

    async fn set_config_setting_direct(
        &self,
        path: &str,
        value: serde_json::Value,
    ) -> Result<ConfigSettingsEditResponse, ApplicationError> {
        let path = path.trim().to_owned();
        let response = self
            .run_blocking(move |app| {
                app.runtime_config_settings()
                    .set_file_setting(ConfigSettingsSetInput {
                        path,
                        value,
                        options: ConfigSettingsEditOptions {
                            expected_revision: None,
                            dry_run: false,
                            validate: true,
                            reload: true,
                        },
                    })
            })
            .await?
            .map_err(|error| {
                ApplicationError::internal(format!("failed to set config setting: {error}"))
            })?;

        if response.reload_required {
            self.runtime_control().reload().await.map_err(|error| {
                ApplicationError::runtime_control_error_with_context(
                    "failed to reload runtime after config change",
                    &error,
                )
            })?;
        }
        Ok(response)
    }
}
