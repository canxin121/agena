use std::collections::BTreeSet;

use agena_domain::{ExternalAgentIndexCapabilities, ExternalAgentIndexedSession};

use super::lifecycle::{row_state, session_rows, workspace_row};
use super::*;

const BATCH_METHOD: &str = "_session/batch_get";
const ARCHIVE_METHOD: &str = "_session/archive";
const UNARCHIVE_METHOD: &str = "_session/unarchive";
pub(in crate::session::manager::external_agent) const MAX_BATCH_IDS: usize = 32;

pub(super) fn allowed_request(method: &str) -> bool {
    matches!(
        method,
        "initialize" | "session/list" | BATCH_METHOD | ARCHIVE_METHOD | UNARCHIVE_METHOD
    )
}

fn index_row(row: &Value, cwd: &Path) -> Option<ExternalAgentIndexedSession> {
    let session = workspace_row(row, cwd)?;
    let air = &row["_meta"]["jetbrains"]["air"];
    let state = row_state(row).or_else(|| bounded_string(&air["state"], 64));
    let state_source = state.as_ref().map(|_| "acp".to_owned());
    Some(ExternalAgentIndexedSession {
        session,
        session_id: None,
        archived: air["archived"].as_bool(),
        state,
        state_source,
        model: bounded_string(&air["model"], 512),
        last_prompt_at: bounded_string(&air["lastPromptAt"], 128),
    })
}

impl AcpClient {
    pub(in crate::session::manager::external_agent) async fn open_index(
        _spec: ResolvedExternalAgent,
        _cwd: &Path,
        _cancel: &CancellationToken,
    ) -> Result<Option<(Self, ExternalAgentIndexCapabilities)>, AppError> {
        Ok(None)
    }

    pub(in crate::session::manager::external_agent) async fn batch_indexed(
        &mut self,
        cwd: &Path,
        ids: &[String],
        cancel: &CancellationToken,
    ) -> Result<Vec<ExternalAgentIndexedSession>, AppError> {
        let response = self
            .call(BATCH_METHOD, json!({"sessionIds": ids}), cancel)
            .await?;
        let mut seen = BTreeSet::new();
        Ok(session_rows(&response)?
            .iter()
            .filter_map(|row| index_row(row, cwd))
            .filter(|row| {
                ids.contains(&row.session.native_id) && seen.insert(row.session.native_id.clone())
            })
            .collect())
    }

    pub(in crate::session::manager::external_agent) async fn set_archived_indexed(
        &mut self,
        cwd: &Path,
        native_id: String,
        archived: bool,
        cancel: &CancellationToken,
    ) -> Result<(), AppError> {
        let ids = [native_id];
        let Some(row) = self
            .batch_indexed(cwd, &ids, cancel)
            .await?
            .into_iter()
            .next()
        else {
            return Err(AppError::Config(
                "That native conversation is not listed in this workspace.".into(),
            ));
        };
        if row.archived == Some(archived) {
            return Ok(());
        }
        if matches!(row.state.as_deref(), Some("running" | "requires_action")) {
            return Err(AppError::Config(
                "Finish or stop the native turn before changing its archive state.".into(),
            ));
        }
        let method = if archived {
            ARCHIVE_METHOD
        } else {
            UNARCHIVE_METHOD
        };
        self.call(method, json!({"sessionId": ids[0]}), cancel)
            .await?;
        Ok(())
    }
}
