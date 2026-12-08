//! Permission enforcement for plugins that own their I/O. Host-owned storage,
//! immutable artifacts and configured discovery are separate host capabilities;
//! user-selected paths and outbound requests must be authorized before use.

use std::sync::{Arc, OnceLock};

use agena_domain::PathKind;
use agena_plugin_sdk::{
    PluginError, Result,
    host_api::{HostClient, PathPermissionQuery},
};

/// Lazily initialized handle to the plugin's `HostClient` used to enforce
/// filesystem path permissions from both async handlers and blocking workers.
#[derive(Default)]
pub struct PluginPermissions(OnceLock<Arc<dyn HostClient>>);

impl PluginPermissions {
    /// Creates a `PathFilter` that checks `PathKind::Read` permission via the
    /// initialized host client. When `interactive` is `true`, the host may
    /// prompt the user for approval; otherwise ungranted paths are denied.
    pub fn read_filter(
        &self,
        interactive: bool,
    ) -> Result<agena_tool::path_filter::PathFilter<PluginError>> {
        read_filter(
            self.0.get().cloned().ok_or_else(|| {
                PluginError::internal("plugin permission host is not initialized")
            })?,
            interactive,
        )
    }

    /// Binds this handle to `host`. Fails if called more than once.
    pub fn initialize(&self, host: Arc<dyn HostClient>) -> Result<()> {
        self.0
            .set(host)
            .map_err(|_| PluginError::internal("plugin permission host initialized more than once"))
    }

    /// Used by explicitly authorized recovery of host-owned multi-file state.
    pub fn write_filter(
        &self,
        interactive: bool,
    ) -> Result<agena_tool::path_filter::PathFilter<PluginError>> {
        path_filter(
            self.0.get().cloned().ok_or_else(|| {
                PluginError::internal("plugin permission host is not initialized")
            })?,
            PathKind::Write,
            interactive,
        )
    }

    /// Authorizes access of `kind` to `path` via the initialized host client.
    ///
    /// Returns `PluginErrorKind::HostUnavailable` if `initialize` has not been
    /// called yet.
    pub async fn path(&self, kind: PathKind, path: &str) -> Result<()> {
        let host = self.0.get().ok_or_else(|| {
            PluginError::from_kind(
                agena_plugin_sdk::PluginErrorKind::HostUnavailable,
                "plugin permission host is not initialized",
            )
        })?;
        require_path(host.as_ref(), kind, path).await
    }
}

/// Construct on the async caller, then use only inside a blocking worker.
/// Task-local callback authority must be restored for every concrete child.
pub fn read_filter(
    host: Arc<dyn HostClient>,
    interactive: bool,
) -> Result<agena_tool::path_filter::PathFilter<PluginError>> {
    path_filter(host, PathKind::Read, interactive)
}

fn path_filter(
    host: Arc<dyn HostClient>,
    kind: PathKind,
    interactive: bool,
) -> Result<agena_tool::path_filter::PathFilter<PluginError>> {
    let runtime =
        tokio::runtime::Handle::try_current().map_err(|e| PluginError::internal_error(&e))?;
    let context = agena_plugin_sdk::host_api::current_host_callback_context().unwrap_or_default();
    Ok(agena_tool::path_filter::PathFilter::new(move |path| {
        let host = host.clone();
        let request = PathPermissionQuery {
            kind,
            path: path.to_string_lossy().into_owned(),
        };
        runtime.block_on(
            agena_plugin_sdk::host_api::run_in_isolated_host_callback_context(
                context.clone(),
                async move {
                    if interactive {
                        host.require_path_permission(request).await
                    } else if host.check_path_permission(request).await?.is_allowed() {
                        Ok(())
                    } else {
                        Err(PluginError::from_kind(
                            agena_plugin_sdk::PluginErrorKind::PolicyDenied,
                            "automatic plugin operation requires granted path access",
                        ))
                    }
                },
            ),
        )
    }))
}

/// Requests host permission of `kind` for `path` using `host`.
pub async fn require_path(host: &dyn HostClient, kind: PathKind, path: &str) -> Result<()> {
    host.require_path_permission(PathPermissionQuery {
        kind,
        path: path.to_owned(),
    })
    .await
}
