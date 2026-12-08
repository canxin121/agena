//! Core plugin contract: `Plugin`, `PluginSettings`, lifecycle, and tool streaming.

use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use async_trait::async_trait;
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::error::{PluginError, Result};
use crate::hooks::*;
use crate::host_api::HostClient;
use crate::identity::PluginKey;
use crate::manifest::PluginManifest;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
/// Context passed to a plugin at initialization.
pub struct InitContext {
    /// Version string of the running Agena host.
    pub agena_version: String,
    /// Active workspace root directory for the host or session.
    pub workspace_root: PathBuf,
    /// Canonical `namespace.plugin` identity assigned to this plugin instance.
    pub plugin_id: PluginKey,
    /// Optional callback URL for HTTP plugins (host's bidirectional endpoint).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_callback_url: Option<String>,
    /// Bearer token the plugin must use when calling back into the host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_callback_token: Option<String>,
    /// Plugin-owned settings sourced from `plugins.list.<id>.settings`.
    #[serde(default)]
    pub settings: serde_json::Value,
    /// Protocol version both sides agreed on.
    pub protocol_version: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// Outcome of plugin initialization.
pub struct InitOutcome {
    /// Manifest declared by the plugin after initialization.
    pub manifest: PluginManifest,
    /// Negotiated JSON-RPC protocol version.
    pub protocol_version: u32,
}

impl InitOutcome {
    /// Acknowledge initialization with `manifest` and the SDK's [`crate::rpc::PROTOCOL_VERSION`].
    pub fn ack(manifest: PluginManifest) -> Self {
        Self {
            manifest,
            protocol_version: crate::rpc::PROTOCOL_VERSION,
        }
    }
}

#[derive(Debug)]
/// Typed plugin settings with deferred access.
pub struct PluginSettings<T> {
    value: OnceLock<T>,
}

impl<T> Default for PluginSettings<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> PluginSettings<T> {
    /// Create an uninitialized settings cell.
    pub const fn new() -> Self {
        Self {
            value: OnceLock::new(),
        }
    }

    /// Return a reference to the initialized settings value, or `None` if not yet set.
    pub fn get(&self) -> Option<&T> {
        self.value.get()
    }

    /// Return a reference to the initialized settings value, panicking with `message` if unset.
    pub fn expect(&self, message: &str) -> &T {
        self.value.get().expect(message)
    }

    /// Store `value` once, returning an internal [`PluginError`] with `already` if already set.
    pub fn set(&self, value: T, already: impl Into<String>) -> Result<()> {
        self.value
            .set(value)
            .map_err(|_| PluginError::internal(already.into()))
    }
}

impl<T> PluginSettings<T>
where
    T: Default + DeserializeOwned,
{
    /// Deserialize `input` (defaulting empty/null payloads) and store the resulting settings once.
    pub fn set_from_json(
        &self,
        input: serde_json::Value,
        invalid: impl AsRef<str>,
        already: impl Into<String>,
    ) -> Result<()> {
        let value = crate::macro_support::parse_defaulted_settings(input, invalid.as_ref())?;
        self.set(value, already)
    }
}

/// The trait every plugin implements. Every method has a default no-op body so
/// you only fill in the hooks you care about. Add `#[async_trait::async_trait]`.
#[async_trait]
pub trait Plugin: Send + Sync + 'static {
    /// Return the static or initialized [`PluginManifest`] describing this plugin's
    /// identity, tools, hooks, commands, services, and UI contributions.
    fn manifest(&self) -> PluginManifest;

    /// Initialize the plugin with host context and a [`HostClient`] handle.
    ///
    /// Runs before `application_ready`; use `init` to parse settings and prepare
    /// local registries, and defer business-dependent background startup to
    /// [`Plugin::application_ready`].
    async fn init(&self, _ctx: InitContext, _host: Arc<dyn HostClient>) -> Result<InitOutcome> {
        Ok(InitOutcome::ack(self.manifest()))
    }

    /// Called after the shared application API is attached and after each
    /// published runtime generation. Subscribe to `application.ready` and put
    /// business-dependent startup here; `init` prepares configuration/registries.
    /// Retained instances should make their background startup idempotent.
    async fn application_ready(&self) -> Result<()> {
        Ok(())
    }

    /// Gracefully tear down plugin resources before the host unloads or stops the plugin.
    async fn shutdown(&self) -> Result<()> {
        Ok(())
    }

    // -------- tool execution --------
    /// Intercept a tool call before execution to inspect, modify arguments, or block it.
    async fn tool_execute_before(
        &self,
        _input: ToolBeforeInput,
    ) -> Result<Option<ToolBeforePatch>> {
        Ok(None)
    }

    /// Inspect or patch a tool call's output after execution completes.
    async fn tool_execute_after(&self, _input: ToolAfterInput) -> Result<Option<ToolAfterPatch>> {
        Ok(None)
    }

    /// Project one raw tool result for the model and/or a human at read time.
    /// Returning `None` delegates to the owning tool renderer and system
    /// fallback. The projection is never persisted.
    async fn tool_render(&self, _input: ToolRenderInput) -> Result<Option<ToolRenderOutput>> {
        Ok(None)
    }

    /// Execute one non-streaming tool invocation owned by this plugin.
    async fn tool_invoke(&self, input: ToolInvokeInput) -> Result<ToolInvokeOutput> {
        Err(crate::error::PluginError::not_implemented(format!(
            "tool_invoke({})",
            input.tool_name
        )))
    }

    /// Streaming variant of [`Plugin::tool_invoke`]. Default implementation
    /// calls `tool_invoke` and emits no intermediate events.
    ///
    /// `sink` lets the plugin push [`ToolStreamChunk`] frames as they are
    /// produced; the host's stream consumer sees them as they arrive. The
    /// returned future MUST eventually resolve, ideally with the same
    /// terminal output as `tool_invoke`.
    async fn tool_invoke_stream(
        &self,
        input: ToolInvokeInput,
        sink: ToolStreamSink,
    ) -> Result<ToolStreamEnd> {
        let stream_id = sink.stream_id().to_string();
        let result = self.tool_invoke(input).await?;
        Ok(ToolStreamEnd::from_output(stream_id, result))
    }

    /// Execute one declared slash/palette command owned by this plugin.
    async fn command_invoke(&self, input: CommandInvokeInput) -> Result<CommandResult> {
        Err(crate::error::PluginError::not_implemented(format!(
            "command_invoke({})",
            input.command_id
        )))
    }

    /// Handle one host-routed invocation of a service exported by this plugin.
    /// The host has already verified the consumer import, provider binding,
    /// declared method, and method input contract. The host also validates the
    /// returned value against the method output contract before the consumer
    /// receives it.
    async fn service_invoke(
        &self,
        input: crate::PluginServiceInvokeInput,
    ) -> Result<serde_json::Value> {
        Err(crate::error::PluginError::not_implemented(format!(
            "service_invoke({}@v{}::{})",
            input.service, input.api_version, input.method
        )))
    }

    // -------- chat --------
    /// Inspect or patch an outbound or inbound chat message.
    async fn chat_message(&self, _input: ChatMessageInput) -> Result<Option<ChatMessagePatch>> {
        Ok(None)
    }

    /// Override model sampling and generation parameters before a chat request.
    async fn chat_params(&self, _input: ChatParamsInput) -> Result<Option<ChatParamsPatch>> {
        Ok(None)
    }

    /// Inject or adjust HTTP headers sent to the model provider.
    async fn chat_headers(&self, _input: ChatHeadersInput) -> Result<Option<ChatHeadersPatch>> {
        Ok(None)
    }

    /// Transforms the composed system prompt before model execution (also runs
    /// for ACP sessions when the external agent advertises system-prompt support).
    async fn chat_system_transform(
        &self,
        _input: ChatSystemTransformInput,
    ) -> Result<Option<ChatSystemTransformPatch>> {
        Ok(None)
    }

    // -------- providers --------
    /// Inspect or augment the list of available model providers.
    async fn provider_list(&self, _input: ProviderListInput) -> Result<Option<ProviderListPatch>> {
        Ok(None)
    }

    // -------- notification --------
    /// Observe a host notification broadcast.
    async fn notification(&self, _input: NotificationInput) -> Result<()> {
        Ok(())
    }

    // -------- command & shell --------
    /// Intercept a command invocation before execution to rewrite or block it.
    async fn command_execute_before(
        &self,
        _input: CommandBeforeInput,
    ) -> Result<Option<CommandBeforeResponse>> {
        Ok(None)
    }

    /// Contribute or override environment variables for host-spawned shell processes.
    async fn shell_env(&self, _input: ShellEnvInput) -> Result<Option<ShellEnvPatch>> {
        Ok(None)
    }

    // -------- session lifecycle --------
    /// Observe the start of an agent run before the first model turn.
    async fn pre_run(&self, _input: PreRunInput) -> Result<()> {
        Ok(())
    }

    /// Observe the completion of an agent run after it settles.
    async fn post_run(&self, _input: PostRunInput) -> Result<()> {
        Ok(())
    }

    /// Observe or annotate a newly started conversation session.
    async fn session_start(&self, _input: SessionStartInput) -> Result<Option<SessionStartPatch>> {
        Ok(None)
    }

    /// Observe the end or archival of a conversation session.
    async fn session_end(&self, _input: SessionEndInput) -> Result<()> {
        Ok(())
    }

    // -------- user prompt --------
    /// Inspect, rewrite, or block a user prompt before submission to the agent.
    async fn user_prompt_submit(
        &self,
        _input: UserPromptSubmitInput,
    ) -> Result<Option<UserPromptSubmitPatch>> {
        Ok(None)
    }

    // -------- agent stop --------
    /// Runs when an agent turn is about to stop (in both native and ACP sessions;
    /// returning `continue_with_message` continues on the same active ACP session).
    async fn agent_stop(&self, _input: AgentStopInput) -> Result<Option<AgentStopPatch>> {
        Ok(None)
    }

    // -------- agent cancellation --------
    /// Observe cancellation of an active agent run.
    async fn agent_cancel(&self, _input: AgentCancelInput) -> Result<()> {
        Ok(())
    }

    // -------- tool definition --------
    /// Inspect or modify a tool's schema/description before it is sent to the model.
    async fn tool_definition(
        &self,
        _input: ToolDefinitionInput,
    ) -> Result<Option<ToolDefinitionPatch>> {
        Ok(None)
    }

    // -------- tool failure notification --------
    /// Observe a tool execution failure after the call errors out.
    async fn tool_execute_failure(&self, _input: ToolFailureInput) -> Result<()> {
        Ok(())
    }

    // -------- command after --------
    /// Inspect or patch the result of a command after execution completes.
    async fn command_execute_after(
        &self,
        _input: CommandAfterInput,
    ) -> Result<Option<CommandAfterPatch>> {
        Ok(None)
    }

    // -------- chat messages transform --------
    /// Transform the message history window before a model request is dispatched.
    async fn chat_messages_transform(
        &self,
        _input: ChatMessagesTransformInput,
    ) -> Result<Option<ChatMessagesTransformPatch>> {
        Ok(None)
    }

    // -------- config & session --------
    /// Observe or patch resolved runtime configuration.
    async fn config_resolved(&self, _input: ConfigInput) -> Result<Option<ConfigPatch>> {
        Ok(None)
    }

    /// Inspect or patch an outbound model request before it is sent to the provider.
    async fn model_request_before(
        &self,
        _input: ModelRequestBeforeInput,
    ) -> Result<Option<ModelRequestBeforePatch>> {
        Ok(None)
    }

    /// Observe a completed model request and its usage/response metadata.
    async fn model_request_after(&self, _input: ModelRequestAfterInput) -> Result<()> {
        Ok(())
    }

    /// Inspect a model request error and optionally advise retry or recovery behavior.
    async fn model_request_error(
        &self,
        _input: ModelRequestErrorInput,
    ) -> Result<Option<ModelRequestErrorPatch>> {
        Ok(None)
    }

    /// Guards session compaction before it runs (in ACP sessions, fires on manual
    /// `/agent:compact` turns).
    async fn compaction_before(
        &self,
        _input: CompactionBeforeInput,
    ) -> Result<Option<CompactionBeforePatch>> {
        Ok(None)
    }

    /// Broadcast after compaction settles (including native ACP compactions).
    async fn compaction_after(&self, _input: CompactionAfterInput) -> Result<()> {
        Ok(())
    }

    /// Observe or patch the launch configuration of a child subagent.
    async fn subagent_start(
        &self,
        _input: SubagentStartInput,
    ) -> Result<Option<SubagentStartPatch>> {
        Ok(None)
    }

    /// Broadcast when a child agent or external ACP subagent settles.
    async fn subagent_stop(&self, _input: SubagentStopInput) -> Result<()> {
        Ok(())
    }

    /// Guards interactive tool approval (including ACP `session/request_permission`
    /// prompts for external agent native tools); can veto but never auto-grant.
    async fn permission_request(
        &self,
        _input: PermissionRequestInput,
    ) -> Result<Option<PermissionRequestPatch>> {
        Ok(None)
    }
}

/// Sink passed to [`Plugin::tool_invoke_stream`]. The plugin pushes
/// [`ToolStreamChunk`]s as they are produced; the host fans them out.
///
/// Implementation: thin handle around an `mpsc::Sender<ToolStreamChunk>`.
#[derive(Clone)]
pub struct ToolStreamSink {
    stream_id: String,
    tx: tokio::sync::mpsc::Sender<ToolStreamChunk>,
}

impl ToolStreamSink {
    #[doc(hidden)]
    pub fn new(stream_id: String, tx: tokio::sync::mpsc::Sender<ToolStreamChunk>) -> Self {
        Self { stream_id, tx }
    }

    /// Return the unique stream identifier assigned to this tool invocation.
    pub fn stream_id(&self) -> &str {
        &self.stream_id
    }

    /// Push one [`ToolStreamChunk`] frame to the host stream consumer.
    pub async fn chunk(&self, chunk: ToolStreamChunk) {
        if let Err(error) = self.tx.send(chunk).await {
            tracing::debug!(
                stream_id = %self.stream_id,
                diagnostic = %error,
                "plugin tool stream chunk receiver was dropped"
            );
        }
    }

    /// Convenience: push a text delta without a payload patch.
    pub async fn text(&self, delta: impl Into<String>) {
        if let Err(error) = self
            .tx
            .send(ToolStreamChunk {
                stream_id: self.stream_id.clone(),
                payload: agena_domain::ContentInput::Text { text: delta.into() },
            })
            .await
        {
            tracing::debug!(
                stream_id = %self.stream_id,
                diagnostic = %error,
                "plugin tool text stream receiver was dropped"
            );
        }
    }
}

#[cfg(test)]
mod application_ready_tests {
    use crate::{HookSubscription, Plugin, Result};
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Default)]
    struct ReadyProbe {
        calls: AtomicUsize,
    }

    #[crate::agena_plugin(
        namespace = "test",
        name = "application-ready",
        version = "1.0.0",
        summary = "Application readiness test plugin"
    )]
    impl ReadyProbe {
        #[hook(
            application.ready,
            summary = "Activate application work",
            help = "Runs after the shared application backend is available."
        )]
        async fn activate(&self) -> Result<()> {
            self.calls.fetch_add(1, Ordering::Relaxed);
            Ok(())
        }
    }

    #[tokio::test]
    async fn ready_macro_declares_and_dispatches_the_lifecycle_hook() {
        let plugin = ReadyProbe::default();
        let manifest = plugin.manifest();
        assert!(manifest.hooks.contains(HookSubscription::APPLICATION_READY));
        assert!(
            manifest
                .hook_handlers
                .iter()
                .any(|handler| handler.event == "application.ready")
        );
        plugin.application_ready().await.unwrap();
        plugin.application_ready().await.unwrap();
        assert_eq!(plugin.calls.load(Ordering::Relaxed), 2);
    }
}
