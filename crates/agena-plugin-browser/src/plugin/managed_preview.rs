//! Narrow browser authorization for a host-owned preview run. A preview ID
//! never becomes a general exception to the public-network request policy.

use super::{BrowserOpenInput, ManagedPreviewTarget, PluginError, SdkResult};

pub(super) const POLICY_DESCRIPTION: &str = "Managed preview: document navigation stays on the exact preview origin; external fetch/WebSocket connections, frames, workers and popups are restricted. Access still requires live host network permission for the actual upstream URL. Other HTTP resources retain public-network permission checks. A policy-blocked request is not an application failure.";

pub(super) enum OpenTarget<'a> {
    Public(&'a str),
    Preview(&'a str),
}

pub(super) fn open_target(input: &BrowserOpenInput) -> SdkResult<OpenTarget<'_>> {
    match (&input.url, &input.preview_id) {
        (Some(url), None) if !url.trim().is_empty() => Ok(OpenTarget::Public(url.trim())),
        (None, Some(id)) if !id.trim().is_empty() => Ok(OpenTarget::Preview(id.trim())),
        _ => Err(PluginError::invalid_params(
            "supply exactly one nonempty url or preview_id; use browser.list to discover owned previews",
        )),
    }
}

pub(super) fn denied(message: impl Into<String>) -> PluginError {
    PluginError::from_kind(
        agena_plugin_host::sdk::PluginErrorKind::PolicyDenied,
        format!("managed preview access denied: {}", message.into()),
    )
}

/// Scope matching alone is not permission to contact the upstream server.
pub(super) async fn within_scope(
    preview: Option<&ManagedPreviewTarget>,
    url: &url::Url,
    is_document: bool,
) -> SdkResult<bool> {
    let Some(preview) = preview else {
        return Ok(false);
    };
    preview.validate().await.map_err(denied)?;
    if preview.contains_url(url) {
        return Ok(true);
    }
    if is_document {
        return Err(denied(
            "document navigation is outside the authorized preview origin; use a separate browser.open with a public URL",
        ));
    }
    Ok(false)
}

/// Owning a running child does not establish ownership of an arbitrary port.
/// Always ask the host about the real upstream, not the capability hostname;
/// the host validates the active call authority and its current permission rule.
pub(super) async fn require_upstream_permission(
    preview: &ManagedPreviewTarget,
    host: &dyn super::HostClient,
) -> SdkResult<()> {
    preview.validate().await.map_err(denied)?;
    let context = agena_plugin_host::sdk::host_api::current_host_callback_context();
    if context.is_none_or(|context| context.session_id.is_none() || context.call_id.is_none()) {
        return Err(denied(
            "upstream network authorization requires an active tool call",
        ));
    }
    host.require_network_permission(preview.upstream_url().to_string())
        .await?;
    // Permission approval can wait; stopping or replacing the run during that
    // wait must not activate an already retired grant.
    preview.validate().await.map_err(denied)
}

pub(super) async fn require_operator_permission(
    preview: &ManagedPreviewTarget,
    network: &dyn agena_plugin_sdk::browser::BrowserNetworkAuthority,
) -> SdkResult<()> {
    preview.validate().await.map_err(denied)?;
    network
        .require(preview.upstream_url().as_str(), &[])
        .await?;
    preview.validate().await.map_err(denied)
}

/// True skips only the public-IP prohibition. Both the run lease and ordinary
/// user/host permission must have passed before the request can continue.
pub(super) async fn authorize_request(
    preview: Option<&ManagedPreviewTarget>,
    url: &url::Url,
    is_document: bool,
    host: &dyn super::HostClient,
) -> SdkResult<bool> {
    if !within_scope(preview, url, is_document).await? {
        return Ok(false);
    }
    let preview = preview.expect("scope matching requires a preview");
    require_upstream_permission(preview, host).await?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use agena_plugin_host::sdk::{
        ToolInvokeOutput, async_trait,
        hooks::{EventEnvelope, EventFilter},
        host_api::{
            EventSubscription, HostCallbackContext, HostClient, LogLevel,
            run_in_isolated_host_callback_context,
        },
    };
    use agena_web::managed_preview::ManagedPreviewLease;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    struct PermissionHost {
        allowed: AtomicBool,
        requests: std::sync::Mutex<Vec<String>>,
    }

    impl PermissionHost {
        fn allowed() -> Self {
            Self {
                allowed: AtomicBool::new(true),
                requests: std::sync::Mutex::new(Vec::new()),
            }
        }
    }

    #[async_trait]
    impl HostClient for PermissionHost {
        async fn log(&self, _level: LogLevel, _message: String, _fields: serde_json::Value) {}
        async fn publish_event(&self, _event: EventEnvelope) -> SdkResult<()> {
            Err(denied("unused host capability"))
        }
        async fn subscribe_events(&self, _filter: EventFilter) -> SdkResult<EventSubscription> {
            Err(denied("unused host capability"))
        }
        async fn read_config(&self, _path: Option<String>) -> SdkResult<serde_json::Value> {
            Err(denied("unused host capability"))
        }
        async fn invoke_tool(
            &self,
            _tool: String,
            _input: serde_json::Value,
        ) -> SdkResult<ToolInvokeOutput> {
            Err(denied("unused host capability"))
        }
        async fn require_network_permission(&self, target: String) -> SdkResult<()> {
            self.requests.lock().unwrap().push(target);
            if self.allowed.load(Ordering::Acquire) {
                Ok(())
            } else {
                Err(denied("upstream denied by user network policy"))
            }
        }
    }

    #[async_trait]
    impl agena_plugin_sdk::browser::BrowserNetworkAuthority for PermissionHost {
        async fn require(&self, target: &str, _: &[std::net::SocketAddr]) -> SdkResult<()> {
            self.require_network_permission(target.to_owned()).await
        }
    }

    struct Lease(AtomicBool);
    impl ManagedPreviewLease for Lease {
        fn validate(&self) -> futures_util::future::BoxFuture<'_, Result<(), String>> {
            Box::pin(async move {
                if self.0.load(Ordering::Acquire) {
                    Ok(())
                } else {
                    Err("run revoked".into())
                }
            })
        }
    }

    fn target() -> (ManagedPreviewTarget, Arc<Lease>) {
        let lease = Arc::new(Lease(AtomicBool::new(true)));
        (
            ManagedPreviewTarget::new(
                "preview-1".into(),
                "generation-1".into(),
                url::Url::parse("http://p-owned.localhost:8080/").unwrap(),
                lease.clone(),
                url::Url::parse("http://127.0.0.1:5173/").unwrap(),
            ),
            lease,
        )
    }

    #[tokio::test]
    async fn stored_operator_authority_checks_live_permissions_and_preview_lease() {
        let (preview, lease) = target();
        let authority = PermissionHost::allowed();
        require_operator_permission(&preview, &authority)
            .await
            .unwrap();
        authority.allowed.store(false, Ordering::Release);
        let denied = require_operator_permission(&preview, &authority)
            .await
            .unwrap_err();
        assert_eq!(
            denied.kind,
            agena_plugin_host::sdk::PluginErrorKind::PolicyDenied
        );
        lease.0.store(false, Ordering::Release);
        let denied = require_operator_permission(&preview, &authority)
            .await
            .unwrap_err();
        assert_eq!(
            denied.kind,
            agena_plugin_host::sdk::PluginErrorKind::PolicyDenied
        );
        assert_eq!(
            authority.requests.lock().unwrap().as_slice(),
            ["http://127.0.0.1:5173/"; 2]
        );
    }

    #[tokio::test]
    async fn managed_requests_check_exact_origin_and_each_run_lease() {
        let (preview, lease) = target();
        let own = url::Url::parse("http://p-owned.localhost:8080/api/data").unwrap();
        assert!(within_scope(Some(&preview), &own, true).await.unwrap());
        assert!(within_scope(Some(&preview), &own, false).await.unwrap());
        for raw in [
            "http://localhost:8080/api/v1/sessions",
            "http://p-other.localhost:8080/",
            "http://p-owned.localhost:9999/",
            "http://127.0.0.1:3000/",
            "http://user@p-owned.localhost:8080/",
            "https://example.com/",
            "file:///etc/passwd",
        ] {
            let url = url::Url::parse(raw).unwrap();
            let error = within_scope(Some(&preview), &url, true).await.unwrap_err();
            assert_eq!(
                error.kind,
                agena_plugin_host::sdk::PluginErrorKind::PolicyDenied
            );
            assert!(!within_scope(Some(&preview), &url, false).await.unwrap());
        }
        lease.0.store(false, Ordering::Release);
        assert!(within_scope(Some(&preview), &own, true).await.is_err());
        assert!(within_scope(Some(&preview), &own, false).await.is_err());
        // Revocation also stops new third-party resources from an old page.
        assert!(
            within_scope(
                Some(&preview),
                &url::Url::parse("https://example.com/x.js").unwrap(),
                false
            )
            .await
            .is_err()
        );
    }

    #[tokio::test]
    async fn revoked_preview_refuses_access_before_contacting_the_host() {
        let (preview, lease) = target();
        let host = PermissionHost::allowed();
        let context = HostCallbackContext {
            session_id: Some(31),
            call_id: Some(47),
            ..Default::default()
        };
        lease.0.store(false, Ordering::Release);
        run_in_isolated_host_callback_context(context, async {
            let error = require_upstream_permission(&preview, &host)
                .await
                .unwrap_err();
            assert_eq!(
                error.kind,
                agena_plugin_host::sdk::PluginErrorKind::PolicyDenied
            );
            assert!(host.requests.lock().unwrap().is_empty());
        })
        .await;
    }

    #[tokio::test]
    async fn managed_requests_authorize_the_real_upstream_on_every_request() {
        let (preview, _lease) = target();
        let host = PermissionHost::allowed();
        let context = HostCallbackContext {
            session_id: Some(31),
            call_id: Some(47),
            ..Default::default()
        };
        run_in_isolated_host_callback_context(context, async {
            assert!(
                authorize_request(Some(&preview), preview.url(), true, &host)
                    .await
                    .unwrap()
            );
            host.allowed.store(false, Ordering::Release);
            let error = authorize_request(Some(&preview), preview.url(), false, &host)
                .await
                .unwrap_err();
            assert_eq!(
                error.kind,
                agena_plugin_host::sdk::PluginErrorKind::PolicyDenied
            );
        })
        .await;
        assert_eq!(
            *host.requests.lock().unwrap(),
            vec![
                "http://127.0.0.1:5173/".to_string(),
                "http://127.0.0.1:5173/".to_string(),
            ]
        );
    }

    #[tokio::test]
    async fn managed_background_requests_need_an_active_host_call() {
        let (preview, _lease) = target();
        let host = PermissionHost::allowed();
        assert!(
            authorize_request(Some(&preview), preview.url(), false, &host)
                .await
                .is_err()
        );
        run_in_isolated_host_callback_context(HostCallbackContext::default(), async {
            assert!(
                authorize_request(Some(&preview), preview.url(), false, &host)
                    .await
                    .is_err()
            );
        })
        .await;
        assert!(host.requests.lock().unwrap().is_empty());
    }
}
