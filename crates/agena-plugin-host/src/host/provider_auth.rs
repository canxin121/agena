//! Host-owned provider-auth RPCs and their transport execution scope.

use std::collections::BTreeSet;
use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;
use url::{Host, Url};

use super::{LoadedPlugin, PluginHost, transport_to_plugin_error};
use crate::sdk::host_api::{HostCallbackContext, current_host_callback_context};
use crate::sdk::provider_auth::{
    AuthMethodDescriptor, METHOD_DESCRIBE, METHOD_DISCOVER_MODELS, METHOD_FLOW_CONTINUE,
    METHOD_FLOW_START, METHOD_RESOLVE, METHOD_REVOKE, METHOD_SIGN_REQUEST,
    PROVIDER_AUTH_API_VERSION, PROVIDER_AUTH_SERVICE, ProviderAuthDescribeResponse,
};
use crate::sdk::{
    PluginError, PluginErrorKind, PluginServiceExport, PluginServiceInvokeInput, rpc::method,
};

const MAX_RESPONSE_BYTES: usize = 1024 * 1024;

struct ProviderAuthScope {
    authority_token: String,
    origins: Arc<[Url]>,
}

tokio::task_local! {
    static PROVIDER_AUTH_SCOPE: ProviderAuthScope;
}

/// The allowlist lives only on the outbound host task and is tied to its authority.
/// A nested call with a new authority or a callback deserialized from RPC cannot use it.
pub(crate) fn current_provider_auth_origins() -> Option<Arc<[Url]>> {
    let context = current_host_callback_context()?;
    if context.session_id.is_some() {
        return None;
    }
    let token = context.authority_token?;
    PROVIDER_AUTH_SCOPE
        .try_with(|scope| (scope.authority_token == token).then(|| Arc::clone(&scope.origins)))
        .ok()
        .flatten()
}

impl PluginHost {
    /// List the active plugins that export `agena.provider_auth` API v1.
    pub fn provider_auth_exporters(&self) -> Vec<String> {
        self.plugins
            .iter()
            .filter(|plugin| {
                provider_auth_export(plugin).is_some()
                    && self.provider_auth_plugin_is_active(plugin)
            })
            .map(|plugin| plugin.effect_scope.plugin_id().to_string())
            .collect()
    }

    /// Discover one plugin's auth methods and verify their ownership and network declarations.
    pub async fn describe_provider_auth_methods(
        &self,
        plugin_id: &str,
    ) -> Result<Vec<AuthMethodDescriptor>, PluginError> {
        let output = self
            .invoke_provider_auth_service(plugin_id, METHOD_DESCRIBE, serde_json::json!({}), &[])
            .await?;
        let ProviderAuthDescribeResponse { mut methods } =
            serde_json::from_value(output).map_err(|error| {
                PluginError::internal(format!("invalid provider-auth description: {error}"))
            })?;
        let mut ids = BTreeSet::new();
        for descriptor in &mut methods {
            if !descriptor.id.is_allowed_for_plugin(plugin_id) {
                return Err(PluginError::internal(format!(
                    "provider-auth method `{}` is outside plugin `{plugin_id}` ownership",
                    descriptor.id,
                )));
            }
            if !ids.insert(&descriptor.id) {
                return Err(PluginError::internal(format!(
                    "duplicate provider-auth method ID `{}`",
                    descriptor.id,
                )));
            }
            for origin in &descriptor.allowed_auth_origins {
                if parse_auth_origin(origin).is_none() {
                    return Err(PluginError::internal(format!(
                        "provider-auth method `{}` declares an invalid auth origin",
                        descriptor.id,
                    )));
                }
            }
            if !descriptor
                .allowed_endpoint_hosts
                .iter()
                .all(|host| valid_endpoint_host(host))
            {
                return Err(PluginError::internal(format!(
                    "provider-auth method `{}` declares an invalid endpoint host pattern",
                    descriptor.id,
                )));
            }
            descriptor.owner_plugin = Some(plugin_id.to_owned());
        }
        Ok(methods)
    }

    /// Invoke a pinned provider-auth v1 method without a chat session.
    /// `allowed_origins` is the host-approved network scope for sandboxed stdio.
    pub async fn invoke_provider_auth_service(
        &self,
        plugin_id: &str,
        method_name: &str,
        input: Value,
        allowed_origins: &[String],
    ) -> Result<Value, PluginError> {
        let key = plugin_id.parse().map_err(|error| {
            PluginError::invalid_params(format!("invalid provider-auth plugin ID: {error}"))
        })?;
        let plugin = self
            .plugins_by_id
            .get(&key)
            .filter(|plugin| self.provider_auth_plugin_is_active(plugin))
            .ok_or_else(|| PluginError::invalid_params("provider-auth plugin is not active"))?;
        let export = provider_auth_export(plugin).ok_or_else(|| {
            PluginError::invalid_params("plugin does not export agena.provider_auth API v1")
        })?;
        let timeout = Duration::from_secs(match method_name {
            METHOD_DESCRIBE => 5,
            METHOD_RESOLVE | METHOD_SIGN_REQUEST => 15,
            METHOD_FLOW_START | METHOD_FLOW_CONTINUE | METHOD_DISCOVER_MODELS | METHOD_REVOKE => 30,
            _ => {
                return Err(PluginError::invalid_params(
                    "unsupported provider-auth method",
                ));
            }
        });
        let contract = export
            .methods
            .iter()
            .find(|method| method.id == method_name)
            .ok_or_else(|| PluginError::invalid_params("provider-auth method is not exported"))?;
        contract.input.validate_value(&input).map_err(|error| {
            PluginError::invalid_params(format!("invalid provider-auth input: {error}"))
        })?;
        let mut origins = allowed_origins
            .iter()
            .map(|origin| {
                parse_auth_origin(origin).ok_or_else(|| {
                    PluginError::invalid_params("invalid approved provider-auth origin")
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        origins.sort_unstable_by(|left, right| left.as_str().cmp(right.as_str()));
        origins.dedup();

        let request = PluginServiceInvokeInput {
            service: PROVIDER_AUTH_SERVICE.into(),
            api_version: PROVIDER_AUTH_API_VERSION,
            method: method_name.into(),
            input,
        };
        let params = serde_json::to_value(request)
            .map_err(|error| PluginError::invalid_params_error(&error))?;
        let call = self._host_handle.run_in_authorized_callback_context(
            &key,
            HostCallbackContext {
                sandbox_enabled: Some(self.sandbox_enabled),
                ..HostCallbackContext::default()
            },
            async {
                let authority_token = current_host_callback_context()
                    .and_then(|context| context.authority_token)
                    .expect("authorized plugin invocation has an authority token");
                PROVIDER_AUTH_SCOPE
                    .scope(
                        ProviderAuthScope {
                            authority_token,
                            origins: origins.into(),
                        },
                        plugin.transport.dispatch(method::SERVICE_INVOKE, params),
                    )
                    .await
            },
        );
        let output = tokio::time::timeout(timeout, call)
            .await
            .map_err(|_| {
                PluginError::from_kind(
                    PluginErrorKind::Timeout,
                    format!(
                        "provider-auth method `{method_name}` timed out after {} seconds",
                        timeout.as_secs()
                    ),
                )
            })?
            .map_err(transport_to_plugin_error)?;
        if serde_json::to_vec(&output)
            .map_err(|error| PluginError::internal_error(&error))?
            .len()
            > MAX_RESPONSE_BYTES
        {
            return Err(PluginError::internal("provider-auth output exceeds 1 MiB"));
        }
        contract.output.validate_value(&output).map_err(|error| {
            PluginError::internal(format!("invalid provider-auth output: {error}"))
        })?;
        Ok(output)
    }

    fn provider_auth_plugin_is_active(&self, plugin: &LoadedPlugin) -> bool {
        plugin.effect_scope.is_accepting()
            && self
                ._host_handle
                .is_current_effect_scope(plugin.effect_scope.plugin_id(), &plugin.effect_scope)
    }
}

fn provider_auth_export(plugin: &LoadedPlugin) -> Option<&PluginServiceExport> {
    plugin.manifest.services.exports.iter().find(|export| {
        export.id == PROVIDER_AUTH_SERVICE && export.api_version == PROVIDER_AUTH_API_VERSION
    })
}

fn parse_auth_origin(origin: &str) -> Option<Url> {
    let (_, authority) = origin.split_once("://")?;
    let authority = authority.strip_suffix('/').unwrap_or(authority);
    // Reject credentials and path suffixes before URL normalization.
    if authority.ends_with(':')
        || authority.contains(['/', '\\', '@', '?', '#'])
        || origin
            .chars()
            .any(|ch| ch.is_control() || ch.is_whitespace())
    {
        return None;
    }
    let url = Url::parse(origin).ok()?;
    let loopback = match url.host()? {
        Host::Domain(host) if valid_dns_host(host) => host.trim_end_matches('.') == "localhost",
        Host::Ipv4(host) => host.is_loopback(),
        Host::Ipv6(host) => IpAddr::V6(host).to_canonical().is_loopback(),
        Host::Domain(_) => return None,
    };
    (url.port() != Some(0) && (url.scheme() == "https" || (url.scheme() == "http" && loopback)))
        .then_some(url)
}

fn valid_endpoint_host(pattern: &str) -> bool {
    if let Some(prefix) = pattern.strip_suffix(".*") {
        return !prefix.is_empty()
            && !prefix.contains(['.', '*', '%'])
            && !prefix.starts_with('-')
            && !prefix.ends_with('-')
            && prefix
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-');
    }
    let (wildcard, host) = pattern
        .strip_prefix("*.")
        .map_or((false, pattern), |host| (true, host));
    if host.contains(['%', '*']) || host.chars().any(char::is_whitespace) {
        return false;
    }
    if !wildcard && host.parse::<IpAddr>().is_ok() {
        return true;
    }
    match Host::parse(host) {
        Ok(Host::Domain(host)) => valid_dns_host(&host),
        Ok(Host::Ipv4(_) | Host::Ipv6(_)) => !wildcard,
        Err(_) => false,
    }
}

fn valid_dns_host(host: &str) -> bool {
    let host = host.strip_suffix('.').unwrap_or(host);
    host.len() <= 253
        && host.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
}

#[cfg(test)]
mod tests;
