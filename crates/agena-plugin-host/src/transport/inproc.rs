//! In-process transport. Wraps a concrete `Plugin` impl through the SDK's
//! `PluginDispatcher`, no serialization across process boundaries needed.

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use async_trait::async_trait;

use crate::error::TransportError;
use crate::host::current_plugin_call_completion;
use crate::sdk::cancellation::RequestScope;
use crate::sdk::drivers::dispatch::PluginDispatcher;
use crate::sdk::{
    HostClient, InitOutcome, Plugin, PluginManifest, ToolInvokeInput, ToolInvokeOutput,
};
use crate::transport::{PluginTransport, ToolStreamHandle};

use super::request::run_inprocess_request;

type ManifestTransform = Arc<dyn Fn(&mut PluginManifest) + Send + Sync>;

/// In-process plugin transport.
pub struct InProcessTransport<P: Plugin> {
    dispatcher: Arc<PluginDispatcher<P>>,
    manifest_transform: Option<ManifestTransform>,
    next_id: AtomicI64,
}

impl<P: Plugin> InProcessTransport<P> {
    /// Wrap an in-process [`Plugin`] implementation without manifest rewriting.
    pub fn new(plugin: P) -> Self {
        Self {
            dispatcher: Arc::new(PluginDispatcher::new(plugin)),
            manifest_transform: None,
            next_id: AtomicI64::new(1),
        }
    }

    /// Wrap an in-process [`Plugin`] and apply `transform` to manifests returned
    /// by `meta/manifest` and `meta/init` (e.g. for documentation localization).
    pub fn new_with_manifest_transform(
        plugin: P,
        transform: impl Fn(&mut PluginManifest) + Send + Sync + 'static,
    ) -> Self {
        Self {
            dispatcher: Arc::new(PluginDispatcher::new(plugin)),
            manifest_transform: Some(Arc::new(transform)),
            next_id: AtomicI64::new(1),
        }
    }

    fn transform_manifest_reply(
        &self,
        method: &str,
        value: serde_json::Value,
    ) -> Result<serde_json::Value, TransportError> {
        let Some(transform) = &self.manifest_transform else {
            return Ok(value);
        };
        match method {
            crate::sdk::rpc::method::META_MANIFEST => {
                let mut manifest: PluginManifest = serde_json::from_value(value)
                    .map_err(|error| TransportError::Io(error.to_string()))?;
                transform(&mut manifest);
                serde_json::to_value(manifest)
                    .map_err(|error| TransportError::Io(error.to_string()))
            }
            crate::sdk::rpc::method::META_INIT => {
                let mut outcome: InitOutcome = serde_json::from_value(value)
                    .map_err(|error| TransportError::Io(error.to_string()))?;
                transform(&mut outcome.manifest);
                serde_json::to_value(outcome).map_err(|error| TransportError::Io(error.to_string()))
            }
            _ => Ok(value),
        }
    }

    /// Install or replace the [`HostClient`] callback handle on the underlying dispatcher.
    pub async fn set_host(&self, host: Arc<dyn HostClient>) {
        self.dispatcher.set_host(host).await;
    }

    fn begin_request(&self) -> Result<RequestScope, TransportError> {
        self.dispatcher
            .begin_request(crate::sdk::rpc::RequestId::Num(
                self.next_id.fetch_add(1, Ordering::Relaxed),
            ))
            .map_err(TransportError::from)
    }
}

#[async_trait]
impl<P: Plugin> PluginTransport for InProcessTransport<P> {
    async fn dispatch(
        &self,
        method: &str,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, TransportError> {
        let dispatcher = Arc::clone(&self.dispatcher);
        let method_name = method.to_owned();
        let value = run_inprocess_request(self.begin_request()?, async move {
            dispatcher.dispatch(&method_name, params).await
        })
        .await?;
        self.transform_manifest_reply(method, value)
    }

    async fn invoke_tool(
        &self,
        input: ToolInvokeInput,
    ) -> Result<ToolInvokeOutput, TransportError> {
        let dispatcher = Arc::clone(&self.dispatcher);
        run_inprocess_request(self.begin_request()?, async move {
            dispatcher.dispatch_tool(input).await
        })
        .await
    }

    async fn attach_host(&self, host: Arc<dyn HostClient>) -> Result<(), TransportError> {
        self.dispatcher.set_host(host).await;
        Ok(())
    }

    async fn invoke_stream(
        &self,
        input: ToolInvokeInput,
    ) -> Result<Option<ToolStreamHandle>, TransportError> {
        let request = Arc::new(self.begin_request()?);
        let completion = current_plugin_call_completion();
        let handle = self.dispatcher.dispatch_stream_request_with_scope(
            input,
            &request,
            request.clone(),
            move |task| async move {
                match completion {
                    Some(completion) => completion.scope(task).await,
                    None => task.await,
                }
            },
        );
        Ok(Some(ToolStreamHandle {
            stream_id: handle.stream_id,
            chunks: handle.chunks,
            end: handle.end,
        }))
    }
}
