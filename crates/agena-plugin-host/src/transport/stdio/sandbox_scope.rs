//! Bind callbacks to the process and live requests that received their authority.

use std::collections::{BTreeSet, HashMap};
use std::net::IpAddr;
use std::sync::{Arc, Mutex, RwLock};

use agena_domain::{
    NetworkEgressConfig, NetworkPeerConfig, NetworkPermissionConfig, NetworkPortConfig,
    NetworkProtocol, NetworkRuleConfig,
};
use agena_process::sandbox::SandboxNetwork;
use url::{Host, Url};

use crate::error::TransportError;
use crate::sdk::host_api::HostCallbackContext;
use crate::sdk::{PluginError, PluginErrorKind};

/// Compile a host-approved origin list to the native sandbox's exact TCP endpoints.
pub(super) async fn provider_auth_network(
    origins: &[Url],
) -> Result<SandboxNetwork, TransportError> {
    let mut endpoints = BTreeSet::new();
    let mut needs_dns = false;
    for origin in origins {
        let port = origin
            .port_or_known_default()
            .expect("approved origin has a port");
        let addresses = match origin.host().expect("approved origin has a host") {
            Host::Ipv4(address) => vec![address.into()],
            Host::Ipv6(address) => vec![IpAddr::V6(address).to_canonical()],
            Host::Domain(host) => {
                needs_dns |= host.trim_end_matches('.') != "localhost";
                agena_process::pinned_dns::resolve_async(host, port)
                    .await?
                    .iter()
                    .map(|address| address.ip().to_canonical())
                    .filter(|address| origin.scheme() == "https" || address.is_loopback())
                    .collect()
            }
        };
        if addresses.is_empty() {
            return Err(
                denied("approved provider-auth origin resolved to no usable addresses").into(),
            );
        }
        endpoints.extend(addresses.into_iter().map(|address| (address, port)));
    }

    let mut allow = endpoints
        .into_iter()
        .map(|(address, port)| endpoint_rule(address, port, &[NetworkProtocol::Tcp]))
        .collect::<Vec<_>>();
    if needs_dns {
        let resolvers = super::SANDBOX_WORKERS
            .run(resolver_addresses)
            .await
            .map_err(|error| {
                TransportError::Io(format!("could not read DNS resolver settings: {error}"))
            })?;
        allow.extend(resolvers.into_iter().map(|address| {
            endpoint_rule(address, 53, &[NetworkProtocol::Udp, NetworkProtocol::Tcp])
        }));
    }
    let policy = NetworkPermissionConfig {
        egress: Some(NetworkEgressConfig {
            allow: Some(allow),
            ..Default::default()
        }),
        ..Default::default()
    }
    .resolved();
    Ok(SandboxNetwork::Native { policy })
}

fn endpoint_rule(address: IpAddr, port: u16, protocols: &[NetworkProtocol]) -> NetworkRuleConfig {
    let prefix = if address.is_ipv4() { 32 } else { 128 };
    NetworkRuleConfig {
        to: Some(vec![NetworkPeerConfig {
            cidr: format!("{address}/{prefix}"),
            except: vec![],
        }]),
        ports: Some(
            protocols
                .iter()
                .map(|protocol| NetworkPortConfig {
                    protocol: Some(*protocol),
                    port: Some(port),
                    end_port: None,
                })
                .collect(),
        ),
    }
}

#[cfg(target_os = "linux")]
fn resolver_addresses() -> BTreeSet<IpAddr> {
    let mut addresses: BTreeSet<_> = std::fs::read_to_string("/etc/resolv.conf")
        .unwrap_or_default()
        .lines()
        .filter_map(|line| {
            let mut words = line.split(['#', ';']).next()?.split_whitespace();
            if words.next() != Some("nameserver") {
                return None;
            }
            Some(words.next()?.parse::<IpAddr>().ok()?.to_canonical())
        })
        .collect();
    // MXC pins loopback-only resolver configurations to its DNS forwarder.
    if !addresses.is_empty() && addresses.iter().all(IpAddr::is_loopback) {
        return BTreeSet::from([[10, 0, 2, 3].into()]);
    }
    addresses.retain(|address| !address.is_loopback());
    addresses
}

#[cfg(not(target_os = "linux"))]
fn resolver_addresses() -> BTreeSet<IpAddr> {
    BTreeSet::new()
}

#[derive(Clone, PartialEq, Eq)]
struct BoundScope {
    plugin_id: Option<String>,
    session_id: Option<i64>,
    workspace_root: Option<String>,
    call_id: Option<i64>,
    call_bound: bool,
}

impl BoundScope {
    fn accepts(&self, context: &HostCallbackContext) -> bool {
        self.plugin_id == context.plugin_id
            && self.session_id == context.session_id
            && self.workspace_root == context.workspace_root
            && (!self.call_bound || self.call_id == context.call_id)
            && context.authority_token.is_some()
    }
}

#[derive(Default)]
pub(super) struct CallbackBoundary {
    scope: RwLock<Option<BoundScope>>,
    authorities: Mutex<HashMap<String, usize>>,
}

impl CallbackBoundary {
    pub(super) fn restrict(
        &self,
        context: &HostCallbackContext,
        call_bound: bool,
    ) -> Result<(), PluginError> {
        if context.authority_token.is_none() {
            return Err(denied(
                "scoped plugin process requires an active host authority",
            ));
        }
        let bound = BoundScope {
            plugin_id: context.plugin_id.clone(),
            session_id: context.session_id,
            workspace_root: context.workspace_root.clone(),
            call_id: context.call_id,
            call_bound,
        };
        let mut scope = self
            .scope
            .write()
            .unwrap_or_else(|error| error.into_inner());
        if scope.as_ref().is_some_and(|current| current != &bound) {
            return Err(denied("plugin process callback scope cannot be changed"));
        }
        *scope = Some(bound);
        Ok(())
    }

    pub(super) fn is_restricted(&self) -> bool {
        self.scope
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .is_some()
    }

    pub(super) fn admit(
        self: &Arc<Self>,
        context: Option<&HostCallbackContext>,
    ) -> Result<CallbackLease, PluginError> {
        if let Some(scope) = self
            .scope
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .as_ref()
            && context.is_none_or(|context| !scope.accepts(context))
        {
            return Err(denied(
                "outbound call does not match the plugin process scope",
            ));
        }
        let token = context.and_then(|context| context.authority_token.clone());
        if let Some(token) = &token {
            *self
                .authorities
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .entry(token.clone())
                .or_default() += 1;
        }
        Ok(CallbackLease {
            boundary: self.clone(),
            token,
        })
    }

    pub(super) fn validate(&self, params: &serde_json::Value) -> Result<(), PluginError> {
        let scope = self.scope.read().unwrap_or_else(|error| error.into_inner());
        let Some(scope) = scope.as_ref() else {
            return Ok(());
        };
        let context = params
            .get("context")
            .cloned()
            .and_then(|value| serde_json::from_value::<HostCallbackContext>(value).ok())
            .ok_or_else(|| denied("scoped plugin callback is missing its host authority"))?;
        if !scope.accepts(&context) {
            return Err(denied("plugin callback belongs to another process scope"));
        }
        let token = context
            .authority_token
            .as_ref()
            .ok_or_else(|| denied("scoped plugin callback is missing its host authority"))?;
        if !self
            .authorities
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .contains_key(token)
        {
            return Err(denied(
                "plugin callback authority was not issued to an active request in this process",
            ));
        }
        Ok(())
    }
}

pub(super) struct CallbackLease {
    boundary: Arc<CallbackBoundary>,
    token: Option<String>,
}

impl Drop for CallbackLease {
    fn drop(&mut self) {
        let Some(token) = &self.token else {
            return;
        };
        let mut authorities = self
            .boundary
            .authorities
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some(count) = authorities.get_mut(token) {
            *count -= 1;
            if *count == 0 {
                authorities.remove(token);
            }
        }
    }
}

fn denied(message: &str) -> PluginError {
    PluginError::from_kind(PluginErrorKind::PolicyDenied, message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use agena_domain::{NetworkAction, NetworkIngressConfig};

    #[tokio::test]
    async fn provider_auth_network_allows_only_approved_tcp_addresses_and_ports() {
        let origins = [
            "https://192.0.2.12".parse().unwrap(),
            "https://192.0.2.12:443/".parse().unwrap(),
            "https://[2001:db8::1]:8443".parse().unwrap(),
        ];
        let SandboxNetwork::Native { policy } = provider_auth_network(&origins).await.unwrap()
        else {
            panic!("expected a native provider-auth policy");
        };
        assert_eq!(
            policy.ingress,
            Some(NetworkIngressConfig {
                default: Some(NetworkAction::Deny),
                host_loopback: Some(NetworkAction::Deny),
            })
        );
        let egress = policy.egress.unwrap();
        assert_eq!(egress.default, Some(NetworkAction::Deny));
        let rules = egress.allow.unwrap();
        let endpoints = rules
            .iter()
            .map(|rule| {
                let [peer] = rule.to.as_deref().unwrap() else {
                    panic!("expected one peer");
                };
                let [port] = rule.ports.as_deref().unwrap() else {
                    panic!("expected one port");
                };
                assert!(peer.except.is_empty());
                assert_eq!(port.protocol, Some(NetworkProtocol::Tcp));
                assert_eq!(port.end_port, None);
                (peer.cidr.as_str(), port.port.unwrap())
            })
            .collect::<Vec<_>>();
        assert_eq!(
            endpoints,
            [("192.0.2.12/32", 443), ("2001:db8::1/128", 8443)]
        );
    }

    fn context(token: &str) -> HostCallbackContext {
        HostCallbackContext {
            plugin_id: Some("test.scoped".into()),
            session_id: Some(10),
            call_id: Some(20),
            workspace_root: Some("/workspace".into()),
            authority_token: Some(token.into()),
            ..Default::default()
        }
    }

    #[test]
    fn callbacks_cannot_borrow_another_process_active_authority() {
        let first = Arc::new(CallbackBoundary::default());
        let second = Arc::new(CallbackBoundary::default());
        let context = context("live-token");
        first.restrict(&context, false).unwrap();
        second.restrict(&context, false).unwrap();
        let _request = first.admit(Some(&context)).unwrap();
        let params = serde_json::json!({"context": context});
        assert!(first.validate(&params).is_ok());
        assert!(second.validate(&params).is_err());
    }

    #[test]
    fn callback_authority_ends_with_its_last_request_or_stream_lease() {
        let boundary = Arc::new(CallbackBoundary::default());
        let context = context("live-token");
        boundary.restrict(&context, false).unwrap();
        let first = boundary.admit(Some(&context)).unwrap();
        let second = boundary.admit(Some(&context)).unwrap();
        let params = serde_json::json!({"context": context});
        drop(first);
        assert!(boundary.validate(&params).is_ok());
        drop(second);
        assert!(boundary.validate(&params).is_err());
    }

    #[test]
    fn callback_scope_rejects_session_and_one_call_grant_changes() {
        let boundary = Arc::new(CallbackBoundary::default());
        let context = context("live-token");
        boundary.restrict(&context, true).unwrap();
        let _request = boundary.admit(Some(&context)).unwrap();
        let mut other = context.clone();
        other.session_id = Some(11);
        assert!(boundary.admit(Some(&other)).is_err());
        assert!(
            boundary
                .validate(&serde_json::json!({"context": other}))
                .is_err()
        );
        let mut other = context;
        other.call_id = Some(21);
        assert!(boundary.admit(Some(&other)).is_err());
        assert!(
            boundary
                .validate(&serde_json::json!({"context": other}))
                .is_err()
        );
        assert!(boundary.validate(&serde_json::json!({})).is_err());
    }
}
