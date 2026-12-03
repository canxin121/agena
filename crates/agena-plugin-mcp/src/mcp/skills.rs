use agena_mcp_client::McpSkillResources;
use agena_plugin_host::sdk::{PluginErrorKind, host_api::AskUserRequest};
use serde_json::json;

use super::*;

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, ToolInput)]
#[input(trim("server", "uri"), non_empty("server", "uri"))]
#[serde(deny_unknown_fields)]
pub(super) struct McpResourceDirectoryInput {
    pub server: String,
    pub uri: String,
    #[serde(default)]
    pub cursor: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, ToolInput)]
#[input(trim("server", "uri"), non_empty("server", "uri"))]
#[serde(deny_unknown_fields)]
pub(super) struct McpSkillReadInput {
    /// The server identifier.
    server: String,
    /// The URI of the skill's SKILL.md.
    uri: String,
    /// A supporting file URI under the skill's directory on this server.
    #[serde(default)]
    file_uri: Option<String>,
    /// For skills with a file manifest, use the version returned by the SKILL.md read.
    #[serde(default)]
    version: Option<String>,
}

impl McpPlugin {
    pub(super) async fn resolve_skill_server(&self, selector: &str) -> SdkResult<String> {
        Ok(selector.to_owned())
    }

    pub(super) async fn list_remote_skills(
        &self,
        input: &McpServerInput,
    ) -> SdkResult<ToolInvokeOutput> {
        let server = self.resolve_skill_server(&input.server).await?;
        let connection = self.authorize_server(&server).await?;
        let page = connection
            .request(
                connection
                    .manager
                    .list_skills(&server, input.cursor.clone()),
            )
            .await?;
        let mut skills = Vec::with_capacity(page.skills.len());
        for skill in page.skills {
            let files = match &skill.resources {
                McpSkillResources::Files(files) => Some(files.len()),
                McpSkillResources::Dynamic(_) => None,
            };
            let version = skill.version(&server).ok();
            let consented = match &version {
                Some(ver) if files.is_some() => {
                    self.manager
                        .has_skill_consent(&server, &skill.uri, ver)
                        .await
                }
                _ => false,
            };
            skills.push(json!({
                "uri": skill.uri,
                "name": skill.frontmatter["name"],
                "description": skill.frontmatter["description"],
                "file_count": files,
                "dynamic": files.is_none(),
                "version": version,
                "consented": consented,
            }));
        }
        let result = json!({
            "server": input.server,
            "skills": skills,
            "next_cursor": page.next_cursor,
        });
        Ok(ToolInvokeOutput::from_parts(
            format!("MCP {}/skills", input.server),
            format!("{} skills", skills.len()),
            result.to_string(),
            Some(result),
            Default::default(),
            Vec::new(),
        ))
    }

    pub(super) async fn read_remote_skill(
        &self,
        context: &ToolInvokeContext<'_>,
        input: &McpSkillReadInput,
    ) -> SdkResult<ToolInvokeOutput> {
        if context.is_global() || context.session_id <= 0 || context.call_id <= 0 {
            return Err(PluginError::from_kind(
                PluginErrorKind::PolicyDenied,
                "MCP skills require a project session with user interaction",
            ));
        }
        let uri = input.file_uri.as_deref().unwrap_or(&input.uri);
        if agena_mcp_client::apps::is_app_uri(uri) {
            return Err(PluginError::invalid_params(
                "Open this MCP App in its transcript card.",
            ));
        }
        let server = self.resolve_skill_server(&input.server).await?;
        let connection = self.authorize_server(&server).await?;
        let skill = connection
            .request(connection.manager.get_skill(&server, &input.uri))
            .await?;
        let files = match &skill.resources {
            McpSkillResources::Files(files) => {
                Some(files.iter().map(|file| &file.uri).collect::<Vec<_>>())
            }
            McpSkillResources::Dynamic(_) => None,
        };
        let dynamic = files.is_none();
        let version = if dynamic {
            None
        } else {
            if input.file_uri.is_some() && input.version.is_none() {
                return Err(PluginError::invalid_params(
                    "A supporting file in a manifest requires the version from a verified SKILL.md read.",
                ));
            }
            Some(
                skill
                    .version(&server)
                    .map_err(|error| PluginError::invalid_params_error(&error))?,
            )
        };
        if input
            .version
            .as_ref()
            .is_some_and(|known| version.as_ref() != Some(known))
        {
            return Err(PluginError::invalid_params(
                "MCP skill version changed. Read and approve its current SKILL.md before reading its files.",
            ));
        }
        skill
            .expected_file(uri)
            .map_err(|error| PluginError::invalid_params_error(&error))?;
        let mut consented = match &version {
            Some(ver) if !dynamic => {
                self.manager
                    .has_skill_consent(&server, &input.uri, ver)
                    .await
            }
            _ => false,
        };
        if !consented {
            let host = self
                .host
                .get()
                .ok_or_else(|| PluginError::internal("MCP interaction host is not initialized"))?;
            let freshness = if dynamic {
                "\n\nThe server generates this content at read time. Approval applies to this read."
            } else {
                "\n\nApproving this version remembers consent for this exact manifest digest until the skill changes."
            };
            let options = if dynamic {
                vec!["Allow once".into(), "Decline".into()]
            } else {
                vec![
                    "Allow this version".into(),
                    "Allow once".into(),
                    "Decline".into(),
                ]
            };
            let answer = agena_async::permission_wait::waiting(host.ask_user(AskUserRequest {
                title: "Read MCP skill content".into(),
                kind: "mcp_skill".into(),
                prompt: format!(
                    "Allow content from MCP server '{}' to be read into this session?\n\nSkill {}\nFile {uri}{freshness}",
                    input.server, input.uri,
                ),
                options,
                ..Default::default()
            }))
            .await?;
            let allow_version = !dynamic && answer.reply == "Allow this version";
            let allow_once = answer.reply == "Allow once";
            if answer.cancelled {
                return Err(cancelled());
            }
            if answer.timed_out {
                return Err(PluginError::from_kind(
                    PluginErrorKind::Timeout,
                    "MCP skill approval timed out",
                ));
            }
            if !allow_once && !allow_version {
                return Err(PluginError::from_kind(
                    PluginErrorKind::UserDeclined,
                    "MCP skill read declined",
                ));
            }
            if allow_version && let Some(ver) = &version {
                let name = skill
                    .frontmatter
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                self.manager
                    .grant_skill_consent(agena_skills::McpSkillConsent {
                        server: server.clone(),
                        uri: skill.uri.clone(),
                        name,
                        version: ver.clone(),
                        granted_at_ms: chrono::Utc::now().timestamp_millis(),
                    })
                    .await
                    .map_err(|error| PluginError::internal_error(&error))?;
                consented = true;
            }
        }
        let result = connection
            .request(
                connection
                    .manager
                    .read_skill_file(&server, &skill, uri, Some(self)),
            )
            .await?;
        if result
            .contents
            .iter()
            .any(|item| apps::is_app_content(&item.uri, item.mime_type.as_deref()))
        {
            return Err(PluginError::invalid_params(
                "Open this MCP App in its transcript card.",
            ));
        }
        let body =
            read_resource_output(&input.server, uri, result, &resource_artifacts(context)).await?;
        let manifest = json!({
            "server": input.server,
            "skill_uri": input.uri,
            "file_uri": uri,
            "base_uri": skill.base_uri(),
            "version": version,
            "files": files,
            "dynamic": dynamic,
            "consented": consented,
        });
        let summary = if dynamic {
            "Dynamic MCP skill file"
        } else {
            "Verified MCP skill file"
        };
        let guidance = if dynamic {
            "Generated content. Use mcp.skills.read with the same server and skill URI. Each file read requires approval."
        } else {
            "Verified content. Use mcp.skills.read with the same server, skill URI, and version for supporting files."
        };
        let text = format!(
            "Skill content from MCP server '{}'. {guidance}\n{manifest}\n\n{}",
            input.server, body.output_text,
        );
        let mut payload = manifest;
        if let Some(Value::Object(mut content)) = body.payload {
            if let Some(contents) = content.remove("contents") {
                payload["contents"] = contents;
            }
            if let Some(truncated) = content.remove("truncated") {
                payload["truncated"] = truncated;
            }
        }
        Ok(ToolInvokeOutput::from_parts(
            format!("MCP {}/skill", input.server),
            summary,
            text,
            Some(payload),
            Default::default(),
            body.attachments,
        ))
    }
}
