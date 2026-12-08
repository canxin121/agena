//! Read-only queries. Mostly mirrors REST GET endpoints, but also includes
//! parameterized read-only list operations that use POST on the HTTP surface.
//! Expressed as a `Query` enum so they can be invoked over both REST and WS.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "method", content = "params", rename_all = "snake_case")]
/// A validated read-only query sent to the runtime.
#[allow(clippy::large_enum_variant)]
pub enum Query {
    /// Product operations shared by HTTP and plugin callers.
    Business(crate::business::BusinessQuery),
    Management(crate::management::ManagementQuery),
    ExtendedSession(crate::extended_sessions::SessionQuery),
    Server(crate::server_control::ServerQuery),
    ReadParts(ReadPartsParams),
    ReadRuns(ReadRunsParams),
    ReadContent(super::content::ReadContentParams),
    ReadContentText(super::content::ReadContentTextParams),
    Health,
    Runtime,
    ListProviders,
    ListProviderModels(ListProviderModelsParams),
    ListSavedProviderAdapterModels(ListSavedProviderAdapterModelsParams),
    ListWorkspaces(ListWorkspacesParams),
    GetWorkspace(GetWorkspaceParams),
    ListSessions(ListSessionsParams),
    GetSession(GetSessionParams),
    GetSessionState(GetSessionParams),
    /// Token and cost accounting for one session.
    GetSessionCost(GetSessionParams),
    /// Every session sharing the tree root, in `(depth, id)` order.
    GetSessionTree(GetSessionParams),
    /// Chat platforms bound to the workspace of one session.
    GetSessionPlatforms(GetSessionParams),
    ListPermissionRules(ListPermissionRulesParams),
    GetPermissionRule(GetPermissionRuleParams),
}

pub use crate::business::BusinessQuery;
pub use crate::extended_sessions::SessionQuery;
pub use crate::management::ManagementQuery;

impl From<BusinessQuery> for Query {
    fn from(query: BusinessQuery) -> Self {
        Self::Business(query)
    }
}
impl From<ManagementQuery> for Query {
    fn from(query: ManagementQuery) -> Self {
        Self::Management(query)
    }
}
impl From<SessionQuery> for Query {
    fn from(query: SessionQuery) -> Self {
        Self::ExtendedSession(query)
    }
}

impl From<crate::server_control::ServerQuery> for Query {
    fn from(request: crate::server_control::ServerQuery) -> Self {
        Self::Server(request)
    }
}

// ─── params ──────────────────────────────────────────────────────────────

/// Parameters for reading transcript parts of a session with optional filtering
/// and detail-section expansion.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct ReadPartsParams {
    pub session_id: i64,
    #[serde(default)]
    pub ids: Vec<i64>,
    #[serde(default)]
    pub run_ids: Vec<i64>,
    #[serde(default)]
    pub cursor: Option<String>,
    #[serde(default)]
    pub limit: Option<u64>,
    #[serde(default)]
    pub sections: Vec<super::live::ToolDetailSection>,
}

/// Parameters for reading paginated run summaries and their child parts.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct ReadRunsParams {
    pub session_id: i64,
    #[serde(default)]
    pub cursor: Option<String>,
    #[serde(default)]
    pub limit: Option<u64>,
    #[serde(default)]
    pub part_limit: Option<u64>,
    #[serde(default)]
    pub sections: Vec<super::live::ToolDetailSection>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// Parameters for listing models of a provider.
pub struct ListProviderModelsParams {
    pub provider_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
/// Parameters for listing saved provider adapter models.
pub struct ListSavedProviderAdapterModelsParams {
    pub provider_id: String,
    #[serde(default)]
    pub adapter_ids: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
/// Parameters for listing workspaces.
pub struct ListWorkspacesParams {
    #[serde(default)]
    pub offset: u64,
    #[serde(default)]
    pub cursor: Option<String>,
    #[serde(default)]
    pub limit: Option<u64>,
    #[serde(default)]
    pub search: Option<String>,
    #[serde(default)]
    pub include_session_count: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// Parameters for fetching a workspace by id.
pub struct GetWorkspaceParams {
    pub workspace_id: i64,
}

/// Predefined filter bucket for listing sessions.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SessionListBucket {
    /// Sessions pinned by the user.
    Pinned,
    /// Sessions marked as favorites.
    Favorite,
    /// Sessions with an active execution in progress.
    Running,
    /// Sessions awaiting user permission or input.
    Attention,
    /// Recently updated sessions.
    Recent,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
/// Parameters for listing sessions.
pub struct ListSessionsParams {
    #[serde(default)]
    pub cursor: Option<String>,
    #[serde(default)]
    pub limit: Option<u64>,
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
    pub search: Option<String>,
    /// Numbered pages may use an offset instead of a cursor.
    #[serde(default)]
    pub offset: u64,
    #[serde(default)]
    pub bucket: Option<SessionListBucket>,
    #[serde(default)]
    pub include_total: bool,
    /// Return only the matching count without loading session resources.
    #[serde(default)]
    pub count_only: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// Parameters for fetching a session by id.
pub struct GetSessionParams {
    pub session_id: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
/// Parameters for listing permission rules.
pub struct ListPermissionRulesParams {
    #[serde(default)]
    pub cursor: Option<String>,
    #[serde(default)]
    pub limit: Option<u64>,
    #[serde(default)]
    pub search: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// Parameters for fetching a permission rule by id.
pub struct GetPermissionRuleParams {
    pub rule_id: i64,
}

impl Query {
    /// The session this read targets, when it is session-scoped.
    ///
    /// Transports use this to fence reach: a plugin may only name the session
    /// its callback belongs to. Declaring it beside the enum means a new
    /// variant cannot silently escape that check.
    pub fn session_id(&self) -> Option<i64> {
        match self {
            Query::Business(query) => query.session_id(),
            Query::Management(query) => query.session_id(),
            Query::ExtendedSession(query) => query.session_id(),
            Query::Server(_) => None,
            Query::Health
            | Query::Runtime
            | Query::ListProviders
            | Query::ListProviderModels(_)
            | Query::ListSavedProviderAdapterModels(_)
            | Query::ListWorkspaces(_)
            | Query::GetWorkspace(_)
            | Query::ListSessions(_)
            | Query::ListPermissionRules(_)
            | Query::GetPermissionRule(_) => None,
            Query::ReadParts(params) => Some(params.session_id),
            Query::ReadRuns(params) => Some(params.session_id),
            Query::ReadContent(params) => Some(params.session_id),
            Query::ReadContentText(params) => Some(params.session_id),
            Query::GetSession(params)
            | Query::GetSessionState(params)
            | Query::GetSessionCost(params)
            | Query::GetSessionTree(params)
            | Query::GetSessionPlatforms(params) => Some(params.session_id),
        }
    }
}

#[cfg(test)]
mod provider_query_contract_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn saved_adapter_probe_defaults_adapter_ids_and_ad_hoc_probe_is_removed() {
        let query: Query = serde_json::from_value(json!({
            "method": "list_saved_provider_adapter_models",
            "params": {"provider_id": "fixture"}
        }))
        .unwrap();
        assert_eq!(
            serde_json::to_value(query).unwrap(),
            json!({
                "method": "list_saved_provider_adapter_models",
                "params": {"provider_id": "fixture", "adapter_ids": []}
            })
        );
        assert!(
            serde_json::from_value::<Query>(json!({
                "method": "list_provider_adapter_models",
                "params": {"base_url": "https://example.test", "adapter_ids": ["anthropic"]}
            }))
            .is_err()
        );
    }
}
