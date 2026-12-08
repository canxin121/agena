//! Session-facing application services and state.

use crate::{Application, ApplicationError};
use agena_api::resource::{
    PermissionReply, PermissionReplyKind, PermissionScope, RunOptions, UserInputReply,
    UserInputReplyKind,
};
use agena_domain::{
    ComposerDocument, SessionSummary, UserInputReplyKind as DomainUserInputReplyKind,
};
use agena_runtime::{
    SessionExecutionReplyRequest, SessionExecutionRequest, SessionPermissionReplyRequest,
    SessionRunOptions, SessionUserRunRequest,
};

/// Projects a storage `SessionSummary` into an API `SessionResource`.
pub fn session_resource_from_summary(
    summary: SessionSummary,
) -> agena_api::resource::SessionResource {
    crate::service::sessions::session_resource_from_summary(summary)
}

/// Builds a runtime user-input reply request for a session interaction.
pub async fn session_user_input_reply_request(
    state: &Application,
    session_id: i64,
    options: RunOptions,
    reply: UserInputReply,
) -> Result<SessionExecutionReplyRequest<agena_domain::UserInputReply>, ApplicationError> {
    session_execution_reply_request(
        state,
        session_id,
        options,
        agena_domain::UserInputReply {
            request_id: reply.request_id,
            kind: match reply.kind {
                UserInputReplyKind::Submit => DomainUserInputReplyKind::Submit,
                UserInputReplyKind::Cancel => DomainUserInputReplyKind::Cancel,
                UserInputReplyKind::Timeout => DomainUserInputReplyKind::Timeout,
            },
            answers: reply.answers,
            reason: reply.reason,
        },
    )
    .await
}

/// Resolves effective provider, model, and execution options for a session run.
pub async fn resolve_session_run_options(
    state: &Application,
    session_id: i64,
    request: RunOptions,
) -> Result<SessionRunOptions, ApplicationError> {
    let session_services = state.session_execution_services()?;
    state
        .service()
        .resolve_run_options(
            state.provider_catalog().as_ref(),
            session_services.execution_control.as_ref(),
            session_id,
            request,
        )
        .await
}

/// Builds a runtime execution request for a session.
pub async fn session_execution_request(
    state: &Application,
    session_id: i64,
    request: RunOptions,
) -> Result<SessionExecutionRequest, ApplicationError> {
    Ok(SessionExecutionRequest::new(
        session_id,
        resolve_session_run_options(state, session_id, request).await?,
    ))
}

/// Builds a typed execution reply request targeting a pending session interaction.
pub async fn session_execution_reply_request<T>(
    state: &Application,
    session_id: i64,
    options: RunOptions,
    reply: T,
) -> Result<SessionExecutionReplyRequest<T>, ApplicationError> {
    Ok(SessionExecutionReplyRequest::new(
        session_id,
        resolve_session_run_options(state, session_id, options).await?,
        reply,
    ))
}

fn permission_reply_from_wire(value: PermissionReply) -> agena_domain::PermissionReply {
    agena_domain::PermissionReply {
        request_id: value.request_id,
        kind: match value.kind {
            PermissionReplyKind::AllowOnce => agena_domain::PermissionReplyKind::AllowOnce,
            PermissionReplyKind::AllowAlways => agena_domain::PermissionReplyKind::AllowAlways,
            PermissionReplyKind::DenyOnce => agena_domain::PermissionReplyKind::DenyOnce,
            PermissionReplyKind::DenyAlways => agena_domain::PermissionReplyKind::DenyAlways,
            PermissionReplyKind::AutoApprove => agena_domain::PermissionReplyKind::AutoApprove,
        },
        reason: value.reason,
        scope: value.scope.map(|scope| match scope {
            PermissionScope::Session => agena_domain::PermissionScope::Session,
            PermissionScope::Workspace => agena_domain::PermissionScope::Workspace,
            PermissionScope::Global => agena_domain::PermissionScope::Global,
        }),
    }
}

/// Builds a runtime permission-decision reply request for a session interaction.
pub async fn session_permission_reply_request(
    state: &Application,
    session_id: i64,
    options: RunOptions,
    reply: PermissionReply,
    source: Option<String>,
) -> Result<SessionPermissionReplyRequest, ApplicationError> {
    Ok(SessionPermissionReplyRequest::new(
        session_id,
        resolve_session_run_options(state, session_id, options).await?,
        permission_reply_from_wire(reply),
        source,
    ))
}

/// Builds a runtime user-message submission request for a session.
pub async fn session_user_run_request(
    state: &Application,
    session_id: i64,
    options: RunOptions,
    document: ComposerDocument,
) -> Result<SessionUserRunRequest, ApplicationError> {
    validate_session_input(&document, state.service().is_acp_scope())?;
    // Every locally authenticated surface reaches the application through the
    // instance token, so an input built here is instance-operator input. Chat
    // adapters never use this path; they supply their own verified author.
    let author = agena_domain::MessageAuthor::instance_operator();
    let origin = agena_domain::MessageOrigin {
        platform: agena_domain::Platform::local(agena_domain::LocalSurface::Api),
        conversation: session_id.to_string(),
        kind: agena_domain::ConversationKind::Direct,
        thread: None,
    };
    Ok(SessionUserRunRequest::new(
        session_id,
        resolve_session_run_options(state, session_id, options).await?,
        document,
    )
    .with_identity(Some(author), Some(origin)))
}

/// Validates a composer input document before submitting it to a session.
pub fn validate_input_document(document: &ComposerDocument) -> Result<(), ApplicationError> {
    validate_session_input(document, false)
}

pub(crate) fn validate_session_input(
    document: &ComposerDocument,
    acp: bool,
) -> Result<(), ApplicationError> {
    use agena_domain::{ActivityPayload, ComposerNode, ResourceReference};

    if document.is_empty() {
        return Err(ApplicationError::bad_request(
            "The message must contain text or an attachment.",
        ));
    }
    let mut resources = 0usize;
    let mut skills = 0usize;
    for node in &document.0 {
        let ComposerNode::Activity { activity } = node else {
            continue;
        };
        match &activity.payload {
            ActivityPayload::Resource(resource) => {
                resources = resources.saturating_add(1);
                if resource.delivery == agena_domain::ResourceDelivery::ModelInput {
                    let supported = match &resource.reference {
                        ResourceReference::WorkspacePath { .. } => true,
                        ResourceReference::Artifact { uri, .. } => {
                            uri.starts_with("agena:media:v1:")
                        }
                        ResourceReference::Url { url } => {
                            acp && url.starts_with(agena_domain::ACP_INLINE_ATTACHMENT_PREFIX)
                        }
                        _ => false,
                    };
                    if resource.kind == agena_domain::ResourceKind::Directory || !supported {
                        return Err(ApplicationError::bad_request(
                            "send-to-model resources must be explicit workspace files or session-owned immutable attachments; directories, URLs and foreign provider IDs remain references",
                        ));
                    }
                }

                match &resource.reference {
                    ResourceReference::Artifact { sha256, uri }
                        if sha256.trim().is_empty() || uri.trim().is_empty() =>
                    {
                        return Err(ApplicationError::bad_request(
                            "The artifact attachment is incomplete.",
                        ));
                    }
                    ResourceReference::WorkspacePath { path } if path.trim().is_empty() => {
                        return Err(ApplicationError::bad_request(
                            "The workspace attachment needs a file path.",
                        ));
                    }
                    ResourceReference::WorkspacePath { path }
                        if !valid_workspace_attachment_path(path) =>
                    {
                        return Err(ApplicationError::bad_request(
                            "The attachment path must be a normalized workspace-relative path or a managed upload/artifact path.",
                        ));
                    }
                    ResourceReference::Url { url } if url.trim().is_empty() => {
                        return Err(ApplicationError::bad_request(
                            "The URL attachment needs a URL.",
                        ));
                    }
                    ResourceReference::ProviderFile {
                        provider_id,
                        file_id,
                    } if provider_id.trim().is_empty() || file_id.trim().is_empty() => {
                        return Err(ApplicationError::bad_request(
                            "The provider attachment is incomplete.",
                        ));
                    }
                    _ => {}
                }
            }
            ActivityPayload::SkillReference(skill) => {
                skills = skills.saturating_add(1);
                if skill.external_agent.is_some() {
                    if !acp
                        || !agena_domain::ExternalAgentCommand::accepts_name(&skill.name)
                        || skill.skill_id.is_some()
                    {
                        return Err(ApplicationError::bad_request(
                            "The native Skill reference requires an ACP session and a valid Skill name.",
                        ));
                    }
                    continue;
                }
                if skill.name.trim().is_empty()
                    || skill.content_hash.trim().is_empty()
                    || skill.source.trim().is_empty()
                {
                    return Err(ApplicationError::bad_request(
                        "The skill reference is incomplete.",
                    ));
                }
            }
            ActivityPayload::TextArtifact(artifact) => {
                if artifact.text.is_empty() {
                    return Err(ApplicationError::bad_request(
                        "The text attachment cannot be empty.",
                    ));
                }
            }
            _ => {
                return Err(ApplicationError::bad_request(
                    "This activity type cannot be sent as message input.",
                ));
            }
        }
    }
    if resources > 8 {
        return Err(ApplicationError::bad_request(
            "A message cannot contain more than 8 attachments.",
        ));
    }
    if skills > 8 {
        return Err(ApplicationError::bad_request(
            "The skill references exceed the per-message limit.",
        ));
    }
    Ok(())
}

/// This validates the reference format, not authority to read the file. The
/// session manager resolves the canonical target against the active workspace
/// and its managed attachment roots, then applies read permission before I/O.
fn valid_workspace_attachment_path(raw: &str) -> bool {
    use path_clean::PathClean as _;
    use std::path::{Component, Path};

    let path = Path::new(raw);
    if path.clean().as_os_str() != path.as_os_str() {
        return false;
    }
    if !path.is_absolute() {
        return path
            .components()
            .all(|part| matches!(part, Component::Normal(_)));
    }
    let layout = agena_storage_layout::StorageLayout::current();
    let session_roots = layout.root().join("session-assets");
    if let Ok(relative) = path.strip_prefix(&session_roots) {
        let mut parts = relative.components();
        let Some(Component::Normal(id)) = parts.next() else {
            return false;
        };
        if id
            .to_str()
            .and_then(|id| id.parse::<i64>().ok())
            .is_none_or(|id| id <= 0)
        {
            return false;
        }
        let Some(Component::Normal(bucket)) = parts.next() else {
            return false;
        };
        if bucket != "uploads" && bucket != "artifacts" {
            return false;
        }
        let remaining: Vec<_> = parts.collect();
        return !remaining.is_empty()
            && remaining
                .iter()
                .all(|part| matches!(part, Component::Normal(_)));
    }
    let workspace_roots = layout.root().join("workspaces");
    let Ok(relative) = path.strip_prefix(&workspace_roots) else {
        return false;
    };
    let mut parts = relative.components();
    let Some(Component::Normal(key)) = parts.next() else {
        return false;
    };
    let Some(key) = key.to_str() else {
        return false;
    };
    if key.len() != 64 || !key.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return false;
    }
    let Some(Component::Normal(bucket)) = parts.next() else {
        return false;
    };
    if bucket != "uploads" && bucket != "artifacts" {
        return false;
    }
    let mut remaining = parts.peekable();
    remaining.peek().is_some() && remaining.all(|part| matches!(part, Component::Normal(_)))
}

#[cfg(test)]
mod immutable_attachment_input_tests {
    use super::*;
    fn document(reference: serde_json::Value) -> ComposerDocument {
        serde_json::from_value(serde_json::json!([{
            "type":"activity", "activity":{
                "id":uuid::Uuid::new_v4().to_string(),
                "payload":{"activity_type":"resource","delivery":"model_input","kind":"image",
                    "reference":reference,"name":"向日葵.png","media_type":"image/png"}
            }
        }]))
        .unwrap()
    }
    #[test]
    fn queued_immutable_attachments_reach_the_session_ownership_check() {
        let doc = document(
            serde_json::json!({"reference_type":"artifact","uri":"agena:media:v1:abcd","sha256":"a".repeat(64)}),
        );
        assert!(validate_input_document(&doc).is_ok());
    }
    #[test]
    fn allowing_frozen_attachments_does_not_allow_remote_or_foreign_provider_inputs() {
        for reference in [
            serde_json::json!({"reference_type":"url","url":"https://example.org/image.png"}),
            serde_json::json!({"reference_type":"artifact","uri":"file:///private.png","sha256":"a".repeat(64)}),
        ] {
            assert!(validate_input_document(&document(reference)).is_err());
        }
    }
}
