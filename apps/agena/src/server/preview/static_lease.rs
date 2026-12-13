//! Capability-token leases for single-port static directory previews (L1) and
//! remote single-port dynamic proxy-path previews (L2) under `/_preview/{token}`.
use std::{
    collections::HashMap,
    path::{Component, Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU8, AtomicU64, Ordering},
    },
    time::Duration,
};

use axum::{
    Json,
    extract::{Path as AxumPath, State},
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use tokio::sync::RwLock;
use url::Url;

use super::access::parse_origin;
use crate::{ApiResult, AppError, AppState};

pub(crate) const LEASE_TTL: Duration = Duration::from_secs(30 * 60);
pub(crate) const MAX_LEASES: usize = 128;
const TOKEN_BYTES: usize = 24;
const MAX_JAR_COOKIES: usize = 64;
const MAX_COOKIE_PAIR_BYTES: usize = 4096;

/// Isolated server-side cookie jar scoped to a single `DirectUpstream` lease.
///
/// Cookies stay exclusively in server memory for that upstream target and never
/// touch the browser's `Cookie` or `Set-Cookie` headers on the workbench host.
#[derive(Debug, Default)]
pub(crate) struct PreviewCookieJar {
    cookies: std::sync::RwLock<HashMap<String, String>>,
    /// Cached reachable loopback address family (`0` = default, `4` = IPv4 `127.0.0.1`, `6` = IPv6 `[::1]`).
    preferred_loopback_family: AtomicU8,
}

impl PartialEq for PreviewCookieJar {
    fn eq(&self, _other: &Self) -> bool {
        true
    }
}

impl Eq for PreviewCookieJar {}

impl PreviewCookieJar {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn record_response_headers(&self, headers: &axum::http::HeaderMap) {
        let set_cookies: Vec<&str> = headers
            .get_all(axum::http::header::SET_COOKIE)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .collect();
        if set_cookies.is_empty() {
            return;
        }
        let Ok(mut jar) = self.cookies.write() else {
            return;
        };
        for raw in set_cookies {
            let mut segments = raw.split(';');
            let Some(pair) = segments.next().map(str::trim) else {
                continue;
            };
            if pair.is_empty() || pair.len() > MAX_COOKIE_PAIR_BYTES {
                continue;
            }
            let Some((raw_name, raw_val)) = pair.split_once('=') else {
                continue;
            };
            let name = raw_name.trim();
            let val = raw_val.trim();
            if name.is_empty()
                || name
                    .bytes()
                    .any(|b| b <= 0x20 || b >= 0x7f || matches!(b, b';' | b',' | b'='))
            {
                continue;
            }
            let mut should_delete = false;
            for attr in segments {
                let attr = attr.trim();
                if let Some((attr_key, attr_val)) = attr.split_once('=')
                    && attr_key.trim().eq_ignore_ascii_case("max-age")
                    && attr_val.trim().parse::<i64>().is_ok_and(|secs| secs <= 0)
                {
                    should_delete = true;
                    break;
                }
            }
            if should_delete {
                jar.remove(name);
                continue;
            }
            if !jar.contains_key(name) && jar.len() >= MAX_JAR_COOKIES {
                continue;
            }
            jar.insert(name.to_owned(), val.to_owned());
        }
    }

    pub(crate) fn cookie_header_value(&self) -> Option<axum::http::HeaderValue> {
        let jar = self.cookies.read().ok()?;
        if jar.is_empty() {
            return None;
        }
        let mut pairs: Vec<(&String, &String)> = jar.iter().collect();
        pairs.sort_by(|a, b| a.0.cmp(b.0));
        let joined = pairs
            .into_iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("; ");
        axum::http::HeaderValue::from_str(&joined).ok()
    }

    pub(crate) fn preferred_target(&self, target: &Url) -> Url {
        let pref = self.preferred_loopback_family.load(Ordering::Relaxed);
        match (pref, target.host()) {
            (4, Some(url::Host::Ipv6(ip))) if ip == std::net::Ipv6Addr::LOCALHOST => {
                let mut adjusted = target.clone();
                if adjusted
                    .set_ip_host(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST))
                    .is_ok()
                {
                    return adjusted;
                }
            }
            (4, Some(url::Host::Domain(domain)))
                if domain.eq_ignore_ascii_case("localhost")
                    || domain.eq_ignore_ascii_case("ip6-localhost") =>
            {
                let mut adjusted = target.clone();
                if adjusted
                    .set_ip_host(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST))
                    .is_ok()
                {
                    return adjusted;
                }
            }
            (6, Some(url::Host::Ipv4(ip))) if ip == std::net::Ipv4Addr::LOCALHOST => {
                let mut adjusted = target.clone();
                if adjusted
                    .set_ip_host(std::net::IpAddr::V6(std::net::Ipv6Addr::LOCALHOST))
                    .is_ok()
                {
                    return adjusted;
                }
            }
            (6, Some(url::Host::Domain(domain)))
                if domain.eq_ignore_ascii_case("localhost")
                    || domain.eq_ignore_ascii_case("ip6-localhost") =>
            {
                let mut adjusted = target.clone();
                if adjusted
                    .set_ip_host(std::net::IpAddr::V6(std::net::Ipv6Addr::LOCALHOST))
                    .is_ok()
                {
                    return adjusted;
                }
            }
            _ => {}
        }
        target.clone()
    }

    pub(crate) fn record_reachable_target(&self, target: &Url) {
        match target.host() {
            Some(url::Host::Ipv4(ip)) if ip == std::net::Ipv4Addr::LOCALHOST => {
                self.preferred_loopback_family.store(4, Ordering::Relaxed);
            }
            Some(url::Host::Ipv6(ip)) if ip == std::net::Ipv6Addr::LOCALHOST => {
                self.preferred_loopback_family.store(6, Ordering::Relaxed);
            }
            _ => {}
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PreviewLeaseTarget {
    StaticDir {
        canonical_root: PathBuf,
        entry_rel_path: String,
    },
    ProxyUpstream {
        preview_id: String,
        generation: String,
        cookies: Arc<PreviewCookieJar>,
    },
    DirectUpstream {
        target: Url,
        cookies: Arc<PreviewCookieJar>,
    },
}

#[derive(Debug, Clone)]
pub(crate) struct PreviewPathLease {
    pub(crate) token: String,
    pub(crate) target: PreviewLeaseTarget,
    pub(crate) workbench_origin: String,
    pub(crate) expires_at: i64,
}

#[derive(Debug)]
struct StoredLease {
    lease: PreviewPathLease,
    last_used: AtomicU64,
}

#[derive(Debug)]
pub(crate) struct PreviewPathLeaseStore {
    ttl: Duration,
    max_leases: usize,
    access_seq: AtomicU64,
    leases: RwLock<HashMap<String, StoredLease>>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct StaticPreviewAccessRequest {
    pub(crate) root_dir: String,
    pub(crate) entry_path: String,
    pub(crate) workbench_origin: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StaticPreviewAccessResponse {
    pub(crate) url: String,
    pub(crate) base_url: String,
    pub(crate) token: String,
    pub(crate) expires_at: i64,
    pub(crate) mode: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StaticPreviewRenewResponse {
    pub(crate) expires_at: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StaticPreviewDeleteResponse {
    pub(crate) ok: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct TargetPreviewAccessRequest {
    pub(crate) target_url: String,
    pub(crate) workbench_origin: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TargetPreviewAccessResponse {
    pub(crate) url: String,
    pub(crate) token: String,
    pub(crate) expires_at: i64,
    pub(crate) mode: String,
}

fn is_loopback_host(url: &Url) -> bool {
    match url.host() {
        Some(url::Host::Domain(domain)) => {
            let canonical = domain.trim_end_matches('.');
            canonical.eq_ignore_ascii_case("localhost")
                || canonical.eq_ignore_ascii_case("ip6-localhost")
        }
        Some(url::Host::Ipv4(ip)) => ip.is_loopback() || ip.is_unspecified(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback() || ip.is_unspecified(),
        None => false,
    }
}

fn parse_direct_upstream_target(raw: &str, control_port: Option<u16>) -> ApiResult<(Url, String)> {
    let normalized = super::registry::normalize_target_url_input(raw);
    let parsed = Url::parse(&normalized).map_err(|_| AppError::bad_request("invalid targetUrl"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(AppError::bad_request(
            "preview targetUrl must use http or https",
        ));
    }
    if parsed.host_str().is_none() {
        return Err(AppError::bad_request(
            "preview targetUrl must include a host",
        ));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(AppError::bad_request(
            "preview targetUrl cannot contain credentials",
        ));
    }

    let mut upstream_origin = parsed.clone();
    match upstream_origin.host() {
        Some(url::Host::Ipv4(ip)) if ip.is_unspecified() => {
            upstream_origin
                .set_ip_host(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST))
                .map_err(|_| AppError::bad_request("invalid preview targetUrl hostname"))?;
        }
        Some(url::Host::Ipv6(ip)) if ip.is_unspecified() => {
            upstream_origin
                .set_ip_host(std::net::IpAddr::V6(std::net::Ipv6Addr::LOCALHOST))
                .map_err(|_| AppError::bad_request("invalid preview targetUrl hostname"))?;
        }
        Some(url::Host::Domain(domain)) => {
            let canonical = domain.trim_end_matches('.').to_owned();
            if canonical.is_empty() {
                return Err(AppError::bad_request("invalid preview targetUrl hostname"));
            }
            upstream_origin
                .set_host(Some(&canonical))
                .map_err(|_| AppError::bad_request("invalid preview targetUrl hostname"))?;
        }
        _ => {}
    }
    upstream_origin.set_path("/");
    upstream_origin.set_query(None);
    upstream_origin.set_fragment(None);

    if let Some(port) = control_port
        && is_loopback_host(&upstream_origin)
        && upstream_origin.port_or_known_default() == Some(port)
    {
        return Err(AppError::forbidden(
            "a preview cannot proxy the Agena control listener",
        ));
    }

    let path = if parsed.path().is_empty() {
        "/"
    } else {
        parsed.path()
    };
    let mut path_and_query = match parsed.query() {
        Some(query) => format!("{path}?{query}"),
        None => path.to_owned(),
    };
    if let Some(fragment) = parsed.fragment() {
        path_and_query.push('#');
        path_and_query.push_str(fragment);
    }
    Ok((upstream_origin, path_and_query))
}

pub(crate) fn is_sensitive_segment(segment: &str) -> bool {
    segment.eq_ignore_ascii_case(".git")
        || segment.eq_ignore_ascii_case(".env")
        || segment.to_ascii_lowercase().starts_with(".env.")
}

fn generate_token() -> ApiResult<String> {
    let mut bytes = [0_u8; TOKEN_BYTES];
    getrandom::fill(&mut bytes)
        .map_err(|error| AppError::internal(format!("generate preview token: {error}")))?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

fn encode_rel_path(rel_path: &str) -> String {
    rel_path
        .split('/')
        .filter(|segment| !segment.is_empty())
        .map(|segment| urlencoding::encode(segment).into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

fn static_urls(token: &str, entry_rel_path: &str) -> (String, String) {
    let encoded_entry = encode_rel_path(entry_rel_path);
    let url = format!("/_preview/{token}/{encoded_entry}");
    let base_url = match entry_rel_path.rsplit_once('/') {
        Some((dir, _)) if !dir.is_empty() => {
            let encoded_dir = encode_rel_path(dir);
            format!("/_preview/{token}/{encoded_dir}/")
        }
        _ => format!("/_preview/{token}/"),
    };
    (url, base_url)
}

fn validate_raw_path_chars(raw: &str, label: &str) -> ApiResult<()> {
    if raw.is_empty() {
        return Err(AppError::bad_request(format!("{label} is required")));
    }
    if raw.chars().any(|ch| ch == '\0' || ch.is_control()) {
        return Err(AppError::bad_request(format!(
            "{label} contains invalid control characters"
        )));
    }
    Ok(())
}

async fn resolve_static_target(root_dir: &str, entry_path: &str) -> ApiResult<(PathBuf, String)> {
    validate_raw_path_chars(root_dir, "rootDir")?;
    validate_raw_path_chars(entry_path, "entryPath")?;

    if entry_path.contains('\\') {
        return Err(AppError::bad_request(
            "entryPath cannot contain backslashes",
        ));
    }

    let raw_entry = Path::new(entry_path);
    for component in raw_entry.components() {
        if matches!(component, Component::ParentDir) {
            return Err(AppError::forbidden(
                "entryPath cannot contain parent directory traversal",
            ));
        }
    }

    let canonical_root = tokio::fs::canonicalize(root_dir).await.map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            AppError::not_found("preview root directory not found")
        } else {
            AppError::bad_request(format!("invalid preview root directory: {error}"))
        }
    })?;
    let root_meta = tokio::fs::metadata(&canonical_root)
        .await
        .map_err(|error| AppError::bad_request(format!("unable to stat preview root: {error}")))?;
    if !root_meta.is_dir() {
        return Err(AppError::bad_request(
            "preview rootDir must be an existing directory",
        ));
    }

    let candidate = if raw_entry.is_absolute() {
        raw_entry.to_path_buf()
    } else {
        let mut rel_buf = PathBuf::new();
        for component in raw_entry.components() {
            match component {
                Component::Normal(part) => rel_buf.push(part),
                Component::CurDir => {}
                Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                    return Err(AppError::forbidden(
                        "entryPath cannot traverse outside rootDir",
                    ));
                }
            }
        }
        canonical_root.join(rel_buf)
    };

    let canonical_entry = tokio::fs::canonicalize(&candidate).await.map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            AppError::not_found("preview entry file not found")
        } else {
            AppError::bad_request(format!("invalid preview entry file: {error}"))
        }
    })?;
    if !canonical_entry.starts_with(&canonical_root) {
        return Err(AppError::forbidden("preview entryPath escapes rootDir"));
    }

    let entry_meta = tokio::fs::metadata(&canonical_entry)
        .await
        .map_err(|error| {
            AppError::bad_request(format!("unable to stat preview entry file: {error}"))
        })?;
    if !entry_meta.is_file() {
        return Err(AppError::bad_request(
            "preview entryPath must be a regular file",
        ));
    }

    let ext = canonical_entry
        .extension()
        .and_then(|value| value.to_str())
        .map(str::to_ascii_lowercase);
    if !matches!(ext.as_deref(), Some("html" | "htm")) {
        return Err(AppError::bad_request(
            "static preview entryPath must be an .html or .htm file",
        ));
    }

    let rel = canonical_entry
        .strip_prefix(&canonical_root)
        .map_err(|_| AppError::forbidden("preview entryPath escapes rootDir"))?;
    let mut segments = Vec::new();
    for component in rel.components() {
        match component {
            Component::Normal(part) => {
                let text = part.to_str().ok_or_else(|| {
                    AppError::bad_request("preview entryPath must be valid UTF-8")
                })?;
                if is_sensitive_segment(text) {
                    return Err(AppError::forbidden(
                        "preview entryPath references a sensitive directory or file",
                    ));
                }
                segments.push(text);
            }
            _ => {
                return Err(AppError::forbidden(
                    "preview entryPath contains invalid path components",
                ));
            }
        }
    }
    if segments.is_empty() {
        return Err(AppError::bad_request(
            "preview entryPath must resolve to a file inside rootDir",
        ));
    }

    Ok((canonical_root, segments.join("/")))
}

impl Default for PreviewPathLeaseStore {
    fn default() -> Self {
        Self::new()
    }
}

impl PreviewPathLeaseStore {
    pub(crate) fn new() -> Self {
        Self::with_limits(LEASE_TTL, MAX_LEASES)
    }

    pub(crate) fn with_limits(ttl: Duration, max_leases: usize) -> Self {
        Self {
            ttl,
            max_leases: max_leases.max(1),
            access_seq: AtomicU64::new(1),
            leases: RwLock::new(HashMap::new()),
        }
    }

    fn next_seq(&self) -> u64 {
        self.access_seq.fetch_add(1, Ordering::Relaxed)
    }

    fn evict_if_needed(&self, leases: &mut HashMap<String, StoredLease>, now: i64) {
        leases.retain(|_, stored| stored.lease.expires_at > now);
        while leases.len() >= self.max_leases {
            let oldest_token = leases
                .iter()
                .min_by_key(|(_, stored)| stored.last_used.load(Ordering::Relaxed))
                .map(|(token, _)| token.clone());
            let Some(token) = oldest_token else {
                break;
            };
            leases.remove(&token);
        }
    }

    pub(crate) async fn issue_static(
        &self,
        root_dir: &str,
        entry_path: &str,
        workbench_origin: &str,
    ) -> ApiResult<StaticPreviewAccessResponse> {
        let workbench = parse_origin(workbench_origin)?;
        let workbench_origin = workbench.origin().ascii_serialization();
        let (canonical_root, entry_rel_path) = resolve_static_target(root_dir, entry_path).await?;
        let now = chrono::Utc::now().timestamp_millis();
        let expires_at = now + self.ttl.as_millis() as i64;
        let seq = self.next_seq();

        let mut leases = self.leases.write().await;
        leases.retain(|_, stored| stored.lease.expires_at > now);

        if let Some(existing) = leases.values_mut().find(|stored| {
            stored.lease.workbench_origin == workbench_origin
                && matches!(
                    &stored.lease.target,
                    PreviewLeaseTarget::StaticDir {
                        canonical_root: existing_root,
                        entry_rel_path: existing_entry,
                    } if existing_root == &canonical_root && existing_entry == &entry_rel_path
                )
        }) {
            existing.lease.expires_at = expires_at;
            existing.last_used.store(seq, Ordering::Relaxed);
            let (url, base_url) = static_urls(&existing.lease.token, &entry_rel_path);
            return Ok(StaticPreviewAccessResponse {
                url,
                base_url,
                token: existing.lease.token.clone(),
                expires_at,
                mode: "static-path".to_owned(),
            });
        }

        self.evict_if_needed(&mut leases, now);
        let token = generate_token()?;
        let (url, base_url) = static_urls(&token, &entry_rel_path);
        let lease = PreviewPathLease {
            token: token.clone(),
            target: PreviewLeaseTarget::StaticDir {
                canonical_root,
                entry_rel_path,
            },
            workbench_origin,
            expires_at,
        };
        leases.insert(
            token.clone(),
            StoredLease {
                lease,
                last_used: AtomicU64::new(seq),
            },
        );
        Ok(StaticPreviewAccessResponse {
            url,
            base_url,
            token,
            expires_at,
            mode: "static-path".to_owned(),
        })
    }

    pub(crate) async fn issue_proxy_upstream(
        &self,
        preview_id: &str,
        generation: &str,
        workbench_origin: &str,
    ) -> ApiResult<PreviewPathLease> {
        let now = chrono::Utc::now().timestamp_millis();
        let expires_at = now + self.ttl.as_millis() as i64;
        let seq = self.next_seq();

        let mut leases = self.leases.write().await;
        leases.retain(|_, stored| stored.lease.expires_at > now);

        if let Some(existing) = leases.values_mut().find(|stored| {
            stored.lease.workbench_origin == workbench_origin
                && matches!(
                    &stored.lease.target,
                    PreviewLeaseTarget::ProxyUpstream {
                        preview_id: existing_id,
                        generation: existing_gen,
                        ..
                    } if existing_id == preview_id && existing_gen == generation
                )
        }) {
            existing.lease.expires_at = expires_at;
            existing.last_used.store(seq, Ordering::Relaxed);
            return Ok(existing.lease.clone());
        }

        self.evict_if_needed(&mut leases, now);
        let token = generate_token()?;
        let lease = PreviewPathLease {
            token: token.clone(),
            target: PreviewLeaseTarget::ProxyUpstream {
                preview_id: preview_id.to_owned(),
                generation: generation.to_owned(),
                cookies: Arc::new(PreviewCookieJar::new()),
            },
            workbench_origin: workbench_origin.to_owned(),
            expires_at,
        };
        leases.insert(
            token,
            StoredLease {
                lease: lease.clone(),
                last_used: AtomicU64::new(seq),
            },
        );
        Ok(lease)
    }

    pub(crate) async fn issue_direct_upstream(
        &self,
        target_url: &str,
        workbench_origin: &str,
        control_port: Option<u16>,
    ) -> ApiResult<TargetPreviewAccessResponse> {
        let workbench = parse_origin(workbench_origin)?;
        let workbench_origin = workbench.origin().ascii_serialization();
        let (upstream_origin, path_and_query) =
            parse_direct_upstream_target(target_url, control_port)?;
        let now = chrono::Utc::now().timestamp_millis();
        let expires_at = now + self.ttl.as_millis() as i64;
        let seq = self.next_seq();

        let mut leases = self.leases.write().await;
        leases.retain(|_, stored| stored.lease.expires_at > now);

        if let Some(existing) = leases.values_mut().find(|stored| {
            stored.lease.workbench_origin == workbench_origin
                && matches!(
                    &stored.lease.target,
                    PreviewLeaseTarget::DirectUpstream { target, .. } if target == &upstream_origin
                )
        }) {
            existing.lease.expires_at = expires_at;
            existing.last_used.store(seq, Ordering::Relaxed);
            return Ok(TargetPreviewAccessResponse {
                url: format!("/_preview/{}{}", existing.lease.token, path_and_query),
                token: existing.lease.token.clone(),
                expires_at,
                mode: "proxy-path".to_owned(),
            });
        }

        self.evict_if_needed(&mut leases, now);
        let token = generate_token()?;
        let url = format!("/_preview/{token}{path_and_query}");
        let lease = PreviewPathLease {
            token: token.clone(),
            target: PreviewLeaseTarget::DirectUpstream {
                target: upstream_origin,
                cookies: Arc::new(PreviewCookieJar::new()),
            },
            workbench_origin,
            expires_at,
        };
        leases.insert(
            token.clone(),
            StoredLease {
                lease,
                last_used: AtomicU64::new(seq),
            },
        );
        Ok(TargetPreviewAccessResponse {
            url,
            token,
            expires_at,
            mode: "proxy-path".to_owned(),
        })
    }

    pub(crate) async fn lookup(&self, token: &str) -> Option<PreviewPathLease> {
        let now = chrono::Utc::now().timestamp_millis();
        let leases = self.leases.read().await;
        let stored = leases.get(token)?;
        if stored.lease.expires_at <= now {
            return None;
        }
        stored.last_used.store(self.next_seq(), Ordering::Relaxed);
        Some(stored.lease.clone())
    }

    pub(crate) async fn renew_static(&self, token: &str) -> ApiResult<i64> {
        let now = chrono::Utc::now().timestamp_millis();
        let expires_at = now + self.ttl.as_millis() as i64;
        let seq = self.next_seq();
        let mut leases = self.leases.write().await;
        let Some(stored) = leases.get_mut(token) else {
            return Err(AppError::not_found(
                "static preview lease not found or expired",
            ));
        };
        if stored.lease.expires_at <= now {
            leases.remove(token);
            return Err(AppError::not_found(
                "static preview lease not found or expired",
            ));
        }
        if !matches!(
            stored.lease.target,
            PreviewLeaseTarget::StaticDir { .. } | PreviewLeaseTarget::DirectUpstream { .. }
        ) {
            return Err(AppError::not_found(
                "static preview lease not found or expired",
            ));
        }
        stored.lease.expires_at = expires_at;
        stored.last_used.store(seq, Ordering::Relaxed);
        Ok(expires_at)
    }

    pub(crate) async fn revoke_static(&self, token: &str) {
        let mut leases = self.leases.write().await;
        if leases.get(token).is_some_and(|stored| {
            matches!(
                stored.lease.target,
                PreviewLeaseTarget::StaticDir { .. } | PreviewLeaseTarget::DirectUpstream { .. }
            )
        }) {
            leases.remove(token);
        }
    }

    pub(crate) async fn revoke_by_token(&self, token: &str) {
        self.leases.write().await.remove(token);
    }

    pub(crate) async fn revoke_by_preview_id(&self, preview_id: &str) {
        self.leases.write().await.retain(|_, stored| {
            !matches!(
                &stored.lease.target,
                PreviewLeaseTarget::ProxyUpstream { preview_id: id, .. } if id == preview_id
            )
        });
    }

    pub(crate) async fn revoke_by_preview_id_except_generation(
        &self,
        preview_id: &str,
        generation: &str,
    ) {
        self.leases.write().await.retain(|_, stored| {
            !matches!(
                &stored.lease.target,
                PreviewLeaseTarget::ProxyUpstream {
                    preview_id: id,
                    generation: gen_id,
                    ..
                } if id == preview_id && gen_id != generation
            )
        });
    }
}

pub(crate) async fn create_static_access(
    State(state): State<Arc<AppState>>,
    Json(input): Json<StaticPreviewAccessRequest>,
) -> ApiResult<Json<StaticPreviewAccessResponse>> {
    if state
        .workspace_preview_access
        .is_preview_origin(&input.workbench_origin)
    {
        return Err(AppError::forbidden(
            "a preview cannot authorize another preview",
        ));
    }
    let response = state
        .workspace_preview_leases
        .issue_static(&input.root_dir, &input.entry_path, &input.workbench_origin)
        .await?;
    Ok(Json(response))
}

pub(crate) async fn create_target_access(
    State(state): State<Arc<AppState>>,
    Json(input): Json<TargetPreviewAccessRequest>,
) -> ApiResult<Json<TargetPreviewAccessResponse>> {
    if state
        .workspace_preview_access
        .is_preview_origin(&input.workbench_origin)
    {
        return Err(AppError::forbidden(
            "a preview cannot authorize another preview",
        ));
    }
    let response = state
        .workspace_preview_leases
        .issue_direct_upstream(
            &input.target_url,
            &input.workbench_origin,
            Some(state.workspace_preview_access.control_port()),
        )
        .await?;
    Ok(Json(response))
}

pub(crate) async fn renew_static_access(
    State(state): State<Arc<AppState>>,
    AxumPath(token): AxumPath<String>,
) -> ApiResult<Json<StaticPreviewRenewResponse>> {
    let expires_at = state.workspace_preview_leases.renew_static(&token).await?;
    Ok(Json(StaticPreviewRenewResponse { expires_at }))
}

pub(crate) async fn revoke_static_access(
    State(state): State<Arc<AppState>>,
    AxumPath(token): AxumPath<String>,
) -> ApiResult<Json<StaticPreviewDeleteResponse>> {
    state.workspace_preview_leases.revoke_static(&token).await;
    Ok(Json(StaticPreviewDeleteResponse { ok: true }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn static_lease_issues_reuses_renews_and_revokes() {
        let root = tempfile::tempdir().unwrap();
        let nested = root.path().join("sub dir");
        std::fs::create_dir_all(&nested).unwrap();
        let entry = nested.join("my page.html");
        std::fs::write(&entry, "<html><body>ok</body></html>").unwrap();

        let store = PreviewPathLeaseStore::new();
        let first = store
            .issue_static(
                root.path().to_str().unwrap(),
                "sub dir/my page.html",
                "https://agena.example.com",
            )
            .await
            .unwrap();
        assert_eq!(first.mode, "static-path");
        assert_eq!(first.token.len(), 32);
        assert_eq!(
            first.url,
            format!("/_preview/{}/sub%20dir/my%20page.html", first.token)
        );
        assert_eq!(
            first.base_url,
            format!("/_preview/{}/sub%20dir/", first.token)
        );

        // Absolute entry path inside rootDir reuses the same lease.
        let reused = store
            .issue_static(
                root.path().to_str().unwrap(),
                entry.to_str().unwrap(),
                "https://agena.example.com",
            )
            .await
            .unwrap();
        assert_eq!(reused.token, first.token);

        let renewed = store.renew_static(&first.token).await.unwrap();
        assert!(renewed >= first.expires_at);

        assert!(store.lookup(&first.token).await.is_some());
        store.revoke_static(&first.token).await;
        assert!(store.lookup(&first.token).await.is_none());
        assert!(store.renew_static(&first.token).await.is_err());
    }

    #[tokio::test]
    async fn static_lease_root_entry_base_url_has_single_trailing_slash() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("index.htm"), "<html></html>").unwrap();
        let store = PreviewPathLeaseStore::new();
        let res = store
            .issue_static(
                root.path().to_str().unwrap(),
                "index.htm",
                "http://localhost:8080",
            )
            .await
            .unwrap();
        assert_eq!(res.url, format!("/_preview/{}/index.htm", res.token));
        assert_eq!(res.base_url, format!("/_preview/{}/", res.token));
    }

    #[tokio::test]
    async fn static_lease_rejects_traversal_non_html_and_symlink_escape() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("note.txt"), "text").unwrap();
        let outside_html = outside.path().join("secret.html");
        std::fs::write(&outside_html, "<html>secret</html>").unwrap();

        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside_html, root.path().join("escape.html")).unwrap();

        let store = PreviewPathLeaseStore::new();
        assert!(
            store
                .issue_static(
                    root.path().to_str().unwrap(),
                    "../secret.html",
                    "http://localhost:8080"
                )
                .await
                .is_err()
        );
        assert!(
            store
                .issue_static(
                    root.path().to_str().unwrap(),
                    "note.txt",
                    "http://localhost:8080"
                )
                .await
                .is_err()
        );
        assert!(
            store
                .issue_static(
                    root.path().to_str().unwrap(),
                    "a\0b.html",
                    "http://localhost:8080"
                )
                .await
                .is_err()
        );
        #[cfg(unix)]
        assert!(
            store
                .issue_static(
                    root.path().to_str().unwrap(),
                    "escape.html",
                    "http://localhost:8080"
                )
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn lru_evicts_least_recently_used_lease() {
        let root = tempfile::tempdir().unwrap();
        for i in 0..3 {
            std::fs::write(root.path().join(format!("p{i}.html")), "<html></html>").unwrap();
        }
        let store = PreviewPathLeaseStore::with_limits(LEASE_TTL, 2);
        let a = store
            .issue_static(
                root.path().to_str().unwrap(),
                "p0.html",
                "http://localhost:8080",
            )
            .await
            .unwrap();
        let b = store
            .issue_static(
                root.path().to_str().unwrap(),
                "p1.html",
                "http://localhost:8080",
            )
            .await
            .unwrap();
        // Touch `a` so `b` becomes least recently used.
        assert!(store.lookup(&a.token).await.is_some());
        let c = store
            .issue_static(
                root.path().to_str().unwrap(),
                "p2.html",
                "http://localhost:8080",
            )
            .await
            .unwrap();
        assert!(store.lookup(&a.token).await.is_some());
        assert!(store.lookup(&b.token).await.is_none());
        assert!(store.lookup(&c.token).await.is_some());
    }

    #[tokio::test]
    async fn direct_upstream_lease_issues_reuses_renews_and_revokes() {
        let store = PreviewPathLeaseStore::new();
        let first = store
            .issue_direct_upstream(
                "http://127.0.0.1:5173/dashboard?tab=1",
                "https://agena.example.com",
                Some(8080),
            )
            .await
            .unwrap();
        assert_eq!(first.mode, "proxy-path");
        assert_eq!(first.token.len(), 32);
        assert_eq!(
            first.url,
            format!("/_preview/{}/dashboard?tab=1", first.token)
        );

        // Same upstream origin and workbench origin reuses the token with new path/query.
        let reused = store
            .issue_direct_upstream(
                "http://127.0.0.1:5173/settings?pane=2",
                "https://agena.example.com",
                Some(8080),
            )
            .await
            .unwrap();
        assert_eq!(reused.token, first.token);
        assert_eq!(
            reused.url,
            format!("/_preview/{}/settings?pane=2", first.token)
        );

        // Root URL without trailing slash defaults path to "/".
        let root_url = store
            .issue_direct_upstream(
                "http://192.168.1.50:8080",
                "https://agena.example.com",
                Some(8080),
            )
            .await
            .unwrap();
        assert_ne!(root_url.token, first.token);
        assert_eq!(root_url.url, format!("/_preview/{}/", root_url.token));

        let renewed = store.renew_static(&first.token).await.unwrap();
        assert!(renewed >= first.expires_at);
        assert!(store.lookup(&first.token).await.is_some());

        store.revoke_static(&first.token).await;
        assert!(store.lookup(&first.token).await.is_none());
        assert!(store.renew_static(&first.token).await.is_err());
    }

    #[tokio::test]
    async fn direct_upstream_rejects_invalid_scheme_userinfo_and_loopback_control_port() {
        let store = PreviewPathLeaseStore::new();
        for bad in [
            "ftp://127.0.0.1:5173/",
            "file:///etc/passwd",
            "http://user:pass@127.0.0.1:5173/",
            "http://user@127.0.0.1:5173/",
            "http://127.0.0.1:8080/",
            "http://0.0.0.0:8080/",
            "http://localhost:8080/dashboard",
            "http://[::1]:8080/",
            "http://[::]:8080/",
            "not-a-url",
        ] {
            assert!(
                store
                    .issue_direct_upstream(bad, "http://localhost:5173", Some(8080))
                    .await
                    .is_err(),
                "expected {bad} to be rejected"
            );
        }
        // Wildcard bind addresses normalize to loopback targets.
        let wildcard_v4 = store
            .issue_direct_upstream(
                "http://0.0.0.0:5173/app",
                "http://localhost:5173",
                Some(8080),
            )
            .await
            .unwrap();
        let reused_loopback = store
            .issue_direct_upstream(
                "http://127.0.0.1:5173/other",
                "http://localhost:5173",
                Some(8080),
            )
            .await
            .unwrap();
        assert_eq!(wildcard_v4.token, reused_loopback.token);

        let wildcard_v6 = store
            .issue_direct_upstream("http://[::]:3000/v6", "http://localhost:5173", Some(8080))
            .await
            .unwrap();
        let reused_v6 = store
            .issue_direct_upstream("http://[::1]:3000/v6", "http://localhost:5173", Some(8080))
            .await
            .unwrap();
        assert_eq!(wildcard_v6.token, reused_v6.token);

        // Non-loopback host on the same port as control_port is allowed.
        let lan = store
            .issue_direct_upstream(
                "http://192.168.1.50:8080/app",
                "http://localhost:5173",
                Some(8080),
            )
            .await
            .unwrap();
        assert_eq!(lan.url, format!("/_preview/{}/app", lan.token));
    }

    #[test]
    fn preview_cookie_jar_records_updates_and_deletes_without_browser_leakage() {
        let jar = PreviewCookieJar::new();
        assert!(jar.cookie_header_value().is_none());

        let mut headers = axum::http::HeaderMap::new();
        headers.append(
            axum::http::header::SET_COOKIE,
            axum::http::HeaderValue::from_static("sid=abc123; Path=/; HttpOnly"),
        );
        headers.append(
            axum::http::header::SET_COOKIE,
            axum::http::HeaderValue::from_static("csrftoken=tok999; SameSite=Lax"),
        );
        jar.record_response_headers(&headers);
        assert_eq!(
            jar.cookie_header_value().unwrap().to_str().unwrap(),
            "csrftoken=tok999; sid=abc123"
        );

        let mut expire_headers = axum::http::HeaderMap::new();
        expire_headers.append(
            axum::http::header::SET_COOKIE,
            axum::http::HeaderValue::from_static("sid=; Path=/; Max-Age=0"),
        );
        jar.record_response_headers(&expire_headers);
        assert_eq!(
            jar.cookie_header_value().unwrap().to_str().unwrap(),
            "csrftoken=tok999"
        );

        let v4 = Url::parse("http://127.0.0.1:5173/").unwrap();
        let v6 = Url::parse("http://[::1]:5173/").unwrap();
        let localhost = Url::parse("http://localhost:5173/").unwrap();
        assert_eq!(jar.preferred_target(&v4), v4);
        jar.record_reachable_target(&v6);
        assert_eq!(jar.preferred_target(&v4), v6);
        assert_eq!(jar.preferred_target(&localhost), v6);
        jar.record_reachable_target(&v4);
        assert_eq!(jar.preferred_target(&v6), v4);
        assert_eq!(jar.preferred_target(&localhost), v4);
    }
}
