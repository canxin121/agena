use tokio::sync::{mpsc, oneshot};

use super::*;

pub(in crate::session::manager) type Slot =
    std::sync::Mutex<Option<(ExecutionId, mpsc::Sender<Request>)>>;

pub(in crate::session::manager) enum SteerAttempt {
    Delivered,
    FallbackToNormalSubmit,
}

pub(in crate::session::manager) struct Request {
    pub(super) document: ComposerDocument,
    pub(super) blobs: Vec<agena_storage::kernel::PreparedBlob>,
    pub(super) model: ModelRef,
    pub(super) id: RequestId,
    pub(super) answer: oneshot::Sender<Result<SteerAttempt, AppError>>,
}

impl Request {
    pub(super) fn summary_text(&self) -> String {
        agena_runtime_contracts::part_content::composer_document_summary(&self.document)
    }
}

pub(super) struct Lease {
    dispatch: Arc<SessionDispatch>,
    execution: ExecutionId,
}

impl Drop for Lease {
    fn drop(&mut self) {
        let mut slot = self
            .dispatch
            .external_steering
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if slot.as_ref().is_some_and(|(run, _)| *run == self.execution) {
            slot.take();
        }
    }
}

impl ExternalTurn {
    pub(super) fn offer_steering(&self) -> (Lease, mpsc::Receiver<Request>) {
        let dispatch = self.manager.session_dispatch(self.control.session);
        let (sender, receiver) = mpsc::channel(8);
        let execution = self.control.execution;
        *dispatch
            .external_steering
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some((execution, sender));
        (
            Lease {
                dispatch,
                execution,
            },
            receiver,
        )
    }

    pub(super) async fn record_steer(&self, request: &Request) -> Result<(), AppError> {
        let notice = serde_json::to_string(&agena_runtime_contracts::NoticePart {
            kind: "external_agent_steer".into(),
            summary: request.summary_text(),
            detail: None,
            title: Some("Additional instruction".into()),
        })?;
        persist(|| self.attempt.notice(request.id, notice.clone()))
            .await
            .map_err(kernel_error)?;
        Ok(())
    }
}

impl SessionManager {
    pub(in crate::session::manager) async fn steer_external_agent(
        &self,
        session: SessionId,
        document: &ComposerDocument,
    ) -> Result<SteerAttempt, AppError> {
        super::external_agent::validate_document(document)?;
        let has_activity = document
            .0
            .iter()
            .any(|node| !matches!(node, ComposerNode::Text { .. }));
        if !has_activity {
            let text = document.text();
            if text.trim().is_empty() {
                return Err(AppError::Config(
                    "steering message must not be empty".into(),
                ));
            }
            if text.len() > 64 * 1024 {
                return Ok(SteerAttempt::FallbackToNormalSubmit);
            }
        }
        let Some(agent) = self.external_agent(session).await? else {
            return Ok(SteerAttempt::FallbackToNormalSubmit);
        };
        let dispatch = self.session_dispatch(session);
        let Some(sender) = dispatch
            .external_steering
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .as_ref()
            .map(|(_, sender)| sender.clone())
        else {
            return Ok(SteerAttempt::FallbackToNormalSubmit);
        };
        let steer_id = RequestId::new();
        let state = self.state_for_session(session).await?;
        let context = self
            .execution_context_for_submission(session, &state, None)
            .await?;
        let model = SessionRunOptions::for_external_agent(agent.clone()).model;
        let (document, blobs) = self
            .prepare_user_media_with_state(
                session,
                crate::session::manager::media::MediaTarget::ExternalAgent(agent),
                document.clone(),
                steer_id,
                state,
                Some(context),
            )
            .await?;
        let (answer, response) = oneshot::channel();
        if sender
            .try_send(Request {
                document,
                blobs,
                model,
                id: steer_id,
                answer,
            })
            .is_err()
        {
            return Ok(SteerAttempt::FallbackToNormalSubmit);
        }
        match tokio::time::timeout(std::time::Duration::from_secs(30), response).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Ok(SteerAttempt::FallbackToNormalSubmit),
            Err(_) => Err(AppError::Config(
                "The external agent did not acknowledge the additional instruction in time.".into(),
            )),
        }
    }
}
