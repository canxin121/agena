//! Skill management shared by the Web and terminal clients. Model-driven tool
//! calls use the same manager through the permission-aware skills plugin.

use std::path::PathBuf;

use agena_api::skills::*;
use agena_skills::source::load_install_source;
use agena_skills::{DeclaredSkill, SkillError, SkillErrorKind, SkillManager};

use crate::{Application, ApplicationError};

impl Application {
    async fn skills_workspace_root(
        &self,
        workspace_id: Option<i64>,
    ) -> Result<std::path::PathBuf, ApplicationError> {
        match workspace_id {
            None => Ok(self.workspace_root().to_owned()),
            Some(id) => {
                let workspace = self.service().get_workspace(id).await?.ok_or_else(|| {
                    ApplicationError::not_found("The selected workspace no longer exists.")
                })?;
                Ok(std::path::PathBuf::from(workspace.path))
            }
        }
    }

    fn skill_manager(&self, workspace: PathBuf) -> agena_skills::Result<SkillManager> {
        let global_root = agena_storage_layout::StorageLayout::current()
            .root()
            .join("skills");
        let mut declared = Vec::new();
        for status in self.plugin_runtime().plugin_statuses() {
            let plugin_id = status.plugin_id.to_string();
            let Some(plugin) = self
                .plugin_runtime()
                .plugin_inspect(&plugin_id)
                .filter(|plugin| plugin.authority.is_some())
            else {
                continue;
            };
            if let Some(manifest) = plugin.manifest {
                for skill in manifest.skills {
                    declared.push(DeclaredSkill {
                        plugin_id: plugin_id.clone(),
                        version: manifest.version.clone(),
                        name: skill.name,
                        description: skill.description,
                        instructions: skill.instructions,
                        aliases: skill.aliases,
                    });
                }
            }
        }
        let discovery: agena_skills::SkillDiscoverySettings = self
            .plugin_runtime()
            .plugin_inspect("agena.skills")
            .filter(|plugin| plugin.authority.is_some())
            .and_then(|plugin| plugin.configured_plugin)
            .and_then(|plugin| serde_json::from_value(plugin.settings).ok())
            .unwrap_or_default();
        SkillManager::new(workspace, global_root)
            .with_declared_skills(declared)
            .with_discovery_settings(discovery)
    }

    fn disabled_skill_names(&self) -> Vec<String> {
        self.plugin_runtime()
            .plugin_inspect("agena.skills")
            .filter(|plugin| plugin.authority.is_some())
            .and_then(|plugin| plugin.configured_plugin)
            .and_then(|plugin| plugin.settings.get("disabled").cloned())
            .and_then(|value| serde_json::from_value::<Vec<String>>(value).ok())
            .unwrap_or_default()
    }

    async fn workspace_skill_manager(
        &self,
        workspace: PathBuf,
    ) -> Result<SkillManager, ApplicationError> {
        self.skill_manager(workspace).map_err(skill_error)
    }

    async fn merge_connected_mcp_skills(&self, catalog: &mut SkillCatalog) {
        let Some(mcp) = self.runtime_control().mcp_connection_manager() else {
            return;
        };
        let disabled = self.disabled_skill_names();
        let (skills, diagnostics) = mcp.skill_catalog_summaries(&disabled).await;
        agena_skills::merge_mcp_skills(catalog, skills, diagnostics);
    }

    /// Lists the skill catalog available in a workspace.
    pub async fn list_skills(
        &self,
        workspace_id: Option<i64>,
    ) -> Result<SkillCatalog, ApplicationError> {
        let workspace = self.skills_workspace_root(workspace_id).await?;
        let manager = self.workspace_skill_manager(workspace).await?;
        let mut catalog = self
            .run_blocking(move |_| manager.list())
            .await?
            .map_err(skill_error)?;
        self.merge_connected_mcp_skills(&mut catalog).await;
        Ok(catalog)
    }

    /// Lists the effective skill catalog for a session.
    pub async fn list_skills_for_session(
        &self,
        session_id: i64,
    ) -> Result<SkillCatalog, ApplicationError> {
        let session = self
            .service()
            .get_session(session_id)
            .await?
            .ok_or_else(|| ApplicationError::not_found("Session not found."))?;
        if let Some(workspace_id) = session.workspace_id {
            return self.list_skills(Some(workspace_id)).await;
        }
        let root = agena_storage_layout::StorageLayout::current()
            .root()
            .to_path_buf();
        let manager = SkillManager::new(root.join("global-skill-workspace"), root.join("skills"))
            .with_instance_only_roots();
        self.run_blocking(move |_| manager.list())
            .await?
            .map_err(skill_error)
    }

    /// Fetches full metadata and body for a skill by identifier.
    pub async fn get_skill(
        &self,
        workspace_id: Option<i64>,
        id: String,
    ) -> Result<SkillDetail, ApplicationError> {
        if id.starts_with("mcp-") {
            let Some(mcp) = self.runtime_control().mcp_connection_manager() else {
                return Err(ApplicationError::not_found(
                    "The MCP skill is unavailable because the MCP bridge is not active.",
                ));
            };
            let disabled = self.disabled_skill_names();
            return mcp
                .skill_detail_by_id(&id, &disabled)
                .await
                .map_err(|error| ApplicationError::internal(error.user_message()))?
                .ok_or_else(|| {
                    ApplicationError::not_found("The MCP skill was not found. Refresh the library.")
                });
        }
        let workspace = self.skills_workspace_root(workspace_id).await?;
        let manager = self.workspace_skill_manager(workspace).await?;
        self.run_blocking(move |_| manager.get(&id))
            .await?
            .map_err(skill_error)
    }

    /// Creates a new managed skill in workspace or global scope.
    pub async fn create_skill(
        &self,
        workspace_id: Option<i64>,
        request: SkillCreateRequest,
    ) -> Result<SkillDetail, ApplicationError> {
        let workspace = self.skills_workspace_root(workspace_id).await?;
        let manager = self.workspace_skill_manager(workspace).await?;
        self.run_blocking(move |_| manager.create(request.scope, &request.document))
            .await?
            .map_err(skill_error)
    }

    /// Updates an existing managed skill's content or metadata.
    pub async fn update_skill(
        &self,
        workspace_id: Option<i64>,
        id: String,
        request: SkillUpdateRequest,
    ) -> Result<SkillDetail, ApplicationError> {
        let workspace = self.skills_workspace_root(workspace_id).await?;
        require_revision(&request.expected_revision)?;
        let manager = self.workspace_skill_manager(workspace).await?;
        self.run_blocking(move |_| {
            manager.update(&id, &request.document, Some(&request.expected_revision))
        })
        .await?
        .map_err(skill_error)
    }

    /// Deletes a managed skill by identifier.
    pub async fn delete_skill(
        &self,
        workspace_id: Option<i64>,
        id: String,
        expected_revision: String,
    ) -> Result<SkillDeleteResult, ApplicationError> {
        let workspace = self.skills_workspace_root(workspace_id).await?;
        require_revision(&expected_revision)?;
        let manager = self.workspace_skill_manager(workspace).await?;
        self.run_blocking(move |_| manager.remove(&id, Some(&expected_revision)))
            .await?
            .map(|skill| SkillDeleteResult {
                id: skill.id,
                removed: true,
            })
            .map_err(skill_error)
    }

    /// Enables or disables a skill by identifier.
    pub async fn set_skill_enabled(
        &self,
        workspace_id: Option<i64>,
        id: String,
        request: SkillEnabledRequest,
    ) -> Result<SkillDetail, ApplicationError> {
        let workspace = self.skills_workspace_root(workspace_id).await?;
        require_revision(&request.expected_revision)?;
        let manager = self.workspace_skill_manager(workspace).await?;
        self.run_blocking(move |_| {
            manager.set_enabled(&id, request.enabled, Some(&request.expected_revision))
        })
        .await?
        .map_err(skill_error)
    }

    /// Reads a bundled companion resource file from a skill.
    pub async fn get_skill_resource(
        &self,
        workspace_id: Option<i64>,
        id: String,
        path: String,
    ) -> Result<SkillResource, ApplicationError> {
        if id.starts_with("mcp-") {
            let Some(mcp) = self.runtime_control().mcp_connection_manager() else {
                return Err(ApplicationError::not_found(
                    "The MCP skill is unavailable because the MCP bridge is not active.",
                ));
            };
            return mcp
                .read_consented_skill_resource_by_id(&id, &path)
                .await
                .map_err(|error| match error {
                    agena_mcp_client::McpError::PermissionDenied => ApplicationError::bad_request(
                        "Approve this MCP skill version before reading its supporting files.",
                    ),
                    other => ApplicationError::bad_request_with_diagnostic(
                        "The MCP skill resource could not be loaded.",
                        other.user_message(),
                    ),
                })?
                .ok_or_else(|| {
                    ApplicationError::not_found("The MCP skill resource was not found.")
                });
        }
        let workspace = self.skills_workspace_root(workspace_id).await?;
        let manager = self.workspace_skill_manager(workspace).await?;
        self.run_blocking(move |_| manager.read_resource(&id, &path))
            .await?
            .map_err(skill_error)
    }

    /// Lists recorded MCP skill consent decisions.
    pub async fn list_mcp_skill_consents(&self) -> Result<Vec<McpSkillConsent>, ApplicationError> {
        let Some(mcp) = self.runtime_control().mcp_connection_manager() else {
            return Ok(Vec::new());
        };
        mcp.list_skill_consents()
            .await
            .map_err(|error| ApplicationError::internal(error.user_message()))
    }

    /// Approves a versioned MCP skill consent entry.
    pub async fn approve_mcp_skill_consent(
        &self,
        request: McpSkillConsentRequest,
    ) -> Result<McpSkillConsent, ApplicationError> {
        let Some(mcp) = self.runtime_control().mcp_connection_manager() else {
            return Err(ApplicationError::service_unavailable(
                "Enable the built-in MCP bridge before approving an MCP skill.",
            ));
        };
        mcp.approve_skill_version(&request.server, &request.uri, &request.version)
            .await
            .map_err(|error| match error {
                agena_mcp_client::McpError::ServerNotConnected(_) => {
                    ApplicationError::not_found_with_diagnostic(
                        "The MCP server is not connected.",
                        error.user_message(),
                    )
                }
                agena_mcp_client::McpError::Malformed(_) => {
                    ApplicationError::conflict_with_diagnostic(
                        "The MCP skill version changed or cannot be permanently approved.",
                        error.user_message(),
                    )
                }
                other => ApplicationError::bad_request_with_diagnostic(
                    "Could not approve the MCP skill version.",
                    other.user_message(),
                ),
            })
    }

    /// Revokes a previously approved MCP skill consent entry.
    pub async fn revoke_mcp_skill_consent(
        &self,
        server: String,
        uri: String,
    ) -> Result<McpSkillConsentRevokeResult, ApplicationError> {
        let Some(mcp) = self.runtime_control().mcp_connection_manager() else {
            return Ok(McpSkillConsentRevokeResult {
                server,
                uri,
                revoked: false,
            });
        };
        let revoked = mcp
            .revoke_skill_consent(&server, &uri)
            .await
            .map_err(|error| ApplicationError::internal(error.user_message()))?;
        Ok(McpSkillConsentRevokeResult {
            server,
            uri,
            revoked,
        })
    }

    /// Creates or updates a bundled companion resource file in a skill.
    pub async fn write_skill_resource(
        &self,
        workspace_id: Option<i64>,
        id: String,
        request: SkillResourceWriteRequest,
    ) -> Result<SkillResource, ApplicationError> {
        let workspace = self.skills_workspace_root(workspace_id).await?;
        let manager = self.workspace_skill_manager(workspace).await?;
        self.run_blocking(move |_| {
            manager.write_resource(
                &id,
                &request.path,
                &request.content,
                Some(request.expected_revision.as_deref().unwrap_or("")),
            )
        })
        .await?
        .map_err(skill_error)
    }

    /// Deletes a bundled companion resource file from a skill.
    pub async fn delete_skill_resource(
        &self,
        workspace_id: Option<i64>,
        id: String,
        path: String,
        expected_revision: String,
    ) -> Result<SkillDetail, ApplicationError> {
        let workspace = self.skills_workspace_root(workspace_id).await?;
        require_revision(&expected_revision)?;
        let manager = self.workspace_skill_manager(workspace).await?;
        self.run_blocking(move |_| manager.remove_resource(&id, &path, Some(&expected_revision)))
            .await?
            .map_err(skill_error)
    }

    /// Validates a skill definition without persisting it.
    pub async fn validate_skill(
        &self,
        _workspace_id: Option<i64>,
        request: SkillValidationRequest,
    ) -> Result<SkillValidation, ApplicationError> {
        self.run_blocking(move |_| {
            agena_skills::validate_document(&request.document, request.name.as_deref())
        })
        .await
    }

    /// Previews skills discovered from an external installation source.
    pub async fn preview_skill_install(
        &self,
        workspace_id: Option<i64>,
        request: SkillInstallRequest,
    ) -> Result<SkillInstallPreview, ApplicationError> {
        let workspace = self.skills_workspace_root(workspace_id).await?;
        let loaded = load_install_source(
            request.source,
            workspace.clone(),
            |_| async { Ok::<(), ApplicationError>(()) },
            skill_error,
        )
        .await?;
        let manager = self.workspace_skill_manager(workspace).await?;
        self.run_blocking(move |_| manager.preview_install(&loaded.package, request.scope))
            .await?
            .map_err(skill_error)
    }

    /// Installs one or more skills from an external source.
    pub async fn install_skills(
        &self,
        workspace_id: Option<i64>,
        request: SkillInstallRequest,
    ) -> Result<SkillInstallResult, ApplicationError> {
        let workspace = self.skills_workspace_root(workspace_id).await?;
        let loaded = load_install_source(
            request.source,
            workspace.clone(),
            |_| async { Ok::<(), ApplicationError>(()) },
            skill_error,
        )
        .await?;
        loaded
            .verify_revision(request.expected_source_revision.as_deref())
            .map_err(skill_error)?;
        let manager = self.workspace_skill_manager(workspace).await?;
        self.run_blocking(move |_| {
            manager.install(
                &loaded.package,
                request.scope,
                &request.selected,
                request.replace,
                Some(loaded.source),
            )
        })
        .await?
        .map_err(skill_error)
    }
}

fn require_revision(revision: &str) -> Result<(), ApplicationError> {
    if revision.is_empty() {
        return Err(ApplicationError::bad_request(
            "A current revision is required. Refresh the skill and retry.",
        ));
    }
    Ok(())
}

fn skill_error(error: SkillError) -> ApplicationError {
    match error.kind {
        SkillErrorKind::NotFound => ApplicationError::not_found_with_diagnostic(
            "The skill or resource was not found. Refresh the library.",
            &error,
        ),
        SkillErrorKind::Conflict => ApplicationError::conflict_with_diagnostic(
            "The skill or installation source changed. Refresh or preview it again before saving.",
            &error,
        ),
        SkillErrorKind::ReadOnly => ApplicationError::bad_request_with_diagnostic(
            "This skill is read-only. Install a copy into the workspace or global library to edit it.",
            &error,
        ),
        SkillErrorKind::Invalid | SkillErrorKind::TooLarge => {
            ApplicationError::bad_request_error(&error)
        }
        SkillErrorKind::Io => ApplicationError::internal_error(&error),
    }
}
