use std::{env, net::SocketAddr, path::Path, sync::Arc, time::Duration};

use agena_api_server::AppState as ApiV2State;
use agena_application::Application;
use anyhow::{Context, Result, anyhow};
use axum::{
    Router, middleware,
    routing::{get, post, put},
};
use tower_http::trace::TraceLayer;
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt};

use crate::server::{diagnostics::health, state::AppState};

/// Deployment supervisors normally send SIGTERM. It must follow the same
/// preview-process cleanup path as an interactive Ctrl-C.
async fn wait_for_shutdown_signal() -> std::io::Result<()> {
    #[cfg(unix)]
    {
        let mut terminate =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
        tokio::select! {
            result = tokio::signal::ctrl_c() => result,
            signal = terminate.recv() => signal.ok_or_else(|| {
                std::io::Error::other("the SIGTERM signal stream closed unexpectedly")
            }),
        }
    }
    #[cfg(not(unix))]
    {
        tokio::signal::ctrl_c().await
    }
}

fn fs_router<S: Clone + Send + Sync + 'static>() -> Router<S> {
    Router::new()
        .route("/api/v1/workbench/fs/home", get(crate::server::fs::fs_home))
        .route("/api/v1/workbench/fs/list", get(crate::server::fs::fs_list))
        .route(
            "/api/v1/workbench/fs/stream",
            get(crate::server::fs::fs_watch),
        )
        .route(
            "/api/v1/workbench/fs/search",
            get(crate::server::fs::fs_search),
        )
        .route(
            "/api/v1/workbench/fs/search-content",
            post(crate::server::fs::fs_content_search),
        )
        .route(
            "/api/v1/workbench/fs/replace-content",
            post(crate::server::fs::fs_content_replace),
        )
        .route("/api/v1/workbench/fs/read", get(crate::server::fs::fs_read))
        .route(
            "/api/v1/workbench/fs/read-chunk",
            get(crate::server::fs::fs_read_chunk),
        )
        .route(
            "/api/v1/workbench/fs/write",
            post(crate::server::fs::fs_write_http),
        )
        .route(
            "/api/v1/workbench/fs/upload",
            post(crate::server::fs::fs_upload_http),
        )
        .route(
            "/api/v1/workbench/fs/mkdir",
            post(crate::server::fs::fs_mkdir),
        )
        .route(
            "/api/v1/workbench/fs/delete",
            post(crate::server::fs::fs_delete),
        )
        .route(
            "/api/v1/workbench/fs/rename",
            post(crate::server::fs::fs_rename),
        )
        .route("/api/v1/workbench/fs/raw", get(crate::server::fs::fs_raw))
}

/// Workbench API for filesystem, Git, preview, terminal, and MCP controls.
/// These UI-oriented endpoints are versioned separately from the resource API
/// but share the same bearer-token boundary.
fn workspace_git_reads_router<S: Clone + Send + Sync + 'static>() -> Router<S> {
    Router::new()
        .route(
            "/api/v1/workbench/git/status",
            get(crate::server::git::git_status).layer(middleware::map_response(
                crate::server::git::git_error_envelope,
            )),
        )
        .route(
            "/api/v1/workbench/git/diff",
            get(crate::server::git::git_diff).layer(middleware::map_response(
                crate::server::git::git_error_envelope,
            )),
        )
}

fn server_api_router() -> Router<Arc<AppState>> {
    fs_router()
        .merge(crate::server::web_push::router())
        .merge(workspace_git_reads_router())
        .merge(crate::server::preview::apps::router())
        .route(
            "/api/v1/server/mcp",
            get(crate::server::mcp::get_mcp_server_control)
                .put(crate::server::mcp::update_mcp_server_control),
        )
        .route(
            "/api/v1/workbench/preview",
            get(crate::server::preview::routes::workspace_preview_get),
        )
        .route(
            "/api/v1/workbench/preview-url",
            get(crate::server::preview::routes::workspace_preview_url_get),
        )
        .route(
            "/api/v1/workbench/preview/proxy",
            get(crate::server::preview::routes::workspace_preview_proxy_get),
        )
        .route(
            "/api/v1/workbench/preview/sessions",
            get(crate::server::preview::routes::workspace_preview_sessions_get)
                .post(crate::server::preview::routes::workspace_preview_sessions_post),
        )
        .route(
            "/api/v1/workbench/preview/sessions/events",
            get(crate::server::preview::routes::workspace_preview_sessions_events),
        )
        .route(
            "/api/v1/workbench/preview/sessions/{id}",
            get(crate::server::preview::routes::workspace_preview_sessions_by_id_get)
                .delete(crate::server::preview::routes::workspace_preview_sessions_delete)
                .put(crate::server::preview::routes::workspace_preview_sessions_put),
        )
        .route(
            "/api/v1/workbench/preview/sessions/{id}/access",
            post(crate::server::preview::gateway::create_access),
        )
        .route(
            "/api/v1/workbench/preview/static/access",
            post(crate::server::preview::static_lease::create_static_access),
        )
        .route(
            "/api/v1/workbench/preview/target/access",
            post(crate::server::preview::static_lease::create_target_access),
        )
        .route(
            "/api/v1/workbench/preview/static/{token}/renew",
            post(crate::server::preview::static_lease::renew_static_access),
        )
        .route(
            "/api/v1/workbench/preview/static/{token}",
            axum::routing::delete(crate::server::preview::static_lease::revoke_static_access),
        )
        .route(
            "/api/v1/workbench/preview/sessions/{id}/rename",
            post(crate::server::preview::routes::workspace_preview_sessions_rename_post),
        )
        .route(
            "/api/v1/workbench/preview/sessions/{id}/start",
            post(crate::server::preview::routes::workspace_preview_sessions_start_post),
        )
        .route(
            "/api/v1/workbench/preview/sessions/{id}/stop",
            post(crate::server::preview::routes::workspace_preview_sessions_stop_post),
        )
        .route(
            "/api/v1/workbench/preview/sessions/discover",
            post(crate::server::preview::routes::workspace_preview_sessions_discover_post),
        )
        .route(
            "/api/v1/workbench/preview/s/{id}",
            axum::routing::any(
                crate::server::preview::routes::workspace_preview_session_proxy_root,
            ),
        )
        .route(
            "/api/v1/workbench/preview/s/{id}/",
            axum::routing::any(
                crate::server::preview::routes::workspace_preview_session_proxy_root,
            ),
        )
        .route(
            "/api/v1/workbench/preview/s/{id}/{*path}",
            axum::routing::any(
                crate::server::preview::routes::workspace_preview_session_proxy_path,
            ),
        )
        .route(
            "/api/v1/workbench/git/watch",
            get(crate::server::git::git_watch),
        )
        .route(
            "/api/v1/workbench/git/blame",
            get(crate::server::git::git_blame),
        )
        .route(
            "/api/v1/workbench/git/file-diff",
            get(crate::server::git::git_file_diff),
        )
        .route(
            "/api/v1/workbench/git/commit-file-diff",
            get(crate::server::git::git_commit_file_diff),
        )
        .route(
            "/api/v1/workbench/git/commit-file-content",
            get(crate::server::git::git_commit_file_content),
        )
        .route(
            "/api/v1/workbench/git/conflicts/file",
            get(crate::server::git::git_conflict_file),
        )
        .route(
            "/api/v1/workbench/git/conflicts/resolve",
            post(crate::server::git::git_conflict_resolve),
        )
        .route(
            "/api/v1/workbench/git/patch",
            post(crate::server::git::git_apply_patch),
        )
        .route(
            "/api/v1/workbench/git/check",
            get(crate::server::git::git_check),
        )
        .route(
            "/api/v1/workbench/git/repos",
            get(crate::server::git::git_repos),
        )
        .route(
            "/api/v1/workbench/git/safe-directory",
            post(crate::server::git::git_safe_directory),
        )
        .route(
            "/api/v1/workbench/git/init",
            post(crate::server::git::git_init),
        )
        .route(
            "/api/v1/workbench/git/clone",
            post(crate::server::git::git_clone),
        )
        .route(
            "/api/v1/workbench/git/gpg/enable-preset-passphrase",
            post(crate::server::git::git_gpg_enable_preset_passphrase),
        )
        .route(
            "/api/v1/workbench/git/gpg/disable-signing",
            post(crate::server::git::git_gpg_disable_signing),
        )
        .route(
            "/api/v1/workbench/git/gpg/set-signing-key",
            post(crate::server::git::git_gpg_set_signing_key),
        )
        .route(
            "/api/v1/workbench/git/remote-info",
            get(crate::server::git::git_remote_info),
        )
        .route(
            "/api/v1/workbench/git/remotes",
            post(crate::server::git::git_remote_add)
                .put(crate::server::git::git_remote_rename)
                .delete(crate::server::git::git_remote_remove),
        )
        .route(
            "/api/v1/workbench/git/remotes/set-url",
            post(crate::server::git::git_remote_set_url),
        )
        .route(
            "/api/v1/workbench/git/signing-info",
            get(crate::server::git::git_signing_info),
        )
        .route(
            "/api/v1/workbench/git/state",
            get(crate::server::git::git_state),
        )
        .route(
            "/api/v1/workbench/git/merge/abort",
            post(crate::server::git::git_merge_abort),
        )
        .route(
            "/api/v1/workbench/git/rebase/abort",
            post(crate::server::git::git_rebase_abort),
        )
        .route(
            "/api/v1/workbench/git/stash",
            get(crate::server::git::git_stash_list),
        )
        .route(
            "/api/v1/workbench/git/stash/show",
            get(crate::server::git::git_stash_show),
        )
        .route(
            "/api/v1/workbench/git/stash/push",
            post(crate::server::git::git_stash_push),
        )
        .route(
            "/api/v1/workbench/git/stash/apply",
            post(crate::server::git::git_stash_apply),
        )
        .route(
            "/api/v1/workbench/git/stash/pop",
            post(crate::server::git::git_stash_pop),
        )
        .route(
            "/api/v1/workbench/git/stash/drop",
            post(crate::server::git::git_stash_drop),
        )
        .route(
            "/api/v1/workbench/git/stash/drop-all",
            post(crate::server::git::git_stash_drop_all),
        )
        .route(
            "/api/v1/workbench/git/stash/branch",
            post(crate::server::git::git_stash_branch),
        )
        .route(
            "/api/v1/workbench/git/rebase/continue",
            post(crate::server::git::git_rebase_continue),
        )
        .route(
            "/api/v1/workbench/git/rebase/skip",
            post(crate::server::git::git_rebase_skip),
        )
        .route(
            "/api/v1/workbench/git/cherry-pick/abort",
            post(crate::server::git::git_cherry_pick_abort),
        )
        .route(
            "/api/v1/workbench/git/cherry-pick/continue",
            post(crate::server::git::git_cherry_pick_continue),
        )
        .route(
            "/api/v1/workbench/git/cherry-pick/skip",
            post(crate::server::git::git_cherry_pick_skip),
        )
        .route(
            "/api/v1/workbench/git/cherry-pick",
            post(crate::server::git::git_cherry_pick),
        )
        .route(
            "/api/v1/workbench/git/revert/abort",
            post(crate::server::git::git_revert_abort),
        )
        .route(
            "/api/v1/workbench/git/revert/continue",
            post(crate::server::git::git_revert_continue),
        )
        .route(
            "/api/v1/workbench/git/revert/skip",
            post(crate::server::git::git_revert_skip),
        )
        .route(
            "/api/v1/workbench/git/revert-commit",
            post(crate::server::git::git_revert_commit),
        )
        .route(
            "/api/v1/workbench/git/merge",
            post(crate::server::git::git_merge),
        )
        .route(
            "/api/v1/workbench/git/rebase",
            post(crate::server::git::git_rebase),
        )
        .route(
            "/api/v1/workbench/git/remote-branches",
            get(crate::server::git::git_remote_branches_list),
        )
        .route(
            "/api/v1/workbench/git/compare",
            get(crate::server::git::git_compare),
        )
        .route(
            "/api/v1/workbench/git/lfs",
            get(crate::server::git::git_lfs_status),
        )
        .route(
            "/api/v1/workbench/git/lfs/install",
            post(crate::server::git::git_lfs_install),
        )
        .route(
            "/api/v1/workbench/git/lfs/track",
            post(crate::server::git::git_lfs_track),
        )
        .route(
            "/api/v1/workbench/git/lfs/locks",
            get(crate::server::git::git_lfs_locks),
        )
        .route(
            "/api/v1/workbench/git/lfs/lock",
            post(crate::server::git::git_lfs_lock),
        )
        .route(
            "/api/v1/workbench/git/lfs/unlock",
            post(crate::server::git::git_lfs_unlock),
        )
        .route(
            "/api/v1/workbench/git/submodules",
            get(crate::server::git::git_submodules),
        )
        .route(
            "/api/v1/workbench/git/submodules/add",
            post(crate::server::git::git_submodule_add),
        )
        .route(
            "/api/v1/workbench/git/submodules/init",
            post(crate::server::git::git_submodule_init),
        )
        .route(
            "/api/v1/workbench/git/submodules/update",
            post(crate::server::git::git_submodule_update),
        )
        .route(
            "/api/v1/workbench/git/log",
            get(crate::server::git::git_log),
        )
        .route(
            "/api/v1/workbench/git/commit-diff",
            get(crate::server::git::git_commit_diff),
        )
        .route(
            "/api/v1/workbench/git/commit-files",
            get(crate::server::git::git_commit_files),
        )
        .route(
            "/api/v1/workbench/git/stage",
            post(crate::server::git::git_stage),
        )
        .route(
            "/api/v1/workbench/git/clean",
            post(crate::server::git::git_clean),
        )
        .route(
            "/api/v1/workbench/git/ignore",
            post(crate::server::git::git_ignore),
        )
        .route(
            "/api/v1/workbench/git/rename",
            post(crate::server::git::git_rename),
        )
        .route(
            "/api/v1/workbench/git/delete",
            post(crate::server::git::git_delete),
        )
        .route(
            "/api/v1/workbench/git/unstage",
            post(crate::server::git::git_unstage),
        )
        .route(
            "/api/v1/workbench/git/revert",
            post(crate::server::git::git_revert),
        )
        .route(
            "/api/v1/workbench/git/pull",
            post(crate::server::git::git_pull),
        )
        .route(
            "/api/v1/workbench/git/push",
            post(crate::server::git::git_push),
        )
        .route(
            "/api/v1/workbench/git/create-github-repo-and-push",
            post(crate::server::git::git_create_github_repo_and_push),
        )
        .route(
            "/api/v1/workbench/git/fetch",
            post(crate::server::git::git_fetch),
        )
        .route(
            "/api/v1/workbench/git/commit",
            post(crate::server::git::git_commit),
        )
        .route(
            "/api/v1/workbench/git/undo-commit",
            post(crate::server::git::git_undo_commit),
        )
        .route(
            "/api/v1/workbench/git/reset",
            post(crate::server::git::git_reset_commit),
        )
        .route(
            "/api/v1/workbench/git/commit-template",
            get(crate::server::git::git_commit_template),
        )
        .route(
            "/api/v1/workbench/git/conflicts",
            get(crate::server::git::git_conflicts_list),
        )
        .route(
            "/api/v1/workbench/git/branches",
            get(crate::server::git::git_branches)
                .post(crate::server::git::git_create_branch)
                .delete(crate::server::git::git_delete_branch),
        )
        .route(
            "/api/v1/workbench/git/branches/rename",
            post(crate::server::git::git_rename_branch),
        )
        .route(
            "/api/v1/workbench/git/branches/delete-remote",
            post(crate::server::git::git_delete_remote_branch),
        )
        .route(
            "/api/v1/workbench/git/tags",
            get(crate::server::git::git_tags_list),
        )
        .route(
            "/api/v1/workbench/git/tags",
            post(crate::server::git::git_tags_create),
        )
        .route(
            "/api/v1/workbench/git/tags",
            axum::routing::delete(crate::server::git::git_tags_delete),
        )
        .route(
            "/api/v1/workbench/git/tags/delete-remote",
            post(crate::server::git::git_tags_delete_remote),
        )
        .route(
            "/api/v1/workbench/git/checkout",
            post(crate::server::git::git_checkout),
        )
        .route(
            "/api/v1/workbench/git/checkout-detached",
            post(crate::server::git::git_checkout_detached),
        )
        .route(
            "/api/v1/workbench/git/branches/create-from",
            post(crate::server::git::git_create_branch_from),
        )
        .route(
            "/api/v1/workbench/git/worktrees",
            get(crate::server::git::git_worktrees)
                .post(crate::server::git::git_worktree_add)
                .delete(crate::server::git::git_worktree_remove),
        )
        .route(
            "/api/v1/workbench/git/worktrees/prune",
            post(crate::server::git::git_worktree_prune),
        )
        .route(
            "/api/v1/workbench/git/worktrees/migrate",
            post(crate::server::git::git_worktree_migrate),
        )
        .route(
            "/api/v1/workbench/terminal/state",
            get(crate::server::terminal::ui_state::terminal_ui_state_get)
                .put(crate::server::terminal::ui_state::terminal_ui_state_put),
        )
        .route(
            "/api/v1/workbench/terminal/state/events",
            get(crate::server::terminal::ui_state::terminal_ui_state_events),
        )
        .route(
            "/api/v1/workbench/terminal/create",
            post(crate::server::terminal::manager::terminal_create),
        )
        .route(
            "/api/v1/workbench/terminal/{session_id}",
            get(crate::server::terminal::manager::terminal_get)
                .delete(crate::server::terminal::manager::terminal_delete),
        )
        .route(
            "/api/v1/workbench/terminal/{session_id}/stream",
            get(crate::server::terminal::manager::terminal_stream),
        )
        .route(
            "/api/v1/workbench/terminal/{session_id}/input",
            post(crate::server::terminal::manager::terminal_input),
        )
        .route(
            "/api/v1/workbench/terminal/{session_id}/resize",
            post(crate::server::terminal::manager::terminal_resize),
        )
        .route(
            "/api/v1/workbench/terminal/{session_id}/start",
            post(crate::server::terminal::manager::terminal_start),
        )
        .route(
            "/api/v1/workbench/terminal/{session_id}/stop",
            post(crate::server::terminal::manager::terminal_stop),
        )
        .route(
            "/api/v1/workbench/terminal/{session_id}/restart",
            post(crate::server::terminal::manager::terminal_restart),
        )
}

/// Install the server's stderr tracing subscriber before HTTP bootstrap.
///
/// The TUI and one-shot command entry points install their own subscribers,
/// but the long-running `agena server` entry point historically did not. That
/// made tunnel failures opaque: Secure MCP Tunnel can report only an upstream
/// status, while the server had no visible request breadcrumb to correlate it
/// with. Keep this process-level setup here so `2>&1 | tee ...` captures MCP
/// diagnostics as soon as the listener starts.
fn init_server_tracing(
    args: &crate::server::ServerArgs,
    workspace_root: &Path,
) -> std::result::Result<(), agena_runtime::RuntimeBootstrapError> {
    let tracing = agena_runtime::resolve_runtime_bootstrap_preflight(
        &agena_runtime::RuntimeBootstrapRequest {
            workspace_root: Some(workspace_root.to_owned()),
            config_override_expressions: args.overrides.clone(),
            ..Default::default()
        },
    )
    .map(|preflight| preflight.tracing)?;
    let filter = agena_runtime::runtime_env_filter(&tracing).map_err(|error| {
        agena_runtime::RuntimeBootstrapError::from_error_with_context(
            agena_runtime::RuntimeBootstrapErrorKind::Configuration,
            "invalid server tracing configuration",
            &error,
        )
    })?;
    tracing_subscriber::registry()
        .with(filter)
        .with(
            tracing_subscriber::fmt::layer()
                .with_target(false)
                .with_ansi(false)
                .compact()
                .with_writer(std::io::stderr),
        )
        .try_init()
        .map_err(|error| {
            agena_runtime::RuntimeBootstrapError::from_error_with_context(
                agena_runtime::RuntimeBootstrapErrorKind::Internal,
                "failed to install the server tracing subscriber",
                &error,
            )
        })?;
    Ok(())
}

/// Application errors deliberately expose scrubbed user text through
/// `Display` and keep the operator diagnostic in a separate channel. Startup
/// is an operator boundary, so retain that diagnostic instead of wrapping the
/// generic user projection in another `failed to ...` message.
fn application_startup_error(
    context: &str,
    error: agena_application::ApplicationError,
) -> anyhow::Error {
    let detail = error
        .diagnostic_message()
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| error.to_string());
    anyhow!("{context}: {detail}")
}

pub(crate) async fn run(args: crate::server::ServerArgs) -> Result<()> {
    let workspace_root = args
        .workspace_root
        .clone()
        .unwrap_or(env::current_dir().context("failed to resolve current working directory")?);
    init_server_tracing(&args, workspace_root.as_path())
        .context("failed to initialize server diagnostics")?;
    let ui_dir = crate::server::web_ui::resolve_ui_dir(args.ui_dir.as_deref(), &workspace_root)?;
    let (application, runtime) = Application::bootstrap(agena_runtime::RuntimeBootstrapRequest {
        workspace_root: Some(workspace_root),
        config_path: None,
        config_override_expressions: args.overrides.clone(),
        database_url: None,
        database_path: None,
        automatic_maintenance: None,
        tracing_reload_handle: None,
    })
    .await
    .map_err(|error| application_startup_error("failed to compose application services", error))?;

    let server_state_db = Arc::new(crate::server::persistence::db::ServerStateDb::new(
        runtime
            .application_services()
            .instance_state
            .ok_or_else(|| anyhow!("runtime instance-state repository is unavailable"))?,
    ));
    let server_auth =
        crate::server::auth::init_server_auth_async(args.password.clone(), &server_state_db)
            .await
            .map_err(anyhow::Error::msg)?;
    let terminal = Arc::new(
        crate::server::terminal::manager::TerminalManager::new(server_state_db.clone())
            .await
            .map_err(|error| anyhow!("failed to initialize terminal persistence: {error}"))?,
    );
    terminal.clone().spawn_cleanup_task();
    let workspace_preview_registry = Arc::new(
        crate::server::preview::registry::WorkspacePreviewRegistry::new(server_state_db.clone()),
    );
    let workspace_preview_runtime = Arc::new(
        crate::server::preview::runtime::WorkspacePreviewRuntime::new(
            workspace_preview_registry.clone(),
        ),
    );
    workspace_preview_runtime
        .reconcile_stale_sessions()
        .await
        .map_err(|error| anyhow!("failed to reconcile preview sessions: {error}"))?;
    let interactive_apps = Arc::new(crate::server::preview::apps::InteractiveApps::new(
        server_state_db.clone(),
        workspace_preview_registry.clone(),
        workspace_preview_runtime.clone(),
    ));

    let mcp_workspace = application
        .service()
        .resolve_workspace(agena_application::dto::WorkspaceResolveRequest {
            workspace: agena_application::dto::WorkspacePathRequest {
                path: application.workspace_root().to_string_lossy().into_owned(),
            },
            create_if_missing: true,
        })
        .await
        .map_err(|error| application_startup_error("failed to resolve the MCP workspace", error))?;
    let addr: SocketAddr = format!("{}:{}", args.host, args.port)
        .parse()
        .map_err(|error| anyhow!("invalid bind address {}:{}: {error}", args.host, args.port))?;
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .with_context(|| format!("failed to bind listener on {addr}"))?;
    let bound_addr = listener
        .local_addr()
        .context("failed to inspect the server listener")?;
    let workspace_preview_access = Arc::new(
        crate::server::preview::access::PreviewAccess::from_env(bound_addr.port())
            .map_err(|error| anyhow!("invalid preview configuration: {error}"))?,
    );
    let workspace_preview_leases = workspace_preview_access.path_leases().clone();
    let advertised_ip = if bound_addr.ip().is_unspecified() {
        if bound_addr.is_ipv6() {
            std::net::IpAddr::V6(std::net::Ipv6Addr::LOCALHOST)
        } else {
            std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)
        }
    } else {
        bound_addr.ip()
    };
    let endpoint_url = format!(
        "http://{}",
        SocketAddr::new(advertised_ip, bound_addr.port())
    );
    let _preview_browser_registration =
        agena_web::managed_preview::register_managed_preview_provider(Arc::new(
            crate::server::preview::browser::PreviewBrowserProvider {
                registry: workspace_preview_registry.clone(),
                runtime: workspace_preview_runtime.clone(),
                access: workspace_preview_access.clone(),
                backend_origin: endpoint_url.clone(),
            },
        ));
    let mcp_state = Arc::new(
        crate::server::mcp::McpServerState::load(
            application.clone(),
            mcp_workspace.id,
            server_auth.clone(),
            server_state_db.clone(),
            crate::server::mcp::McpServerStartupConfig {
                enabled: args.mcp_enabled,
                server_url: args.mcp_server_url.as_deref(),
                public_url: args.mcp_public_url.as_deref(),
                oauth_issuer_url: args.mcp_oauth_issuer_url.as_deref(),
                fallback_public_url: endpoint_url.as_str(),
            },
        )
        .await
        .map_err(|error| anyhow!("failed to configure the Agena MCP server: {error}"))?,
    );
    mcp_state.install_application_control();
    mcp_state.log_startup_status();

    let web_push =
        Arc::new(crate::server::web_push::WebPushService::load(server_state_db.clone()).await?);
    let _web_push_tasks = web_push.start(application.clone())?;
    let shared_state = Arc::new(AppState {
        web_push,
        server_auth: server_auth.clone(),
        _mcp_server: mcp_state.clone(),
        terminal,
        workspace_preview_registry,
        workspace_preview_runtime,
        workspace_preview_access,
        workspace_preview_leases,
        interactive_apps,
        server_state_db,
        application: application.clone(),
    });
    crate::server::auth::spawn_cleanup_sessions_task_if_enabled(&shared_state.server_auth);

    tracing::info!(
        target: "agena.runtime",
        "Agena server is serving the native /api/v1 runtime API"
    );

    let public_router = Router::new()
        .route("/health", get(health))
        .route(
            "/auth/session",
            get(crate::server::auth::auth_session_status)
                .post(crate::server::auth::auth_session_create),
        )
        .with_state(shared_state.clone());

    let api_state = ApiV2State::from_application(application.clone());
    let server_identity = api_state.server().clone();
    // Installed plugin bundles have the same public-asset policy as web-dist.
    // Their catalog, settings and commands remain on the authenticated API.
    let plugin_web_assets =
        agena_api_server::plugin_web_asset_routes().with_state(api_state.clone());
    let channel_webhooks = agena_api_server::channel_webhook_routes().with_state(api_state.clone());
    let agena_api = agena_api_server::router(api_state).layer(middleware::from_fn_with_state(
        shared_state.clone(),
        crate::server::auth::require_server_auth,
    ));

    let server_api_routes =
        server_api_router()
            .with_state(shared_state.clone())
            .layer(middleware::from_fn_with_state(
                shared_state.clone(),
                crate::server::auth::require_server_auth,
            ));

    let app = public_router
        .merge(plugin_web_assets)
        .merge(agena_api)
        .merge(server_api_routes)
        .merge(crate::server::mcp::router(mcp_state));
    let app = app
        .layer(TraceLayer::new_for_http())
        .merge(channel_webhooks);
    let app = crate::server::web_ui::attach(app, ui_dir);
    let app = app.layer(middleware::from_fn_with_state(
        shared_state.clone(),
        crate::server::preview::gateway::dispatch,
    ));
    let server_record =
        crate::server::server_record::publish_record(endpoint_url.clone(), &server_identity)?;

    tracing::info!(server_id = %server_identity.id, "Agena listening on {endpoint_url}");
    let (shutdown_error_tx, mut shutdown_error_rx) = tokio::sync::mpsc::channel(1);
    // Keep shutdown bounded. Hyper's graceful shutdown waits for every live
    // connection, but the WebSocket/SSE endpoints are intentionally
    // long-lived and can otherwise make Ctrl-C appear to do nothing forever.
    const SHUTDOWN_GRACE_PERIOD: Duration = Duration::from_secs(5);
    let (shutdown_started_tx, mut shutdown_started_rx) = tokio::sync::oneshot::channel();
    let preview_shutdown_runtime = shared_state.workspace_preview_runtime.clone();
    let mut server_task = tokio::spawn(async move {
        use axum::serve::ListenerExt as _;

        let listener = listener.tap_io(|tcp_stream| {
            let _ = tcp_stream.set_nodelay(true);
            let keepalive = socket2::TcpKeepalive::new()
                .with_time(Duration::from_secs(30))
                .with_interval(Duration::from_secs(10));
            let _ = socket2::SockRef::from(&*tcp_stream).set_tcp_keepalive(&keepalive);
        });
        axum::serve(listener, app)
            .with_graceful_shutdown(async move {
                if let Err(error) = wait_for_shutdown_signal().await {
                    // The serve future cannot return an error from its shutdown
                    // signal future, so carry it through a side channel and check
                    // it immediately after the server exits.
                    if let Err(send_error) = shutdown_error_tx.send(error).await {
                        tracing::error!(
                            diagnostic = %agena_failure::diagnostic::format_error_chain(&send_error.0),
                            "failed to deliver the server shutdown-signal registration error to the serve boundary"
                        );
                    }
                }
                let _ = shutdown_started_tx.send(());
            })
            .await
    });
    let finish_server_task =
        |task_result: Result<std::result::Result<(), std::io::Error>, tokio::task::JoinError>| {
            match task_result {
                Ok(result) => result.context("server exited unexpectedly"),
                Err(error) => Err(anyhow!("server task terminated unexpectedly: {error}")),
            }
        };
    let result = tokio::select! {
        task_result = &mut server_task => finish_server_task(task_result),
        _ = &mut shutdown_started_rx => {
            match tokio::time::timeout(SHUTDOWN_GRACE_PERIOD, &mut server_task).await {
                Ok(task_result) => finish_server_task(task_result),
                Err(_) => {
                    tracing::warn!(
                        timeout_secs = SHUTDOWN_GRACE_PERIOD.as_secs(),
                        "server graceful shutdown timed out; closing long-lived connections"
                    );
                    server_task.abort();
                    let _ = server_task.await;
                    Ok(())
                }
            }
        }
    };
    // The HTTP task can be aborted after its grace period. Resource draining
    // is owned by this outer boundary and must never be cancelled with it.
    // Preview persistence is finalized before the Runtime closes its kernel.
    let preview_result = preview_shutdown_runtime.shutdown().await;
    let runtime_result = runtime.shutdown_and_wait().await;
    drop(server_record);
    if let Err(error) = &preview_result {
        tracing::error!(%error, "failed to shut down preview processes");
    }
    if let Err(error) = &runtime_result {
        tracing::error!(%error, "failed to drain runtime during server shutdown");
    }
    runtime_result.context("failed to drain runtime during server shutdown")?;
    preview_result.context("failed to shut down preview processes")?;
    result?;
    if let Ok(error) = shutdown_error_rx.try_recv() {
        return Err(error).context("failed to listen for the server shutdown signal");
    }
    Ok(())
}
