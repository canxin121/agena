//! Native workers for bundled operations that need catalog or business state.
//! Requests contain an explicit operation and minimal serializable data. No
//! application configuration, database, plugin host or model is bootstrapped.

pub use agena_plugin_support::worker::execute_bundled_worker;

use agena_plugin_sdk::{PluginError, Result as SdkResult};
use agena_plugin_support::worker::{ARGUMENT, MAX_TRANSFER, Request, Response, network_operation};
use serde_json::Value;
use std::io::{Read, Write};

async fn dispatch(operation: &str, input: Value) -> SdkResult<Value> {
    network_operation(operation)?;
    match operation {
        "skills.manager" | "skills.source" => {
            crate::plugins::provided::skills::execute_worker(operation, input)
        }
        "memory.store" => crate::memory::execute_worker(operation, input),
        "provider.realtime" => {
            crate::plugins::provided::provider_api::execute_realtime_worker(input).await
        }
        _ => unreachable!(),
    }
}

/// Checks whether the current process was launched in bundled-worker mode and,
/// if so, executes the single JSON request from `stdin`, writes the serialized
/// `Response` to `stdout`, and returns the process exit code.
///
/// Returns `None` when the process was not invoked with the internal worker
/// flag, allowing normal CLI or server startup to proceed.
pub fn try_run_worker() -> Option<i32> {
    if std::env::args_os().nth(1).as_deref() != Some(std::ffi::OsStr::new(ARGUMENT)) {
        return None;
    }
    let result = (|| -> SdkResult<Value> {
        if std::env::args_os().count() != 2 {
            return Err(PluginError::invalid_params(
                "invalid bundled worker arguments",
            ));
        }
        let mut bytes = Vec::new();
        std::io::stdin()
            .take(MAX_TRANSFER as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|error| PluginError::internal_error(&error))?;
        if bytes.len() > MAX_TRANSFER {
            return Err(PluginError::invalid_params(
                "bundled worker request exceeds 256 MiB",
            ));
        }
        let request: Request = serde_json::from_slice(&bytes)
            .map_err(|error| PluginError::invalid_params_error(&error))?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|error| PluginError::internal_error(&error))?;
        runtime.block_on(dispatch(&request.operation, request.input))
    })();
    let response = match result {
        Ok(result) => Response::Ok { result },
        Err(error) => Response::Error { error },
    };
    let result = (|| -> std::io::Result<()> {
        let bytes = serde_json::to_vec(&response).map_err(std::io::Error::other)?;
        if bytes.len() > MAX_TRANSFER {
            return Err(std::io::Error::other(
                "bundled worker response exceeds 256 MiB",
            ));
        }
        let mut output = std::io::stdout().lock();
        output.write_all(&bytes)?;
        output.flush()
    })();
    Some(match result {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("bundled worker response failed: {error}");
            1
        }
    })
}
