//! Trusted integration dispatch into an existing session's native FIFO.
//! The dispatcher validates the bounded grant; external content is never a
//! direct user message and cannot supply user-quote authority to tools.
use super::*;

impl SessionManager {
    /// Submits an external integration instruction into a session and starts execution.
    pub fn submit_integration_instruction<'a>(
        &'a self,
        target: i64,
        key: &'a str,
        binding_id: &'a str,
        epoch: i64,
        text: &'a str,
    ) -> futures_util::future::BoxFuture<'a, Result<ExecutionView, AppError>> {
        Box::pin(self.submit_integration_instruction_boxed(target, key, binding_id, epoch, text))
    }

    async fn submit_integration_instruction_boxed(
        &self,
        target: i64,
        key: &str,
        binding_id: &str,
        epoch: i64,
        text: &str,
    ) -> Result<ExecutionView, AppError> {
        if text.trim().is_empty() || text.len() > 32768 {
            return Err(AppError::Config(
                "integration instruction exceeds its bounded input contract".into(),
            ));
        }
        self.verify_channel_session(target).await?;
        if self.is_reserved_bot_session(target).await? {
            return Err(AppError::Config(
                "operator Bot cannot be an automated execution target".into(),
            ));
        }
        let session = session_id(target)?;
        let dispatch = self.session_dispatch(session);
        let _submission = dispatch.submission.lock().await;
        self.require_writable_bot_history(target).await?;
        let configuration = self
            .kernel()
            .reader
            .configuration(session)
            .await
            .map_err(kernel_error)?;
        if configuration.external_agent.is_some() {
            return Err(AppError::Config(
                "External agent sessions require interactive user input.".into(),
            ));
        }
        if configuration.relation_kind.is_subagent()
            || configuration.agent.is_some()
            || configuration.conversation.is_some()
            || configuration
                .channel_authority
                .as_ref()
                .is_some_and(|a| a.actor != "@service")
        {
            return Err(AppError::Config(
                "automation requires an ordinary project or authorized channel service session"
                    .into(),
            ));
        }
        let metadata = self
            .kernel()
            .reader
            .metadata(session)
            .await
            .map_err(kernel_error)?;
        if metadata.workspace_id.is_none() {
            return Err(AppError::Config(
                "automation requires an explicit project session; select one in /integrations"
                    .into(),
            ));
        }
        self.restore_queued_executions(session).await?;
        let mut options = self
            .options_for_session(session, &metadata.selection.clone().unwrap_or_default())
            .await?;
        self.prepare_options(session, &mut options).await?;
        if metadata.selection.is_none() {
            self.update_session_selection(target, options.clone())
                .await?;
        }
        let permit = self.reserve_execution()?;
        let payload = serde_json::json!({"kind":"integration_instruction","binding_id":binding_id,"epoch":epoch,"text":text});
        let command = request_key("integration-instruction", key);
        let execution = persist(|| {
            self.kernel().executor.deliver_control_notice(
                command,
                session,
                key.into(),
                payload.clone(),
                text.into(),
            )
        })
        .await
        .map_err(kernel_error)?
        .value;
        if matches!(
            execution.phase,
            ExecutionPhase::Queued | ExecutionPhase::Running
        ) {
            self.supervise(execution.clone(), options, false, permit)
                .await?;
        }
        Ok(execution)
    }

    /// Collects the completed execution result formatted for an external integration caller.
    pub fn integration_execution_result(
        &self,
        id: i64,
        execution: ExecutionId,
        generation: AttemptGeneration,
    ) -> futures_util::future::BoxFuture<'_, Result<Option<String>, AppError>> {
        Box::pin(self.integration_execution_result_boxed(id, execution, generation))
    }

    async fn integration_execution_result_boxed(
        &self,
        id: i64,
        execution: ExecutionId,
        generation: AttemptGeneration,
    ) -> Result<Option<String>, AppError> {
        self.final_execution_text(session_id(id)?, execution, Some(generation), 24 * 1024)
            .await
    }
}
