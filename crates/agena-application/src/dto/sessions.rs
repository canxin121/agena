use super::{Deserialize, SearchPaginationQuery};

pub use agena_api::resource::{
    ActiveExecutionResource, AgentStatus, ExecutionPhase, PendingInteractiveRequestResource,
    RunOptions as SessionRunOptionsRequest, SessionExecutionContextResource,
    SessionExecutionResource, SessionLifecycleState, SessionRelationKind, SessionResource,
    SessionState, SessionUsageLimitBasis, SessionUsageResource, WorkflowState,
};

#[derive(Debug, Clone, Deserialize, Default)]
/// Query for listing sessions.
pub struct SessionListQuery {
    #[serde(flatten)]
    pub pagination: SearchPaginationQuery,
    #[serde(default)]
    pub workspace_id: Option<i64>,
    /// Restrict to conversations owned by this Bot (UUID).
    #[serde(default)]
    pub owner_bot_id: Option<uuid::Uuid>,
    /// Restrict to one entrance shape: `local`, `direct`, `group`, `broadcast`.
    #[serde(default)]
    pub owner_surface: Option<agena_domain::SessionSurface>,
    #[serde(default)]
    pub parent_id: Option<i64>,
    #[serde(default)]
    pub roots: bool,
    /// Hide agent child sessions (`relation_kind = 'subagent'`).
    #[serde(default)]
    pub exclude_subagents: bool,
    #[serde(default)]
    pub offset: u64,
    #[serde(default)]
    pub bucket: Option<agena_api::queries::SessionListBucket>,
    #[serde(default)]
    pub include_total: bool,
    /// Return the count with no session rows or per-session state projection.
    #[serde(default)]
    pub count_only: bool,
}

#[derive(Debug, Clone, Deserialize)]
/// Request to create a session in the session hierarchy.
pub struct SessionHierarchyRequest {
    #[serde(default)]
    pub external_agent: Option<agena_domain::ExternalAgent>,
    /// Named agent profile; an empty string opts out of the configured default.
    #[serde(default)]
    pub profile: Option<String>,
    pub title: String,
    #[serde(default)]
    pub auto_title: bool,
    #[serde(default)]
    pub parent_id: Option<i64>,
    /// Session prompt layer for list projections.
    #[serde(default)]
    pub prompts: Option<agena_prompt_layers::PromptLayer>,
}

pub use agena_api::extended_sessions::SessionMetadataUpdate as SessionUpdateRequest;

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
/// Request to update the permission configuration of a session.
pub enum SessionPermissionUpdateRequest {
    Custom {
        permission: agena_api::resource::PermissionConfigResource,
    },
    Profile {
        #[serde(deserialize_with = "Option::<String>::deserialize")]
        permission_profile: Option<String>,
    },
}

#[derive(Debug, Clone, Deserialize)]
/// Request to create a session.
pub struct SessionCreateRequest {
    pub workspace_id: i64,
    #[serde(default)]
    pub setup: Option<agena_api::commands::SessionSetupTrigger>,
    #[serde(default)]
    pub worktree: Option<agena_domain::SessionWorktreeRequest>,
    #[serde(default)]
    pub team_name: Option<String>,
    #[serde(default)]
    pub task_list_id: Option<String>,
    #[serde(flatten)]
    pub session: SessionHierarchyRequest,
}

#[derive(Debug, Clone)]
/// Request to submit a message to a session.
pub struct SessionRunRequest {
    pub run: SessionRunRequestBody,
    pub document: agena_domain::ComposerDocument,
    pub prompt_command: Option<agena_api::commands::SessionPromptCommand>,
    pub literal_leading_slash: bool,
}

impl<'de> serde::Deserialize<'de> for SessionRunRequest {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let mut object = serde_json::Map::<String, serde_json::Value>::deserialize(deserializer)?;
        let document = object
            .remove("document")
            .map(|value| {
                serde_json::from_value(value).map_err(<D::Error as serde::de::Error>::custom)
            })
            .transpose()?
            .unwrap_or_default();
        let prompt_command = object
            .remove("prompt_command")
            .map(serde_json::from_value)
            .transpose()
            .map_err(<D::Error as serde::de::Error>::custom)?
            .flatten();
        let literal_leading_slash = object
            .remove("literal_leading_slash")
            .map(serde_json::from_value)
            .transpose()
            .map_err(<D::Error as serde::de::Error>::custom)?
            .unwrap_or_default();
        let options = serde_json::from_value(serde_json::Value::Object(object))
            .map_err(<D::Error as serde::de::Error>::custom)?;
        Ok(Self {
            run: SessionRunRequestBody { options },
            document,
            prompt_command,
            literal_leading_slash,
        })
    }
}

#[derive(Debug, Clone, Default)]
/// Body of a session run request.
pub struct SessionRunRequestBody {
    pub options: SessionRunOptionsRequest,
}

impl<'de> serde::Deserialize<'de> for SessionRunRequestBody {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        SessionRunOptionsRequest::deserialize(deserializer).map(|options| Self { options })
    }
}

#[derive(Debug, Clone)]
/// Body of a session reply request.
pub struct SessionReplyRequestBody<T> {
    pub run: SessionRunRequestBody,
    pub reply: T,
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for SessionReplyRequestBody<T> {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let mut object = serde_json::Map::<String, serde_json::Value>::deserialize(deserializer)?;
        let reply = object
            .remove("reply")
            .ok_or_else(|| <D::Error as serde::de::Error>::missing_field("reply"))?;
        let reply = T::deserialize(reply).map_err(<D::Error as serde::de::Error>::custom)?;
        let options = serde_json::from_value(serde_json::Value::Object(object))
            .map_err(<D::Error as serde::de::Error>::custom)?;
        Ok(Self {
            run: SessionRunRequestBody { options },
            reply,
        })
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
/// Body of a session rewind request.
pub struct SessionRewindRequestBody {
    pub at_message_id: i64,
    /// `fork` (default) creates a branch; `in_place` truncates this session.
    #[serde(default)]
    pub mode: agena_domain::RewindMode,
    /// When true, restore workspace files to the automatic checkpoint captured before `at_message_id`.
    #[serde(default)]
    pub restore_files: bool,
}

#[cfg(test)]
mod prompt_layer_tests {
    use super::*;

    fn layer_json() -> serde_json::Value {
        serde_json::json!({
            "mode": "replace",
            "order": ["session-note"],
            "inline": [{"id": "session-note", "title": "Note", "body": "Only this session"}]
        })
    }

    #[test]
    fn update_accepts_a_layer_and_rejects_the_retired_string() {
        let request: SessionUpdateRequest =
            serde_json::from_value(serde_json::json!({"prompts": layer_json()})).unwrap();
        let layer = request.prompts.unwrap();
        assert_eq!(layer.mode, agena_prompt_layers::LayerMode::Replace);
        assert_eq!(layer.inline[0].body, "Only this session");

        let missing: SessionUpdateRequest = serde_json::from_value(serde_json::json!({})).unwrap();
        assert!(missing.prompts.is_none());

        let explicit_null: SessionUpdateRequest =
            serde_json::from_value(serde_json::json!({"prompts": null})).unwrap();
        assert!(
            explicit_null.prompts.is_none(),
            "an explicit null keeps the current session layer"
        );

        let empty: SessionUpdateRequest =
            serde_json::from_value(serde_json::json!({"prompts": {}})).unwrap();
        assert!(
            empty.prompts.unwrap().is_empty(),
            "an empty layer is a request to clear the session layer"
        );

        assert!(
            serde_json::from_value::<SessionUpdateRequest>(
                serde_json::json!({"additional_system_prompt": "legacy"})
            )
            .is_err()
        );
    }

    #[test]
    fn creation_accepts_a_layer_and_per_request_system_is_unchanged() {
        let request: SessionCreateRequest = serde_json::from_value(serde_json::json!({
            "workspace_id": 1,
            "title": "Test",
            "prompts": layer_json()
        }))
        .unwrap();
        assert_eq!(request.session.prompts.unwrap().order.len(), 1);
        let run: SessionRunRequestBody =
            serde_json::from_value(serde_json::json!({"system": ""})).unwrap();
        assert_eq!(run.options.system.as_deref(), Some(""));
    }
}

#[cfg(test)]
mod permission_update_tests {
    use super::*;
    use serde_json::{from_value, json};

    #[test]
    fn supports_custom_rules_and_explicit_profile_selection_or_reset() {
        let parse = from_value::<SessionPermissionUpdateRequest>;
        assert!(matches!(
            parse(json!({"permission": {}})).unwrap(),
            SessionPermissionUpdateRequest::Custom { .. }
        ));
        assert!(
            matches!(parse(json!({"permission_profile": "reader"})).unwrap(), SessionPermissionUpdateRequest::Profile { permission_profile: Some(id) } if id == "reader")
        );
        assert!(matches!(
            parse(json!({"permission_profile": null})).unwrap(),
            SessionPermissionUpdateRequest::Profile {
                permission_profile: None
            }
        ));
        assert!(parse(json!({})).is_err());
        assert!(parse(json!({"permission": {}, "permission_profile": "reader"})).is_err());
    }
}
