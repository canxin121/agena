//! Public hostnames support common Fake-IP DNS pools automatically. Operators
//! can add exact custom synthetic subnets; tool inputs cannot change policy.
use std::collections::{BTreeMap, BTreeSet};
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex, OnceLock};

use agena_plugin_host::{
    PluginError,
    sdk::{PluginErrorKind, Result as SdkResult, host_api::HostClient, permission_wait::Deadline},
};
use agena_web::{
    WebHttpRoute,
    network::{is_fake_ip, is_public_hostname, is_public_ip},
};
use ipnet::IpNet;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Network proxy and synthetic DNS configuration for outbound web and browser
/// plugin requests.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct WebNetworkConfig {
    /// None uses standard environment/OS proxies. Empty forces direct access.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proxy: Option<String>,
    /// Additional synthetic DNS ranges managed by a local TUN proxy.
    /// Common IPv4/IPv6 pools work even when this list is empty.
    pub fake_ip_ranges: Vec<String>,
}

impl std::fmt::Debug for WebNetworkConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WebNetworkConfig")
            .field("proxy", &self.proxy.as_ref().map(|_| "<configured>"))
            .field("fake_ip_ranges", &self.fake_ip_ranges)
            .finish()
    }
}

type FakeIpRangeCache = BTreeMap<Vec<String>, Arc<[IpNet]>>;
static FAKE_IP_RANGES: OnceLock<Mutex<FakeIpRangeCache>> = OnceLock::new();

fn compiled_fake_ip_ranges(fake_ip_ranges: &[String]) -> SdkResult<Option<Arc<[IpNet]>>> {
    if fake_ip_ranges.is_empty() {
        return Ok(None);
    }
    let mut cache = FAKE_IP_RANGES
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if let Some(compiled) = cache.get(fake_ip_ranges) {
        return Ok(Some(Arc::clone(compiled)));
    }
    let compiled: Arc<[IpNet]> = parse_fake_ip_ranges(fake_ip_ranges)?.into();
    // Settings can be reloaded repeatedly. Bound the number of old lists
    // retained while using their exact contents as the cache key.
    if cache.len() >= 64 {
        cache.pop_first();
    }
    cache.insert(fake_ip_ranges.to_vec(), Arc::clone(&compiled));
    Ok(Some(compiled))
}

fn parse_fake_ip_ranges(fake_ip_ranges: &[String]) -> SdkResult<Vec<IpNet>> {
    if fake_ip_ranges.len() > 16 {
        return Err(PluginError::invalid_params(
            "network.fake_ip_ranges accepts at most 16 synthetic CIDRs",
        ));
    }
    fake_ip_ranges.iter().map(|value| {
        let range = value.parse::<IpNet>().map_err(|_| PluginError::invalid_params(
            "network.fake_ip_ranges entries must be canonical IPv4 or IPv6 CIDRs",
        ))?;
        let valid = match range {
            IpNet::V4(net) => net.prefix_len() >= 15
                && net.addr().octets()[0] == 198
                && matches!(net.addr().octets()[1], 18 | 19),
            IpNet::V6(net) => {
                let segments = net.addr().segments();
                (net.prefix_len() >= 64 && net.addr().is_unique_local())
                    || (net.prefix_len() >= 18
                        && segments[0] == 0xfc00
                        && segments[1] & 0xc000 == 0)
            },
        };
        if !valid || range.addr() != range.network() {
            return Err(PluginError::invalid_params(
                "network.fake_ip_ranges requires canonical subnets of 198.18.0.0/15, fc00::/18 or IPv6 ULA /64 or narrower; configure only the exact ranges owned by your local TUN proxy",
            ));
        }
        Ok(range)
    }).collect()
}

/// Validates that `fake_ip_ranges` contains at most 16 canonical synthetic
/// CIDRs within the permitted Fake-IP address spaces (`198.18.0.0/15`,
/// `fc00::/18`, or IPv6 ULA `/64` and narrower).
pub fn validate_fake_ip_ranges(fake_ip_ranges: &[String]) -> SdkResult<()> {
    compiled_fake_ip_ranges(fake_ip_ranges).map(|_| ())
}

/// Validates both the optional proxy URL scheme/host and any configured
/// synthetic `fake_ip_ranges` in `config`.
pub fn validate_config(config: &WebNetworkConfig) -> SdkResult<()> {
    if let Some(proxy) = config.proxy.as_deref().filter(|s| !s.is_empty()) {
        let proxy = if proxy.contains("://") {
            proxy.to_owned()
        } else {
            format!("http://{proxy}")
        };
        let url = url::Url::parse(&proxy).map_err(|_| {
            PluginError::invalid_params("network.proxy must be an HTTP(S) or SOCKS proxy URL")
        })?;
        if url.host_str().is_none()
            || !matches!(
                url.scheme(),
                "http" | "https" | "socks4" | "socks4a" | "socks5" | "socks5h"
            )
        {
            return Err(PluginError::invalid_params(
                "network.proxy must be an HTTP(S) or SOCKS proxy URL",
            ));
        }
    }
    validate_fake_ip_ranges(&config.fake_ip_ranges)
}

/// With remote DNS, local DNS results are neither used nor authoritative.
/// The explicitly configured proxy is trusted to route public domain names;
/// literal private addresses and local hostnames still cannot enter this path.
pub fn validate_proxy_target(url: &url::Url) -> SdkResult<()> {
    validate_http_target(url)?;
    let public = match url.host() {
        Some(url::Host::Ipv4(ip)) => is_public_ip(ip.into()),
        Some(url::Host::Ipv6(ip)) => is_public_ip(ip.into()),
        Some(url::Host::Domain(_)) => public_hostname(url),
        None => false,
    };
    if !public {
        return Err(PluginError::from_kind(
            PluginErrorKind::PolicyDenied,
            "web proxy requests require a public destination hostname or IP address",
        ));
    }
    Ok(())
}

fn validate_http_target(url: &url::Url) -> SdkResult<()> {
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(PluginError::invalid_params(
            "web requests require HTTP(S) without URL credentials",
        ));
    }
    Ok(())
}

fn public_hostname(url: &url::Url) -> bool {
    let Some(url::Host::Domain(host)) = url.host() else {
        return false;
    };
    is_public_hostname(host)
}

fn address_allowed(address: IpAddr, allow_fake: bool, ranges: &[IpNet]) -> bool {
    let normalized = match address {
        IpAddr::V6(ip) => ip.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(ip.into()),
        ip => ip,
    };
    is_public_ip(address)
        || (allow_fake
            && (is_fake_ip(address) || ranges.iter().any(|range| range.contains(&normalized))))
}

fn denied_address(url: &url::Url, address: SocketAddr) -> PluginError {
    PluginError::from_kind(
        agena_plugin_host::sdk::PluginErrorKind::PolicyDenied,
        format!(
            "web URL host `{}` resolves to non-public address `{address}`; public hostnames support common TUN Fake-IP pools automatically; configure additional synthetic ranges in the calling plugin settings",
            url.host_str().unwrap_or_default(),
        ),
    )
}

/// Browsers resolve independently, so every answer must be acceptable.
fn validate_addresses(
    url: &url::Url,
    addresses: impl IntoIterator<Item = SocketAddr>,
    fake_ip_ranges: &[String],
) -> SdkResult<()> {
    validate_proxy_target(url)?;
    let ranges = compiled_fake_ip_ranges(fake_ip_ranges)?;
    let ranges = ranges.as_deref().unwrap_or_default();
    let allow_fake = public_hostname(url);
    for address in addresses {
        if !address_allowed(address.ip(), allow_fake, ranges) {
            return Err(denied_address(url, address));
        }
    }
    Ok(())
}

/// Ordinary HTTP clients pin this filtered list. A bad IPv6 answer must not
/// suppress a working IPv4 route or reach the connector as a fallback.
pub fn permitted_addresses(
    url: &url::Url,
    addresses: Vec<SocketAddr>,
    config: &WebNetworkConfig,
) -> SdkResult<Vec<SocketAddr>> {
    validate_proxy_target(url)?;
    let ranges = compiled_fake_ip_ranges(&config.fake_ip_ranges)?;
    let ranges = ranges.as_deref().unwrap_or_default();
    let allow_fake = public_hostname(url);
    let first = addresses
        .first()
        .copied()
        .ok_or_else(|| PluginError::internal("web URL DNS lookup returned no addresses"))?;
    let permitted: Vec<_> = addresses
        .into_iter()
        .filter(|address| address_allowed(address.ip(), allow_fake, ranges))
        .collect();
    if permitted.is_empty() {
        return Err(denied_address(url, first));
    }
    Ok(permitted)
}

/// Check every candidate address before allowing a Chrome request. Chrome
/// resolves destinations again when it connects.
pub async fn require_browser_target(
    url: &url::Url,
    fake_ip_ranges: &[String],
    host: &dyn HostClient,
) -> SdkResult<()> {
    host.require_network_permission(url.to_string()).await?;
    let addresses = resolve_browser_addresses(url, fake_ip_ranges).await?;
    authorized_network_addresses(url, addresses, host, true).await?;
    Ok(())
}

/// Resolves DNS addresses for a browser navigation target `url` and verifies
/// that every candidate address is public or falls within allowed Fake-IP
/// ranges.
pub async fn resolve_browser_addresses(
    url: &url::Url,
    fake_ip_ranges: &[String],
) -> SdkResult<Vec<SocketAddr>> {
    validate_proxy_target(url)?;
    let addresses = resolve_network_addresses(url, false).await?;
    validate_addresses(url, addresses.iter().copied(), fake_ip_ranges)?;
    Ok(addresses)
}

/// Checks each resolved `SocketAddr` for `url` against the host's network
/// permission policy, returning the authorized subset.
///
/// When `require_all` is `true`, any single denied or unapproved address fails
/// immediately with `PluginErrorKind::PolicyDenied`. Otherwise, the call fails
/// only if no resolved address is permitted.
pub async fn authorized_network_addresses(
    url: &url::Url,
    addresses: Vec<std::net::SocketAddr>,
    host: &dyn HostClient,
    require_all: bool,
) -> SdkResult<Vec<std::net::SocketAddr>> {
    use agena_plugin_host::sdk::host_api::PermissionQuery;

    let mut permitted = Vec::new();
    for address in addresses {
        match host
            .check_resolved_network_permission(url.to_string(), address.to_string())
            .await?
        {
            PermissionQuery::Allow {} => permitted.push(address),
            PermissionQuery::Deny { reason } | PermissionQuery::Ask { reason } => {
                if require_all {
                    return Err(PluginError::from_kind(
                        agena_plugin_host::sdk::PluginErrorKind::PolicyDenied,
                        format!("resolved address {address} is not permitted: {reason}"),
                    ));
                }
            }
        }
    }
    if permitted.is_empty() {
        return Err(PluginError::from_kind(
            agena_plugin_host::sdk::PluginErrorKind::PolicyDenied,
            format!(
                "no resolved IP address for {} is allowed by the active network permissions",
                url.host_str().unwrap_or_default(),
            ),
        ));
    }
    Ok(permitted)
}

/// Validates `url` as a public HTTP(S) destination, resolves its addresses
/// using pinned DNS, and filters them according to `network` Fake-IP rules.
pub async fn resolve_public_network_target(
    url: &url::Url,
    network: &WebNetworkConfig,
) -> SdkResult<Vec<std::net::SocketAddr>> {
    validate_proxy_target(url)?;
    let addresses = resolve_network_addresses(url, true).await?;
    permitted_addresses(url, addresses, network)
}

/// Prepare an HTTP(S) route pinned to addresses permitted for this call.
/// The deadline covers preparation, excluding time spent in host permission
/// review. Enable private endpoints only for operator-configured services.
/// They still require hostname and resolved-address authorization.
pub async fn prepare_pinned_http_route(
    url: &url::Url,
    network: &WebNetworkConfig,
    host: &dyn HostClient,
    deadline: &Deadline,
    allow_private_endpoint: bool,
) -> SdkResult<WebHttpRoute> {
    let timed_out = || {
        PluginError::from_kind(
            PluginErrorKind::Timeout,
            "pinned HTTP route preparation timed out",
        )
    };
    if deadline.remaining().is_zero() {
        return Err(timed_out());
    }
    deadline.run(async {
        if allow_private_endpoint {
            validate_http_target(url)?;
        } else {
            validate_proxy_target(url)?;
        }
        let route = WebHttpRoute::for_url(url, network.proxy.as_deref())
            .map_err(|error| PluginError::invalid_params_error(&error))?;
        if route.remote_dns() {
            return Err(PluginError::from_kind(
                PluginErrorKind::PolicyDenied,
                "the HTTP proxy uses remote DNS, so approved destination addresses cannot be pinned",
            ));
        }
        host.require_pinned_http_permission(url.to_string()).await?;
        let mut addresses = resolve_network_addresses(url, true).await?;
        if !allow_private_endpoint {
            addresses = permitted_addresses(url, addresses, network)?;
        }
        let addresses = authorized_network_addresses(url, addresses, host, false).await?;
        crate::sandbox_operations::http_route(host, url, route.with_addresses(addresses)).await
    }).await.map_err(|_| timed_out())?
}

async fn resolve_network_addresses(url: &url::Url, pinned: bool) -> SdkResult<Vec<SocketAddr>> {
    let host = url
        .host_str()
        .ok_or_else(|| PluginError::invalid_params("web URL has no host"))?;
    let port = url
        .port_or_known_default()
        .ok_or_else(|| PluginError::invalid_params("web URL has no known port"))?;

    let addresses = match url.host() {
        Some(url::Host::Ipv4(ip)) => vec![SocketAddr::new(ip.into(), port)],
        Some(url::Host::Ipv6(ip)) => vec![SocketAddr::new(ip.into(), port)],
        _ if pinned => agena_process::pinned_dns::resolve_async(host, port)
            .await
            .map_err(|error| PluginError::internal_error(&error))?
            .to_vec(),
        _ => tokio::net::lookup_host((host, port))
            .await
            .map_err(|error| PluginError::internal_error(&error))?
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect(),
    };
    if addresses.is_empty() {
        return Err(PluginError::internal(format!(
            "DNS resolution returned no addresses for {host}"
        )));
    }
    Ok(addresses)
}

#[cfg(test)]
mod tests {
    use super::*;
    use agena_plugin_host::sdk::{
        EventEnvelope, EventFilter, NoopHostClient, ToolInvokeOutput,
        host_api::{
            EventSubscription, HostCallbackContext, LogLevel, PermissionQuery,
            run_in_isolated_host_callback_context,
        },
    };
    use std::time::Duration;

    #[test]
    fn proxy_dns_accepts_public_hosts_without_local_dns_but_preserves_private_url_denials() {
        for raw in [
            "https://does-not-resolve.invalid/",
            "https://1.1.1.1/",
            "https://[2606:4700:4700::1111]/",
        ] {
            assert!(
                validate_proxy_target(&url::Url::parse(raw).unwrap()).is_ok(),
                "{raw}"
            );
        }
        for raw in [
            "http://localhost/",
            "http://a.local/",
            "http://a.internal/",
            "http://127.0.0.1/",
            "http://10.0.0.1/",
            "http://198.18.0.52/",
            "http://[::1]/",
            "http://[::ffff:127.0.0.1]/",
            "http://[fdfe:dcba:9876::59]/",
            "http://user:password@example.com/",
            "file:///etc/passwd",
        ] {
            assert!(
                validate_proxy_target(&url::Url::parse(raw).unwrap()).is_err(),
                "{raw}"
            );
        }
    }

    fn configured() -> WebNetworkConfig {
        WebNetworkConfig {
            proxy: None,
            fake_ip_ranges: vec!["198.18.0.0/16".into(), "fdab:1234:5678::/64".into()],
        }
    }

    #[test]
    fn fake_ip_ranges_share_the_compiled_list_until_configuration_changes() {
        let config = configured();
        validate_config(&config).unwrap();
        let initial = compiled_fake_ip_ranges(&config.fake_ip_ranges)
            .unwrap()
            .unwrap();
        let duplicate = compiled_fake_ip_ranges(&config.clone().fake_ip_ranges)
            .unwrap()
            .unwrap();
        assert!(Arc::ptr_eq(&initial, &duplicate));

        let mut changed = config;
        changed.fake_ip_ranges[1] = "fdab:1234:5679::/64".into();
        let updated = compiled_fake_ip_ranges(&changed.fake_ip_ranges)
            .unwrap()
            .unwrap();
        assert!(!Arc::ptr_eq(&initial, &updated));
        let original: IpAddr = "fdab:1234:5678::59".parse().unwrap();
        assert!(address_allowed(original, true, &initial));
        assert!(!address_allowed(original, true, &updated));
    }

    struct RoutePermissions {
        checks: Mutex<Vec<String>>,
        allow_address: bool,
    }

    // Use a literal endpoint to exercise authorization and pinning without DNS
    // or a live HTTP connection.
    #[agena_plugin_host::sdk::async_trait]
    impl HostClient for RoutePermissions {
        async fn log(&self, _: LogLevel, _: String, _: serde_json::Value) {}

        async fn publish_event(&self, event: EventEnvelope) -> SdkResult<()> {
            NoopHostClient.publish_event(event).await
        }

        async fn subscribe_events(&self, filter: EventFilter) -> SdkResult<EventSubscription> {
            NoopHostClient.subscribe_events(filter).await
        }

        async fn read_config(&self, path: Option<String>) -> SdkResult<serde_json::Value> {
            NoopHostClient.read_config(path).await
        }

        async fn invoke_tool(
            &self,
            name: String,
            input: serde_json::Value,
        ) -> SdkResult<ToolInvokeOutput> {
            NoopHostClient.invoke_tool(name, input).await
        }

        async fn require_pinned_http_permission(&self, target: String) -> SdkResult<()> {
            self.checks.lock().unwrap().push(target);
            Ok(())
        }

        async fn check_resolved_network_permission(
            &self,
            original: String,
            resolved: String,
        ) -> SdkResult<PermissionQuery> {
            let mut checks = self.checks.lock().unwrap();
            assert_eq!(checks.as_slice(), [original]);
            checks.push(resolved);
            Ok(if self.allow_address {
                PermissionQuery::Allow {}
            } else {
                PermissionQuery::Deny {
                    reason: "fixture denial".into(),
                }
            })
        }
    }

    #[tokio::test]
    async fn pinned_route_requires_explicit_private_policy_and_resolved_address_authority() {
        let url = url::Url::parse("http://127.0.0.1:8123/fixture").unwrap();
        let network = WebNetworkConfig {
            proxy: Some(String::new()),
            ..Default::default()
        };
        let host = RoutePermissions {
            checks: Mutex::default(),
            allow_address: true,
        };
        let deadline = Deadline::new(Duration::from_secs(2));
        let error = prepare_pinned_http_route(&url, &network, &host, &deadline, false)
            .await
            .unwrap_err();
        assert_eq!(error.kind, PluginErrorKind::PolicyDenied);
        assert!(host.checks.lock().unwrap().is_empty());

        let expired = Deadline::new(Duration::ZERO);
        let error = prepare_pinned_http_route(&url, &network, &host, &expired, true)
            .await
            .unwrap_err();
        assert_eq!(error.kind, PluginErrorKind::Timeout);
        assert!(host.checks.lock().unwrap().is_empty());

        let route = run_in_isolated_host_callback_context(
            HostCallbackContext {
                sandbox_enabled: Some(false),
                ..Default::default()
            },
            prepare_pinned_http_route(&url, &network, &host, &deadline, true),
        )
        .await
        .unwrap();
        assert!(route.cache_key().contains("[127.0.0.1:8123]"));
        assert_eq!(
            host.checks.into_inner().unwrap(),
            [url.as_str(), "127.0.0.1:8123"]
        );

        let denying_host = RoutePermissions {
            checks: Mutex::default(),
            allow_address: false,
        };
        let error = prepare_pinned_http_route(&url, &network, &denying_host, &deadline, true)
            .await
            .unwrap_err();
        assert_eq!(error.kind, PluginErrorKind::PolicyDenied);
        assert_eq!(
            denying_host.checks.into_inner().unwrap(),
            [url.as_str(), "127.0.0.1:8123"]
        );
    }

    fn check(raw: &str, ips: &[&str], config: &WebNetworkConfig) -> SdkResult<()> {
        validate_addresses(
            &url::Url::parse(raw).unwrap(),
            ips.iter()
                .map(|ip| SocketAddr::new(ip.parse().unwrap(), 443)),
            &config.fake_ip_ranges,
        )
    }

    #[test]
    fn common_synthetic_dns_works_without_configuration_in_both_address_families() {
        let url = "https://html.duckduckgo.com/html/";
        let fake = [
            "198.18.0.52",
            "198.19.0.52",
            "fdfe:dcba:9876::59",
            "fc00::59",
        ];
        assert!(check(url, &fake, &WebNetworkConfig::default()).is_ok());
        assert!(check(url, &fake, &configured()).is_ok());
        let explicit_defaults = WebNetworkConfig {
            proxy: None,
            fake_ip_ranges: vec![
                "198.18.0.0/15".into(),
                "fc00::/18".into(),
                "fdfe:dcba:9876::/64".into(),
            ],
        };
        assert!(validate_config(&explicit_defaults).is_ok());
        assert!(check(url, &fake, &explicit_defaults).is_ok());
        assert!(check(url, &["::ffff:198.18.0.52"], &WebNetworkConfig::default()).is_ok());
        let v4_only = WebNetworkConfig {
            proxy: None,
            fake_ip_ranges: vec!["198.18.0.0/16".into()],
        };
        // Old saved configurations add custom ranges, without disabling the
        // automatic defaults when they list only one address family.
        assert!(check(url, &fake, &v4_only).is_ok());
        assert!(check(url, &["fdab:1234:5678::59"], &configured()).is_ok());
        assert!(check(url, &["fdab:1234:5678::59"], &WebNetworkConfig::default()).is_err());
        assert!(check(url, &["fdab:1234:5679::59"], &configured()).is_err());
        assert!(
            check(
                url,
                &["1.1.1.1", "2606:4700:4700::1111"],
                &WebNetworkConfig::default()
            )
            .is_ok()
        );
    }

    #[test]
    fn configured_fake_dns_never_authorizes_literals_local_names_or_private_answers() {
        for raw in [
            "http://198.18.0.52/",
            "http://[fdfe:dcba:9876::59]/",
            "http://[fc00::59]/",
            "http://[fdab:1234:5678::59]/",
            "http://[::ffff:198.18.0.52]/",
            "http://localhost/",
            "http://localhost./",
            "http://printer/",
            "http://host.local/",
            "http://host.lan/",
            "http://host.internal/",
            "http://host.corp/",
            "http://host.home.arpa/",
        ] {
            assert!(
                check(raw, &["198.18.0.52"], &configured()).is_err(),
                "{raw}"
            );
        }
        for ip in [
            "127.0.0.1",
            "10.0.0.1",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "0.0.0.0",
            "192.0.2.1",
            "::1",
            "::",
            "fe80::1",
            "fd00::1",
            "::ffff:127.0.0.1",
            "2001:db8::1",
        ] {
            let error =
                check("https://example.com/", &["198.18.0.52", ip], &configured()).unwrap_err();
            assert_eq!(
                error.kind,
                agena_plugin_host::sdk::PluginErrorKind::PolicyDenied,
                "{ip}"
            );
        }
    }

    #[test]
    fn http_routes_filter_unusable_answers_and_only_pin_permitted_destinations() {
        let url = url::Url::parse("https://example.com/").unwrap();
        let addresses = |ips: &[&str]| {
            ips.iter()
                .map(|ip| SocketAddr::new(ip.parse().unwrap(), 443))
                .collect::<Vec<_>>()
        };
        let permitted = addresses(&["198.18.0.52", "fdfe:dcba:9876::59", "fc00::59", "1.1.1.1"]);
        let mut mixed = addresses(&["127.0.0.1", "10.0.0.1", "fd00::1", "2001:db8::1", "::"]);
        mixed.extend(permitted.iter().copied());
        assert!(validate_addresses(&url, mixed.clone(), &[]).is_err());
        assert_eq!(
            permitted_addresses(&url, mixed, &WebNetworkConfig::default()).unwrap(),
            permitted
        );
        assert!(
            permitted_addresses(
                &url,
                addresses(&["fd00::1", "127.0.0.1"]),
                &WebNetworkConfig::default()
            )
            .is_err()
        );
        assert!(permitted_addresses(&url, Vec::new(), &WebNetworkConfig::default()).is_err());
        for raw in [
            "http://host.local/",
            "http://198.18.0.52/",
            "http://[fc00::59]/",
        ] {
            assert!(
                permitted_addresses(
                    &url::Url::parse(raw).unwrap(),
                    addresses(&["198.18.0.52"]),
                    &configured()
                )
                .is_err()
            );
        }
    }

    #[test]
    fn synthetic_configuration_cannot_whitelist_real_private_or_broad_ranges() {
        for range in [
            "0.0.0.0/0",
            "198.18.0.0/14",
            "198.18.0.1/16",
            "10.0.0.0/8",
            "127.0.0.0/8",
            "192.168.0.0/16",
            "fc00::/7",
            "fc00::/17",
            "fdfe:dcba:9876::/48",
            "fdfe:dcba:9876::1/64",
            "::/0",
            "::1/128",
            "2606:4700::/64",
            "not-a-cidr",
        ] {
            assert!(
                validate_config(&WebNetworkConfig {
                    proxy: None,
                    fake_ip_ranges: vec![range.into()]
                })
                .is_err(),
                "{range}"
            );
        }
        assert!(validate_config(&configured()).is_ok());
    }
}
