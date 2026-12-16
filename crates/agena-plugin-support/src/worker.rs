//! Native worker client and wire protocol for bundled operations that need
//! catalog or business state. Requests contain an explicit operation and
//! minimal serializable data. No application configuration, database, plugin
//! host or model is bootstrapped.

use agena_plugin_sdk::host_api::{HostPreparedProcessSandbox, HostProcessResources};
use agena_plugin_sdk::{HostClient, PluginError, PluginErrorKind, Result as SdkResult};
use agena_process::sandbox::{SandboxNetwork, SandboxPolicy};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::time::Duration;

/// Internal CLI flag passed when spawning the current executable in bundled
/// worker mode.
pub const ARGUMENT: &str = "--agena-plugin-worker";

/// Maximum serialized request or response payload size (256 MiB) accepted over
/// the bundled worker stdio pipe.
pub const MAX_TRANSFER: usize = 256 * 1024 * 1024;

/// JSON request envelope written to a bundled worker subprocess on `stdin`.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    /// Named worker operation to dispatch (for example, `memory.store`).
    pub operation: String,
    /// JSON object payload for the operation, enriched with the host permission snapshot.
    pub input: Value,
}

/// JSON response envelope read from a bundled worker subprocess on `stdout`.
#[derive(Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Response {
    /// Successful operation output carrying the serialized JSON `result`.
    Ok { result: Value },
    /// Structured failure carrying the `PluginError` returned by the worker.
    Error { error: PluginError },
}

/// Validates `operation` as a supported bundled worker operation and returns
/// `true` if that operation requires outbound network access.
pub fn network_operation(operation: &str) -> SdkResult<bool> {
    match operation {
        "skills.manager" | "skills.source" | "memory.store" => Ok(false),
        "provider.realtime" => Ok(true),
        _ => Err(PluginError::invalid_params(format!(
            "unsupported bundled worker operation: {operation}"
        ))),
    }
}

/// Prepares a host-authorized sandbox and executes `operation` with `input` in
/// an isolated bundled worker subprocess.
pub async fn execute_bundled_worker(
    host: &dyn HostClient,
    operation: &str,
    input: Value,
    resources: HostProcessResources,
) -> SdkResult<Value> {
    network_operation(operation)?;
    let prepared = prepare_bundled_worker(host, resources).await?;
    execute_prepared_bundled_worker(prepared, operation, input).await
}

/// Host-prepared sandbox policy and cancellation handle ready to launch a
/// single bundled worker subprocess.
pub struct PreparedBundledWorker {
    prepared: HostPreparedProcessSandbox,
    cancellation: agena_process::sandbox_http::WorkerCancellation,
}

impl PreparedBundledWorker {
    /// Returns a clone of the cooperative cancellation token tied to the
    /// originating plugin call.
    pub fn cancellation_token(&self) -> agena_process::sandbox_http::WorkerCancellation {
        self.cancellation.clone()
    }
}

/// Requests a sandbox policy and permission snapshot from `host` for
/// `resources` and binds the resulting worker handle to the active plugin call.
pub async fn prepare_bundled_worker(
    host: &dyn HostClient,
    resources: HostProcessResources,
) -> SdkResult<PreparedBundledWorker> {
    let completion = agena_plugin_host::current_plugin_call_completion();
    let prepared = host.prepare_worker_sandbox(resources).await?;
    if prepared.permission_snapshot.is_none() {
        return Err(PluginError::internal(
            "native worker preparation did not supply a permission snapshot",
        ));
    }
    if prepared.call_bound && completion.is_none() {
        return Err(PluginError::from_kind(
            PluginErrorKind::PolicyDenied,
            "call-bound worker requires its originating call lifetime",
        ));
    }
    let cancellation = completion
        .as_ref()
        .map(|completion| completion.cancellation_token())
        .unwrap_or_default();
    Ok(PreparedBundledWorker {
        prepared,
        cancellation,
    })
}

/// Preparation may occur before acquiring a host-side blocking mutation lock;
/// only the trusted result of HostClient::prepare_worker_sandbox is accepted.
pub async fn execute_prepared_bundled_worker(
    worker: PreparedBundledWorker,
    operation: &str,
    mut input: Value,
) -> SdkResult<Value> {
    let PreparedBundledWorker {
        prepared,
        cancellation,
    } = worker;
    let uses_network = network_operation(operation)?;
    let mut policy: SandboxPolicy = serde_json::from_value(prepared.policy)
        .map_err(|error| PluginError::internal_error(&error))?;
    if !uses_network {
        policy.network = SandboxNetwork::Disabled;
    }
    let object = input
        .as_object_mut()
        .ok_or_else(|| PluginError::invalid_params("worker input must be an object"))?;
    // Never accept a permission snapshot supplied in operation arguments.
    object.insert(
        "_agena_permission_snapshot".into(),
        prepared.permission_snapshot.unwrap_or(Value::Null),
    );
    let request = serde_json::to_vec(&Request {
        operation: operation.to_owned(),
        input,
    })
    .map_err(|error| PluginError::internal_error(&error))?;
    if request.len() > MAX_TRANSFER {
        return Err(PluginError::invalid_params(
            "bundled worker request exceeds 256 MiB",
        ));
    }
    if cancellation.is_cancelled() {
        return Err(PluginError::from_kind(
            PluginErrorKind::Cancelled,
            "managed process cancelled before start",
        ));
    }
    let (_scratch, command) =
        tokio::task::spawn_blocking(move || agena_process::worker::command(ARGUMENT, &policy))
            .await
            .map_err(|error| PluginError::internal_error(&error))?
            .map_err(|error| PluginError::internal_error(&error))?;
    let output = agena_process::output_with_input_cancellable(
        command,
        &request,
        Duration::from_secs(180),
        MAX_TRANSFER,
        Some(cancellation),
    )
    .await
    .map_err(|error| {
        if error.kind() == std::io::ErrorKind::Interrupted {
            PluginError::from_kind(PluginErrorKind::Cancelled, error.to_string())
        } else {
            PluginError::internal_error(&error)
        }
    })?;
    if !output.status.success() {
        return Err(PluginError::internal(format!(
            "MXC bundled worker failed ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        )));
    }
    match serde_json::from_slice::<Response>(&output.stdout).map_err(|error| {
        PluginError::internal(format!("invalid bundled worker response: {error}"))
    })? {
        Response::Ok { result } => Ok(result),
        Response::Error { error } => Err(error),
    }
}
