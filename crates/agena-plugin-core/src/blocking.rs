use agena_plugin_host::{PluginError, sdk::Result};

pub(crate) async fn run<T: Send + 'static>(
    purpose: &'static str,
    work: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    let permit = agena_plugin_support::BLOCKING_PLUGIN_WORKERS
        .acquire()
        .await
        .map_err(|error| {
            PluginError::internal(agena_failure::diagnostic::format_error_chain_with_context(
                format!("acquire a worker for {purpose}"),
                &error,
            ))
        })?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        work()
    })
    .await
    .map_err(|error| {
        PluginError::internal(agena_failure::diagnostic::format_error_chain_with_context(
            format!("worker for {purpose} failed"),
            &error,
        ))
    })?
}
