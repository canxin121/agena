//! Plugin transport abstraction with JSON dispatch and typed tool invocation.

pub mod cdylib;
pub mod http;
pub mod initialization;
pub mod inproc;
pub mod quiescent;
mod request;
pub mod stdio;

#[cfg(test)]
mod cancellation_tests;

#[cfg(feature = "wasm")]
pub mod wasm;

use std::sync::Arc;

use async_trait::async_trait;

use crate::error::TransportError;
use crate::sdk::host_api::HostClient;
use crate::sdk::rpc::{ErrorObject, method};
use crate::sdk::{PluginError, ToolInvokeInput, ToolInvokeOutput, ToolStreamChunk, ToolStreamEnd};

pub(super) fn plugin_error_from_rpc(error: ErrorObject, context: &str) -> PluginError {
    PluginError::from_rpc_error(error, context)
}

/// Handle to a streaming tool execution.
pub struct ToolStreamHandle {
    /// Unique identifier correlating stream chunks and terminal events.
    pub stream_id: String,
    /// Receiver yielding incremental tool output chunks.
    pub chunks: tokio::sync::mpsc::Receiver<ToolStreamChunk>,
    /// Oneshot receiver delivering the terminal stream summary or error.
    pub end: tokio::sync::oneshot::Receiver<Result<ToolStreamEnd, PluginError>>,
}

#[async_trait]
/// Transport used by the plugin host to talk to a plugin.
pub trait PluginTransport: Send + Sync + 'static {
    /// Run the plugin's `meta/init` handshake using replayable `initialization` data.
    async fn initialize(
        &self,
        initialization: initialization::PluginInitialization,
    ) -> Result<crate::sdk::InitOutcome, TransportError> {
        initialization.initialize(self).await
    }

    /// Send a JSON-RPC request for `method` with `params` and await the JSON result.
    async fn dispatch(
        &self,
        method: &str,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, TransportError>;

    /// Invoke a unary tool. Transports with a local dispatcher can pass the
    /// typed input and output directly. RPC transports use the wire envelope.
    async fn invoke_tool(
        &self,
        input: ToolInvokeInput,
    ) -> Result<ToolInvokeOutput, TransportError> {
        let params = serde_json::to_value(input)
            .map_err(|error| TransportError::Plugin(PluginError::invalid_params_error(&error)))?;
        let value = self.dispatch(method::HOOK_TOOL_INVOKE, params).await?;
        serde_json::from_value(value)
            .map_err(|error| TransportError::Plugin(crate::schema::output_contract_error(error)))
    }

    /// Send a fire-and-forget JSON-RPC notification (defaulting to `dispatch` and discarding the result).
    async fn notify(&self, method: &str, params: serde_json::Value) -> Result<(), TransportError> {
        let _ = self.dispatch(method, params).await?;
        Ok(())
    }

    /// Attach a scoped [`HostClient`] callback handle to this transport.
    async fn attach_host(&self, _host: Arc<dyn HostClient>) -> Result<(), TransportError> {
        Ok(())
    }

    /// Attach the logical host that owns this transport. Process transports
    /// also rebind their callback router and lifecycle status projection.
    async fn bind_host(
        &self,
        host: Arc<crate::host::HostHandle>,
        scope: Arc<crate::effect_scope::PluginEffectScope>,
    ) -> Result<(), TransportError> {
        self.attach_host(host.scoped_host_client_for_scope(scope.plugin_id().to_string(), scope))
            .await
    }

    /// A planning hint only. The actual handoff must recheck this condition.
    async fn can_reuse(&self, owner: &Arc<crate::effect_scope::PluginEffectScope>) -> bool {
        owner.is_accepting()
    }

    /// Create a successor binding without invalidating this generation.
    /// The returned transport owns its own shutdown boundary even when physical
    /// IO is shared. `None` opts into the historical destructive handoff below;
    /// a supported fork that fails must return an error instead of falling back.
    async fn fork_host(
        &self,
        _host: Arc<crate::host::HostHandle>,
        _scope: Arc<crate::effect_scope::PluginEffectScope>,
        _previous_scope: Arc<crate::effect_scope::PluginEffectScope>,
        _initialization: initialization::PluginInitialization,
    ) -> Result<Option<Arc<dyn PluginTransport>>, TransportError> {
        Ok(None)
    }

    /// Start owned cleanup for an unfinished fork synchronously. Awaited
    /// shutdown still joins the same operation and reports its outcome.
    fn abandon_host_fork(&self) {}

    /// Transfer a running transport and its future restart inputs together.
    /// False means that no handoff started and the caller must prepare a new
    /// transport. This does not invoke init again in the current process.
    async fn try_rebind_host(
        &self,
        host: Arc<crate::host::HostHandle>,
        scope: Arc<crate::effect_scope::PluginEffectScope>,
        previous_scope: Arc<crate::effect_scope::PluginEffectScope>,
        _initialization: initialization::PluginInitialization,
    ) -> Result<bool, TransportError> {
        if !self.can_reuse(&previous_scope).await {
            return Ok(false);
        }
        self.bind_host(host, scope).await?;
        Ok(true)
    }

    /// Start a streaming tool invocation if supported by this transport, returning `Ok(None)` otherwise.
    async fn invoke_stream(
        &self,
        _input: ToolInvokeInput,
    ) -> Result<Option<ToolStreamHandle>, TransportError> {
        Ok(None)
    }

    /// Deliver an out-of-band stream event (e.g. HTTP callback chunk/end/error) to this transport.
    async fn ingest_stream_event(
        &self,
        _method: &str,
        _params: serde_json::Value,
    ) -> Result<bool, TransportError> {
        Ok(false)
    }

    /// Graceful terminal lifecycle boundary. Implementations that need to
    /// stop admission and await in-flight work atomically may override this;
    /// the default preserves the historical shutdown-hook then close order.
    async fn shutdown(&self) -> Result<(), TransportError> {
        let dispatch_error = self
            .dispatch(
                crate::sdk::rpc::method::META_SHUTDOWN,
                serde_json::Value::Object(Default::default()),
            )
            .await
            .err();
        let close_result = self.close().await;
        match (dispatch_error, close_result) {
            (None, result) => result,
            (Some(dispatch_error), Ok(())) => Err(dispatch_error),
            (Some(dispatch_error), Err(close_error)) => {
                tracing::error!(
                    diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                        "close plugin transport after shutdown dispatch failure",
                        &close_error,
                    ),
                    "plugin transport close also failed; returning the primary shutdown dispatch error"
                );
                Err(dispatch_error)
            }
        }
    }

    /// Release underlying OS resources, sockets, or child processes immediately.
    async fn close(&self) -> Result<(), TransportError> {
        Ok(())
    }
}
