//! Durable persistence for ACP conversation-level permissions.
//!
//! Live ACP views run in an in-memory SQLite kernel (`open_acp_kernel()`),
//! while durable workspace/global state lives in `acp_workspace_source`.
//! Storing per-conversation ACP permissions and session-scoped approval rules
//! in `acp_workspace_source.instance_state` (`agena_server_state`) lets ACP
//! conversations keep their permission policy and remembered session rules
//! across server restarts and history re-opens without modifying the SQLite
//! schema baseline.

use std::collections::BTreeSet;
use std::path::PathBuf;

use agena_domain::{ExternalAgent, PermissionConfig, PermissionMode, PermissionScope};
use agena_prompt_layers::PromptLayer;
use agena_storage::{
    PermissionRuleBatchScope, PermissionRuleListQuery, PermissionRuleRecord,
    PermissionRuleRepository, PermissionRuleRepositoryError, PersistedPermissionRule,
    instance_state::InstanceStateError,
    kernel::{MetadataChange, RequestId, SessionConfigurationChange, SessionId},
};
use sha2::Digest;

use super::{SessionManager, kernel_error, persist, session_id};
use crate::AppError;

const ACP_SESSION_PERMISSION_KEY_PREFIX: &str = "acp-session-permission/";
const ACP_SESSION_PERMISSION_SCHEMA_VERSION: u32 = 1;
const ACP_PERMISSION_RETRY_DELAYS_MS: &[u64] = &[10, 25, 50, 100];

fn is_transient_sqlite_error(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("database is locked")
        || lower.contains("database is busy")
        || lower.contains("sqlite_busy")
        || lower.contains("sqlite_locked")
}

async fn retry_instance_state<T, F, Fut>(mut op: F) -> Result<T, InstanceStateError>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T, InstanceStateError>>,
{
    let mut attempt = 0;
    loop {
        match op().await {
            Ok(value) => return Ok(value),
            Err(InstanceStateError::Backend(message))
                if attempt < ACP_PERMISSION_RETRY_DELAYS_MS.len()
                    && is_transient_sqlite_error(&message) =>
            {
                tokio::time::sleep(std::time::Duration::from_millis(
                    ACP_PERMISSION_RETRY_DELAYS_MS[attempt],
                ))
                .await;
                attempt += 1;
            }
            Err(error) => return Err(error),
        }
    }
}

async fn retry_permission_rules<T, F, Fut>(mut op: F) -> Result<T, PermissionRuleRepositoryError>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T, PermissionRuleRepositoryError>>,
{
    let mut attempt = 0;
    loop {
        match op().await {
            Ok(value) => return Ok(value),
            Err(PermissionRuleRepositoryError::Backend(message))
                if attempt < ACP_PERMISSION_RETRY_DELAYS_MS.len()
                    && is_transient_sqlite_error(&message) =>
            {
                tokio::time::sleep(std::time::Duration::from_millis(
                    ACP_PERMISSION_RETRY_DELAYS_MS[attempt],
                ))
                .await;
                attempt += 1;
            }
            Err(error) => return Err(error),
        }
    }
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize, PartialEq)]
struct PersistedAcpSessionPermissions {
    version: u32,
    workspace_id: i64,
    agent: String,
    native_id: String,
    #[serde(default, skip_serializing_if = "PermissionConfig::is_empty")]
    permission: PermissionConfig,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    permission_profile: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    session_rules: Vec<PersistedAcpSessionRule>,
    #[serde(default, skip_serializing_if = "PromptLayer::is_empty")]
    prompts: PromptLayer,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    profile: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    external_agent_directories: Vec<PathBuf>,
}

impl PersistedAcpSessionPermissions {
    fn is_empty(&self) -> bool {
        self.permission.is_empty()
            && self.permission_profile.is_none()
            && self.session_rules.is_empty()
            && self.prompts.is_empty()
            && self.profile.is_none()
            && self.external_agent_directories.is_empty()
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
struct PersistedAcpSessionRule {
    action_key: String,
    mode: PermissionMode,
    source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    operator: Option<String>,
}

pub(super) fn acp_session_permission_state_key(
    workspace_id: i64,
    agent: &ExternalAgent,
    native_id: &str,
) -> String {
    let mut hasher = sha2::Sha256::new();
    hasher.update(workspace_id.to_be_bytes());
    hasher.update([0u8]);
    hasher.update(agent.id().as_bytes());
    hasher.update([0u8]);
    hasher.update(native_id.as_bytes());
    format!(
        "{ACP_SESSION_PERMISSION_KEY_PREFIX}{}",
        hex::encode(hasher.finalize())
    )
}

impl SessionManager {
    /// Persist the current ACP view's session-level permission overlay,
    /// `permission_profile`, and active session-scoped remembered rules into
    /// the durable main database, keyed by `(workspace_id, agent, native_id)`.
    ///
    /// Use this for explicit user mutations (permission edits, rule revokes,
    /// prompt/profile/directory edits), where an empty view removes the record.
    pub(super) async fn sync_persisted_acp_session_permissions(&self, session: SessionId) {
        self.sync_persisted_acp_session_permissions_inner(session, true)
            .await;
    }

    /// Persist non-empty session-level permissions without deleting any already
    /// persisted record when the current in-memory view happens to be empty
    /// (for example during link-bind or pre-reopen safety syncs).
    pub(super) async fn sync_persisted_acp_session_permissions_preserving_existing(
        &self,
        session: SessionId,
    ) {
        self.sync_persisted_acp_session_permissions_inner(session, false)
            .await;
    }

    async fn sync_persisted_acp_session_permissions_inner(
        &self,
        session: SessionId,
        delete_when_empty: bool,
    ) {
        let Some(source) = self.acp_workspace_source.as_ref() else {
            return;
        };
        let Ok(metadata) = super::read_with_busy_retry(session, "acp_permissions_metadata", || {
            self.kernel().reader.metadata(session)
        })
        .await
        else {
            return;
        };
        let Some(workspace_id) = metadata.workspace_id else {
            return;
        };
        let Ok(configuration) =
            super::read_with_busy_retry(session, "acp_permissions_configuration", || {
                self.kernel().reader.configuration(session)
            })
            .await
        else {
            return;
        };
        let Some(agent) = configuration.external_agent.clone() else {
            return;
        };
        let Some(link) = configuration.native_session_link() else {
            return;
        };
        let native_id = link.native_id.trim();
        if native_id.is_empty() {
            return;
        }

        let session_raw = session.get();
        let mut session_rules = match retry_permission_rules(|| {
            self.kernel_runtime
                .permissions
                .resolve_snapshot(Some(session_raw), None)
        })
        .await
        {
            Ok(rules) => rules
                .into_iter()
                .filter(|rule| {
                    rule.scope == PermissionScope::Session
                        && rule.session_id == Some(session_raw)
                        && rule.revoked_at_ms.is_none()
                })
                .map(|rule| PersistedAcpSessionRule {
                    action_key: rule.action_key,
                    mode: rule.mode,
                    source: rule.source,
                    reason: rule.reason,
                    operator: rule.operator,
                })
                .collect::<Vec<_>>(),
            Err(error) => {
                tracing::warn!(
                    session_id = session_raw,
                    %error,
                    "failed to read local ACP session permission rules for persistence"
                );
                return;
            }
        };
        session_rules.sort_by(|left, right| left.action_key.cmp(&right.action_key));

        let record = PersistedAcpSessionPermissions {
            version: ACP_SESSION_PERMISSION_SCHEMA_VERSION,
            workspace_id,
            agent: agent.id().to_owned(),
            native_id: native_id.to_owned(),
            permission: configuration.permission.clone(),
            permission_profile: configuration.permission_profile.clone(),
            session_rules,
            prompts: configuration.prompts.clone(),
            profile: configuration
                .profile
                .clone()
                .filter(|name| !name.trim().is_empty()),
            external_agent_directories: configuration.external_agent_directories.clone(),
        };
        let key = acp_session_permission_state_key(workspace_id, &agent, native_id);
        if record.is_empty() {
            if !delete_when_empty {
                return;
            }
            if let Err(error) =
                retry_instance_state(|| source.instance_state.delete_payload(&key)).await
            {
                tracing::warn!(
                    session_id = session_raw,
                    workspace_id,
                    agent = agent.id(),
                    %error,
                    "failed to remove empty persisted ACP session permissions"
                );
            }
            return;
        }
        let payload = match serde_json::to_string(&record) {
            Ok(payload) => payload,
            Err(error) => {
                tracing::warn!(
                    session_id = session_raw,
                    %error,
                    "failed to serialize persisted ACP session permissions"
                );
                return;
            }
        };
        if let Err(error) =
            retry_instance_state(|| source.instance_state.set_payload(&key, payload.clone())).await
        {
            tracing::warn!(
                session_id = session_raw,
                workspace_id,
                agent = agent.id(),
                %error,
                "failed to persist ACP session permissions"
            );
        }
    }

    pub(super) async fn sync_persisted_acp_session_permissions_by_id(&self, id: i64) {
        if let Ok(session) = session_id(id) {
            self.sync_persisted_acp_session_permissions(session).await;
        }
    }

    /// Restore any durably persisted permissions and session-scoped approval
    /// rules onto a newly opened or replayed ACP view session.
    pub(super) async fn hydrate_persisted_acp_session_permissions(
        &self,
        session: SessionId,
        workspace_id: i64,
        agent: &ExternalAgent,
        native_id: &str,
    ) -> Result<(), AppError> {
        let Some(source) = self.acp_workspace_source.as_ref() else {
            return Ok(());
        };
        let native_id = native_id.trim();
        if native_id.is_empty() {
            return Ok(());
        }
        let key = acp_session_permission_state_key(workspace_id, agent, native_id);
        let payload = match retry_instance_state(|| source.instance_state.get_payload(&key)).await {
            Ok(payload) => payload,
            Err(error) => {
                tracing::warn!(
                    session_id = session.get(),
                    workspace_id,
                    agent = agent.id(),
                    %error,
                    "failed to load persisted ACP session permissions"
                );
                return Err(AppError::PersistenceBusy);
            }
        };
        let Some(payload) = payload.filter(|raw| !raw.trim().is_empty() && raw.trim() != "null")
        else {
            return Ok(());
        };
        let record: PersistedAcpSessionPermissions = match serde_json::from_str(&payload) {
            Ok(record) => record,
            Err(error) => {
                tracing::warn!(
                    session_id = session.get(),
                    workspace_id,
                    agent = agent.id(),
                    %error,
                    "ignoring malformed persisted ACP session permissions record"
                );
                return Ok(());
            }
        };
        if record.workspace_id != workspace_id
            || record.agent != agent.id()
            || record.native_id != native_id
        {
            return Ok(());
        }
        if !record.permission.is_empty()
            || record.permission_profile.is_some()
            || !record.external_agent_directories.is_empty()
        {
            let change = SessionConfigurationChange {
                permission: (!record.permission.is_empty()).then_some(record.permission.clone()),
                permission_profile: record.permission_profile.clone().map(Some),
                external_agent_directories: (!record.external_agent_directories.is_empty())
                    .then_some(record.external_agent_directories.clone()),
                ..Default::default()
            };
            let request = RequestId::new();
            persist(|| {
                self.kernel()
                    .sessions
                    .configure(request, session, change.clone())
            })
            .await
            .map_err(kernel_error)?;
        }
        let persisted_profile = record
            .profile
            .clone()
            .filter(|name| !name.trim().is_empty());
        if !record.prompts.is_empty() || persisted_profile.is_some() {
            let metadata_change = MetadataChange {
                prompts: (!record.prompts.is_empty()).then_some(record.prompts.clone()),
                profile: persisted_profile,
                ..Default::default()
            };
            let request = RequestId::new();
            persist(|| {
                self.kernel()
                    .sessions
                    .update_metadata(request, session, metadata_change.clone())
            })
            .await
            .map_err(kernel_error)?;
        }
        for rule in record.session_rules {
            let persisted = PersistedPermissionRule {
                id: None,
                created_at_ms: None,
                updated_at_ms: None,
                action_key: rule.action_key,
                mode: rule.mode,
                scope: PermissionScope::Session,
                session_id: Some(session.get()),
                workspace_id: None,
                source: rule.source,
                reason: rule.reason,
                operator: rule.operator,
                revoked_at_ms: None,
                revoked_reason: None,
                revoked_by: None,
            };
            if let Err(error) =
                retry_permission_rules(|| self.kernel_runtime.permissions.upsert(&persisted)).await
            {
                tracing::warn!(
                    session_id = session.get(),
                    workspace_id,
                    agent = agent.id(),
                    %error,
                    "failed to hydrate persisted ACP session permission rule"
                );
            }
        }
        Ok(())
    }

    /// Delete any durably persisted ACP conversation permissions when its
    /// underlying native conversation is deleted.
    pub(super) async fn delete_persisted_acp_session_permissions(
        &self,
        workspace_id: i64,
        agent: &ExternalAgent,
        native_id: &str,
    ) {
        let Some(source) = self.acp_workspace_source.as_ref() else {
            return;
        };
        let native_id = native_id.trim();
        if native_id.is_empty() {
            return;
        }
        let key = acp_session_permission_state_key(workspace_id, agent, native_id);
        if let Err(error) = source.instance_state.delete_payload(&key).await {
            tracing::warn!(
                workspace_id,
                agent = agent.id(),
                %error,
                "failed to delete persisted ACP session permissions"
            );
        }
    }
}

/// Permission rule repository facade exposed for ACP HTTP endpoints.
///
/// Mirrors any mutation affecting `PermissionScope::Session` rules on a live
/// ACP view into the durable `agena_server_state` record for that conversation.
pub(super) struct AcpSyncedPermissionRuleRepository {
    manager: SessionManager,
}

impl AcpSyncedPermissionRuleRepository {
    pub(super) fn new(manager: SessionManager) -> Self {
        Self { manager }
    }

    fn inner(&self) -> &dyn PermissionRuleRepository {
        self.manager.kernel_runtime.permissions.as_ref()
    }

    async fn sync_affected_records(&self, records: &[PermissionRuleRecord]) {
        let sessions = records
            .iter()
            .filter(|record| record.scope == "session")
            .filter_map(|record| record.session_id)
            .collect::<BTreeSet<_>>();
        for session in sessions {
            self.manager
                .sync_persisted_acp_session_permissions_by_id(session)
                .await;
        }
    }
}

#[async_trait::async_trait]
impl PermissionRuleRepository for AcpSyncedPermissionRuleRepository {
    async fn list(
        &self,
        query: PermissionRuleListQuery,
    ) -> Result<Vec<PermissionRuleRecord>, PermissionRuleRepositoryError> {
        self.inner().list(query).await
    }

    async fn get(
        &self,
        rule_id: i64,
    ) -> Result<Option<PermissionRuleRecord>, PermissionRuleRepositoryError> {
        self.inner().get(rule_id).await
    }

    async fn upsert(
        &self,
        rule: &PersistedPermissionRule,
    ) -> Result<(PermissionRuleRecord, bool), PermissionRuleRepositoryError> {
        let result = self.inner().upsert(rule).await?;
        self.sync_affected_records(std::slice::from_ref(&result.0))
            .await;
        Ok(result)
    }

    async fn replace(
        &self,
        rule_id: i64,
        rule: &PersistedPermissionRule,
    ) -> Result<Option<PermissionRuleRecord>, PermissionRuleRepositoryError> {
        let previous = self.inner().get(rule_id).await.ok().flatten();
        let updated = self.inner().replace(rule_id, rule).await?;
        let mut affected = Vec::new();
        if let Some(record) = previous {
            affected.push(record);
        }
        if let Some(record) = updated.as_ref() {
            affected.push(record.clone());
        }
        self.sync_affected_records(&affected).await;
        Ok(updated)
    }

    async fn revoke(
        &self,
        rule_id: i64,
        revoked_reason: Option<String>,
        revoked_by: Option<String>,
    ) -> Result<Option<PermissionRuleRecord>, PermissionRuleRepositoryError> {
        let updated = self
            .inner()
            .revoke(rule_id, revoked_reason, revoked_by)
            .await?;
        if let Some(record) = updated.as_ref() {
            self.sync_affected_records(std::slice::from_ref(record))
                .await;
        }
        Ok(updated)
    }

    async fn delete(
        &self,
        rule_id: i64,
    ) -> Result<Option<PermissionRuleRecord>, PermissionRuleRepositoryError> {
        let deleted = self.inner().delete(rule_id).await?;
        if let Some(record) = deleted.as_ref() {
            self.sync_affected_records(std::slice::from_ref(record))
                .await;
        }
        Ok(deleted)
    }

    async fn delete_many(
        &self,
        rule_ids: &[i64],
        scope: PermissionRuleBatchScope,
    ) -> Result<Vec<PermissionRuleRecord>, PermissionRuleRepositoryError> {
        let deleted = self.inner().delete_many(rule_ids, scope).await?;
        self.sync_affected_records(&deleted).await;
        Ok(deleted)
    }

    async fn set_mode_many(
        &self,
        rule_ids: &[i64],
        mode: PermissionMode,
        scope: PermissionRuleBatchScope,
    ) -> Result<Vec<PermissionRuleRecord>, PermissionRuleRepositoryError> {
        let updated = self.inner().set_mode_many(rule_ids, mode, scope).await?;
        self.sync_affected_records(&updated).await;
        Ok(updated)
    }

    async fn resolve(
        &self,
        action_key: &str,
        session_id: Option<i64>,
        workspace_id: Option<i64>,
    ) -> Result<Vec<PersistedPermissionRule>, PermissionRuleRepositoryError> {
        self.inner()
            .resolve(action_key, session_id, workspace_id)
            .await
    }

    async fn resolve_snapshot(
        &self,
        session_id: Option<i64>,
        workspace_id: Option<i64>,
    ) -> Result<Vec<PersistedPermissionRule>, PermissionRuleRepositoryError> {
        self.inner()
            .resolve_snapshot(session_id, workspace_id)
            .await
    }
}
