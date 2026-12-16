//! Narrow dispatch for the standalone MXC tool worker. Calling this entry
//! point constructs no plugin host, configuration store, model or database.

use std::{path::Path, time::Duration};

use agena_plugin_sdk::{
    HostClient, PluginError, PluginErrorKind, Result as SdkResult, host_api::HostProcessResources,
};
use agena_plugin_support::worker as native;
use agena_process::sandbox::{SandboxNetwork, SandboxPolicy};

pub use crate::fs::execute_sandbox_tool;

/// Launch a local bundled worker with one plugin-owned cache mount. The
/// standard worker client handles launches that need no persistent mount.
pub(crate) async fn execute_with_cache(
    host: &dyn HostClient,
    operation: &str,
    mut input: serde_json::Value,
    resources: HostProcessResources,
    cache: &Path,
) -> SdkResult<serde_json::Value> {
    if native::network_operation(operation)? {
        return Err(PluginError::internal("cached native workers must be local"));
    }
    let completion = agena_plugin_host::current_plugin_call_completion();
    let prepared = host.prepare_worker_sandbox(resources).await?;
    let snapshot = prepared.permission_snapshot.ok_or_else(|| {
        PluginError::internal("native worker preparation did not supply a permission snapshot")
    })?;
    if prepared.call_bound && completion.is_none() {
        return Err(PluginError::from_kind(
            PluginErrorKind::PolicyDenied,
            "call-bound worker requires its originating call lifetime",
        ));
    }
    let mut policy: SandboxPolicy = serde_json::from_value(prepared.policy)
        .map_err(|error| PluginError::internal_error(&error))?;
    policy.network = SandboxNetwork::Disabled;
    // This path comes from our TempDir, never the model or the caller's file
    // grants. It is owned by this plugin and mounted into the corresponding
    // worker only. The live worker snapshot still gates all source I/O.
    let cache = cache
        .canonicalize()
        .map_err(|error| PluginError::internal_error(&error))?;
    policy.private_paths.push(cache.clone());
    policy.readwrite_paths.push(cache.clone());
    input["_agena_permission_snapshot"] = snapshot;
    input["_agena_private_cache"] =
        serde_json::to_value(cache).map_err(|error| PluginError::internal_error(&error))?;
    let request = serde_json::to_vec(&native::Request {
        operation: operation.to_owned(),
        input,
    })
    .map_err(|error| PluginError::internal_error(&error))?;
    if request.len() > native::MAX_TRANSFER {
        return Err(PluginError::invalid_params(
            "bundled worker request exceeds 256 MiB",
        ));
    }
    let cancellation = completion.as_ref().map(|call| call.cancellation_token());
    if cancellation
        .as_ref()
        .is_some_and(agena_process::sandbox_http::WorkerCancellation::is_cancelled)
    {
        return Err(PluginError::from_kind(
            PluginErrorKind::Cancelled,
            "managed process cancelled before start",
        ));
    }
    let (_scratch, command) = tokio::task::spawn_blocking(move || {
        agena_process::worker::command(native::ARGUMENT, &policy)
    })
    .await
    .map_err(|error| PluginError::internal_error(&error))?
    .map_err(|error| PluginError::internal_error(&error))?;
    let output = agena_process::output_with_input_cancellable(
        command,
        &request,
        Duration::from_secs(180),
        native::MAX_TRANSFER,
        cancellation,
    )
    .await
    .map_err(|error| {
        if error.kind() == std::io::ErrorKind::Interrupted {
            PluginError::from_kind(PluginErrorKind::Cancelled, error)
        } else {
            PluginError::internal_error(&error)
        }
    })?;
    if !output.status.success() {
        return Err(PluginError::internal(format!(
            "MXC {operation} worker failed ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        )));
    }
    match serde_json::from_slice(&output.stdout)
        .map_err(|error| PluginError::internal_error(&error))?
    {
        native::Response::Ok { result } => Ok(result),
        native::Response::Error { error } => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn filesystem_worker_preserves_revision_checks_and_read_results() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let created = execute_sandbox_tool(
            "fs.write",
            json!({"path":"example.txt", "content":"first value\n"}),
            root,
        )
        .unwrap();
        let before = created.payload.unwrap()["sha256"]
            .as_str()
            .unwrap()
            .to_owned();
        let inspected =
            execute_sandbox_tool("fs.stat", json!({"path":"example.txt"}), root).unwrap();
        assert_eq!(inspected.payload.unwrap()["sha256"], before);
        execute_sandbox_tool(
            "fs.replace",
            json!({
                "path":"example.txt", "old":"first", "new":"second",
                "expected_sha256":before,
            }),
            root,
        )
        .unwrap();
        assert!(execute_sandbox_tool(
            "fs.write",
            json!({"path":"example.txt", "content":"stale overwrite", "expected_sha256":before}),
            root,
        ).is_err());
        assert_eq!(
            std::fs::read_to_string(root.join("example.txt")).unwrap(),
            "second value\n"
        );
        let read = execute_sandbox_tool(
            "fs.read_many",
            json!({"paths":["example.txt", "missing.txt"], "max_total_bytes":1024}),
            root,
        )
        .unwrap();
        let payload = read.payload.unwrap();
        assert_eq!(payload["success_count"], 1);
        assert_eq!(payload["error_count"], 1);
        assert_eq!(payload["files"][0]["content"], "second value\n");
    }
}
