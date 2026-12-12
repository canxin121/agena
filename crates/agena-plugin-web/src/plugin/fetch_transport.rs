//! Bounded ordinary HTTP retrieval. Every redirect and robots request is
//! authorized before connecting, using the selected proxy or checked DNS addresses.
use super::*;
use agena_web::{WebHttpClientPool, WebHttpRoute};
use moka::{
    future::Cache,
    ops::compute::{CompResult, Op},
};
use tokio::sync::{Semaphore, SemaphorePermit};

// Reserve bytes for the streaming buffer, decoded source, extraction input
// and parser output before opening a response. Large pages queue together
// with small reads without admitting 64 maximum-size bodies at once.
const BYTE_UNIT: usize = 64 * 1024;
const MEMORY_BYTES: usize = 256 * 1024 * 1024;
static PAGE_MEMORY: Semaphore = Semaphore::const_new(MEMORY_BYTES / BYTE_UNIT);

fn admission_units(max_body_bytes: usize) -> usize {
    max_body_bytes
        .saturating_mul(6)
        .saturating_add(1024 * 1024)
        .div_ceil(BYTE_UNIT)
}

pub(super) async fn admit(max_body_bytes: usize) -> SdkResult<SemaphorePermit<'static>> {
    let units = admission_units(max_body_bytes);
    if units > MEMORY_BYTES / BYTE_UNIT {
        return Err(PluginError::invalid_params(
            "Page byte budget exceeds fetch admission capacity",
        ));
    }
    PAGE_MEMORY
        .acquire_many(units as u32)
        .await
        .map_err(|error| PluginError::internal_error(&error))
}

const ROBOTS_BYTES: usize = 512 * 1024;
const REDIRECTS: usize = 10;

#[derive(Hash, PartialEq, Eq)]
struct RobotsKey {
    url: url::Url,
    route: String,
    user_agent: String,
}

pub(super) struct HttpTransport {
    clients: WebHttpClientPool,
    robots: Cache<RobotsKey, Option<Arc<str>>>,
}

impl Default for HttpTransport {
    fn default() -> Self {
        Self {
            clients: WebHttpClientPool::default(),
            robots: Cache::builder()
                .time_to_live(Duration::from_secs(5 * 60))
                .max_capacity(8 * 1024 * 1024)
                .weigher(|key: &RobotsKey, rules: &Option<Arc<str>>| {
                    let size = key.url.as_str().len()
                        + key.route.len()
                        + key.user_agent.len()
                        + rules.as_deref().map_or(0, str::len);
                    size.clamp(32 * 1024, u32::MAX as usize) as u32
                })
                .build(),
        }
    }
}

#[derive(Debug)]
pub(super) struct Source {
    pub final_url: url::Url,
    pub status: u16,
    pub content_type: String,
    pub body: String,
    pub truncated: bool,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub decoding_errors: bool,
    pub warnings: Vec<String>,
    pub admission: SemaphorePermit<'static>,
}

async fn checked_route<F, Fut>(url: &url::Url, resolve: &F) -> SdkResult<WebHttpRoute>
where
    F: Fn(url::Url) -> Fut,
    Fut: Future<Output = SdkResult<WebHttpRoute>>,
{
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(PluginError::invalid_params(
            "fetch URLs must use HTTP(S), without URL credentials",
        ));
    }
    resolve(url.clone()).await
}

impl HttpTransport {
    async fn send(
        &self,
        url: &url::Url,
        options: &WebFetchOptions,
        pacing: &WebFetchCoordinator,
        route: &WebHttpRoute,
    ) -> SdkResult<(reqwest::Response, SemaphorePermit<'static>)> {
        let client = self
            .clients
            .client(url, route, options.timeout)
            .map_err(crawl_error_to_plugin)?;
        let request = client
            .get(url.clone())
            .header(reqwest::header::USER_AGENT, &options.user_agent)
            .header(
                "Accept",
                "text/html, text/plain, application/xhtml+xml, application/json;q=0.9, */*;q=0.1",
            )
            .header(
                reqwest::header::ACCEPT_LANGUAGE,
                "en-US,en;q=0.9,zh-CN;q=0.8",
            )
            .build()
            .map_err(|error| PluginError::internal_error(&error.without_url()))?;
        let slot = pacing.admit_http(url).await;
        let response = route
            .execute(
                &client,
                request,
                options.timeout.min(Duration::from_secs(30)),
                Some(options.timeout),
                None,
            )
            .await
            .map_err(crawl_error_to_plugin)?;
        Ok((response, slot))
    }
}

fn redirect(response: &reqwest::Response, current_url: &url::Url) -> SdkResult<Option<url::Url>> {
    if !matches!(response.status().as_u16(), 301 | 302 | 303 | 307 | 308) {
        return Ok(None);
    }
    let location = response
        .headers()
        .get(reqwest::header::LOCATION)
        .and_then(|value| value.to_str().ok())
        .ok_or_else(|| PluginError::internal("HTTP redirect has no valid Location header"))?;
    let mut next = current_url
        .join(location)
        .map_err(|error| PluginError::invalid_params_error(&error))?;
    next.set_fragment(None);
    Ok(Some(next))
}

async fn bounded_body(
    mut response: reqwest::Response,
    maximum: usize,
    sniff_binary: bool,
) -> SdkResult<(Vec<u8>, bool)> {
    let mut body = Vec::with_capacity(maximum.min(64 * 1024));
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| crawl_error_to_plugin(agena_web::CrawlError::Http(error.without_url())))?
    {
        if sniff_binary && body.len() < 16 {
            let mut header = [0; 16];
            header[..body.len()].copy_from_slice(&body);
            let n = chunk.len().min(header.len() - body.len());
            header[body.len()..body.len() + n].copy_from_slice(&chunk[..n]);
            if binary_signature(&header[..body.len() + n]) {
                return Err(binary_response());
            }
        }
        let remaining = maximum.saturating_sub(body.len());
        body.extend_from_slice(&chunk[..chunk.len().min(remaining)]);
        if chunk.len() > remaining {
            return Ok((body, true));
        }
    }
    Ok((body, false))
}

fn binary_response() -> PluginError {
    PluginError::invalid_params(
        "Page body is binary. Download it explicitly and use an appropriate document reader.",
    )
}

fn binary_signature(bytes: &[u8]) -> bool {
    [
        b"%PDF-".as_slice(),
        b"\x89PNG\r\n\x1a\n",
        b"\xff\xd8\xff",
        b"PK\x03\x04",
        b"\x1f\x8b",
        b"GIF87a",
        b"GIF89a",
    ]
    .into_iter()
    .any(|magic| bytes.starts_with(magic))
}

fn binary_content_type(content_type: &str) -> bool {
    let media = content_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    (media.starts_with("image/") && media != "image/svg+xml")
        || media.starts_with("audio/")
        || media.starts_with("video/")
        || media.starts_with("font/")
        || matches!(
            media.as_str(),
            "application/pdf"
                | "application/zip"
                | "application/gzip"
                | "application/x-7z-compressed"
                | "application/wasm"
        )
}

enum RobotsHop {
    Rules(Option<Arc<str>>),
    Redirect(url::Url),
}

async fn read_robots(response: reqwest::Response, url: &url::Url) -> SdkResult<RobotsHop> {
    if let Some(next) = redirect(&response, url)? {
        return Ok(RobotsHop::Redirect(next));
    }
    let status = response.status();
    if status.as_u16() == 401 || status.as_u16() == 403 {
        return Err(PluginError::invalid_params(
            "robots.txt denies access to this origin",
        ));
    }
    if status.is_client_error() {
        return Ok(RobotsHop::Rules(None));
    }
    if !status.is_success() {
        return Err(PluginError::internal(format!(
            "robots.txt returned HTTP {}; fetch did not continue",
            status.as_u16()
        )));
    }
    let (bytes, truncated) = bounded_body(response, ROBOTS_BYTES, false).await?;
    if truncated {
        return Err(PluginError::internal(
            "robots.txt exceeds the 512 KiB parsing budget; fetch did not continue",
        ));
    }
    Ok(RobotsHop::Rules(Some(Arc::from(
        String::from_utf8_lossy(&bytes).as_ref(),
    ))))
}

impl HttpTransport {
    async fn robots_hop(
        &self,
        url: &url::Url,
        options: &WebFetchOptions,
        pacing: &WebFetchCoordinator,
        route: &WebHttpRoute,
    ) -> SdkResult<RobotsHop> {
        let key = RobotsKey {
            url: url.clone(),
            route: route.cache_key(),
            user_agent: options.user_agent.clone(),
        };
        if let Some(rules) = self.robots.get(&key).await {
            return Ok(RobotsHop::Rules(rules));
        }
        let mut uncached = None;
        let outcome_slot = &mut uncached;
        let result = self
            .robots
            .entry(key)
            .and_compute_with(|entry| {
                Box::pin(async move {
                    if entry.is_some() {
                        return Op::Nop;
                    }
                    let outcome = async {
                        let (response, _slot) = self.send(url, options, pacing, route).await?;
                        let status = response.status();
                        let rules = read_robots(response, url).await?;
                        Ok((
                            rules,
                            status.is_success() || matches!(status.as_u16(), 404 | 410),
                        ))
                    }
                    .await;
                    match outcome {
                        Ok((RobotsHop::Rules(rules), true)) => Op::Put(rules),
                        outcome => {
                            *outcome_slot = Some(outcome.map(|(hop, _)| hop));
                            Op::Nop
                        }
                    }
                })
            })
            .await;
        match result {
            CompResult::Inserted(entry) | CompResult::Unchanged(entry) => {
                Ok(RobotsHop::Rules(entry.into_value()))
            }
            CompResult::StillNone(_) => uncached.expect("uncached robots outcome"),
            _ => unreachable!("robots cache entries are only inserted"),
        }
    }

    pub(super) async fn robots<F, Fut>(
        &self,
        target: &url::Url,
        options: &WebFetchOptions,
        pacing: &WebFetchCoordinator,
        resolve: &F,
    ) -> SdkResult<Option<Arc<str>>>
    where
        F: Fn(url::Url) -> Fut,
        Fut: Future<Output = SdkResult<agena_web::WebHttpRoute>>,
    {
        let mut url = target
            .join("/robots.txt")
            .map_err(|error| PluginError::invalid_params_error(&error))?;
        url.set_query(None);
        let mut visited = BTreeSet::new();
        for _ in 0..=REDIRECTS {
            if !visited.insert(url.to_string()) {
                break;
            }
            // Resolve and authorize even on a cache hit. Redirects are followed
            // only within this invocation, after authorizing their own URL and IPs.
            let route = checked_route(&url, resolve).await?;
            match self.robots_hop(&url, options, pacing, &route).await? {
                RobotsHop::Rules(rules) => return Ok(rules),
                RobotsHop::Redirect(next) => url = next,
            }
        }
        Err(PluginError::internal(
            "robots.txt redirect loop or redirect budget exceeded",
        ))
    }

    pub(super) async fn fetch<F, Fut>(
        &self,
        initial: &url::Url,
        options: &WebFetchOptions,
        pacing: &WebFetchCoordinator,
        resolve: F,
    ) -> SdkResult<Source>
    where
        F: Fn(url::Url) -> Fut,
        Fut: Future<Output = SdkResult<agena_web::WebHttpRoute>>,
    {
        let operation = async {
            let admission = admit(options.max_body_bytes).await?;
            let routes = Mutex::new(BTreeMap::<url::Url, WebHttpRoute>::new());
            let scoped_route = |target: url::Url| {
                let routes = &routes;
                let resolve = &resolve;
                async move {
                    if let Some(route) = routes.lock().await.get(&target).cloned() {
                        return Ok(route);
                    }
                    let route = resolve(target.clone()).await?;
                    routes.lock().await.insert(target, route.clone());
                    Ok(route)
                }
            };
            let mut url = initial.clone();
            let mut visited = BTreeSet::new();
            let mut policies = BTreeMap::new();
            for _ in 0..=REDIRECTS {
                if !visited.insert(url.to_string()) {
                    break;
                }
                if options.respect_robots_txt {
                    let origin = url.origin().ascii_serialization();
                    if let std::collections::btree_map::Entry::Vacant(entry) =
                        policies.entry(origin.clone())
                    {
                        entry.insert(self.robots(&url, options, pacing, &scoped_route).await?);
                    }
                    if let Some(Some(parser)) = policies.get(&origin)
                        && !agena_web::robots_allows(parser, &options.user_agent, url.as_str())
                    {
                        return Err(PluginError::invalid_params(
                            "robots.txt disallows the requested page",
                        ));
                    }
                }
                let route = checked_route(&url, &scoped_route).await?;
                let (response, _slot) = self.send(&url, options, pacing, &route).await?;
                if let Some(next) = redirect(&response, &url)? {
                    url = next;
                    continue;
                }
                let status = response.status().as_u16();
                let header = |name| {
                    response
                        .headers()
                        .get(name)
                        .and_then(|value| value.to_str().ok())
                        .map(str::to_owned)
                };
                let content_type = header(reqwest::header::CONTENT_TYPE).unwrap_or_default();
                let etag = header(reqwest::header::ETAG);
                let last_modified = header(reqwest::header::LAST_MODIFIED);
                if binary_content_type(&content_type) {
                    return Err(binary_response());
                }
                let (bytes, truncated) =
                    bounded_body(response, options.max_body_bytes, true).await?;
                let permit = agena_plugin_support::BLOCKING_PLUGIN_WORKERS
                    .acquire()
                    .await
                    .map_err(|error| PluginError::internal_error(&error))?;
                return tokio::task::spawn_blocking(move || {
                    let _permit = permit;
                    let (body, decoding_errors) =
                        agena_web::decode_response_body(&bytes, &content_type);
                    if body.contains('\0') {
                        return Err(binary_response());
                    }
                    Ok(Source {
                        final_url: url,
                        status,
                        content_type,
                        body,
                        truncated,
                        etag,
                        last_modified,
                        decoding_errors,
                        warnings: Vec::new(),
                        admission,
                    })
                })
                .await
                .map_err(|error| PluginError::internal_error(&error))?;
            }
            Err(PluginError::internal(
                "fetch redirect loop or ten-redirect budget exceeded",
            ))
        };
        agena_plugin_host::sdk::permission_wait::timeout(options.timeout, operation)
            .await
            .map_err(|_| content::fetch_timeout())?
    }
}

fn exceeds_markup_budget(body: &str, content_type: &str) -> bool {
    let media = content_type.split(';').next().unwrap_or_default().trim();
    let html = media.eq_ignore_ascii_case("text/html")
        || media.eq_ignore_ascii_case("application/xhtml+xml")
        || (media.is_empty() || media.eq_ignore_ascii_case("application/octet-stream"))
            && (body.trim_start().starts_with('<')
                || body
                    .as_bytes()
                    .windows(5)
                    .any(|window| window.eq_ignore_ascii_case(b"<html")));
    if !html {
        return false;
    }
    // DOM extraction checks actual elements after parsing. Bound the amount
    // of markup presented to the parser so allocating the tree is also safe.
    body.bytes()
        .filter(|&byte| byte == b'<')
        .nth(100_000)
        .is_some()
        || body
            .bytes()
            .filter(|&byte| byte == b'=')
            .nth(200_000)
            .is_some()
}

pub(super) async fn extract(source: Source, requested: url::Url) -> SdkResult<FetchedPage> {
    let permit = agena_plugin_support::BLOCKING_PLUGIN_WORKERS
        .acquire()
        .await
        .map_err(|error| PluginError::internal_error(&error))?;
    let decoding_errors = source.decoding_errors;
    let source_warnings = source.warnings;
    let (mut page, _admission) = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        if exceeds_markup_budget(&source.body, &source.content_type) {
            let mut page = agena_web::extract_page_from_body(
                &requested,
                &source.final_url,
                "text/plain",
                source.status,
                true,
                false,
                "",
                source.etag,
                source.last_modified,
            );
            page.content_type = source.content_type;
            page.content_status = agena_web::PageContentStatus::TooComplex;
            page.extraction_strategy = "markup_budget".into();
            page.raw_html_hash.clear();
            page.warnings
                .push("HTML exceeded the parser's markup budget.".into());
            return (page, source.admission);
        }
        let page = agena_web::extract_page_from_body(
            &requested,
            &source.final_url,
            &source.content_type,
            source.status,
            source.truncated,
            false,
            &source.body,
            source.etag,
            source.last_modified,
        );
        (page, source.admission)
    })
    .await
    .map_err(|error| PluginError::internal_error(&error))?;
    if decoding_errors {
        page.warnings.push(
            "Response decoding replaced invalid byte sequences (possibly at a truncated boundary)."
                .into(),
        );
    }
    page.warnings.extend(source_warnings);
    Ok(page)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn binary_probe_preserves_text_types_and_recognizes_signatures() {
        assert!(binary_content_type("Application/PDF; version=1"));
        assert!(!binary_content_type("image/svg+xml"));
        assert!(!binary_content_type("application/octet-stream"));
        assert!(binary_signature(b"%PDF-1.7"));
        assert!(!binary_signature(b"ordinary UTF-8"));
    }

    #[test]
    fn byte_admission_excludes_two_maximum_size_pages_and_html_preflight_limits_markup() {
        let pool = Semaphore::new(MEMORY_BYTES / BYTE_UNIT);
        let large = admission_units(32 * 1024 * 1024) as u32;
        let _permit = pool.try_acquire_many(large).unwrap();
        assert!(pool.try_acquire_many(large).is_err());
        assert!(
            pool.try_acquire_many(admission_units(1024 * 1024) as u32)
                .is_ok()
        );
        let markup = "<i>".repeat(100_001);
        assert!(exceeds_markup_budget(&markup, "text/html"));
        assert!(!exceeds_markup_budget(&markup, "text/plain"));
    }

    #[tokio::test]
    async fn robots_and_keep_alive_are_reused_without_reusing_authorization() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let url = url::Url::parse(&format!("http://fixture.invalid:{}/", address.port())).unwrap();
        let transport = HttpTransport::default();
        let pacing = WebFetchCoordinator::new(WebFetchCoordinatorConfig {
            cache_ttl: Duration::ZERO,
            cache_capacity: 0,
            per_host_delay: Duration::from_millis(10),
        });
        let checks = std::sync::Mutex::new(Vec::new());
        let deny_robots = std::sync::atomic::AtomicBool::new(false);
        let resolve = |target: url::Url| {
            checks.lock().unwrap().push(target.path().to_owned());
            std::future::ready(
                if target.path() == "/robots.txt"
                    && deny_robots.load(std::sync::atomic::Ordering::Relaxed)
                {
                    Err(PluginError::from_kind(
                        agena_plugin_sdk::PluginErrorKind::PolicyDenied,
                        "robots route denied",
                    ))
                } else {
                    Ok(WebHttpRoute::default().with_addresses(vec![address]))
                },
            )
        };
        let server = async {
            let (mut stream, _) = listener.accept().await.unwrap();
            for (path, body) in [
                ("/robots.txt", "User-agent: *\nDisallow: /private\n"),
                ("/first", "first"),
                ("/second", "second"),
            ] {
                let mut headers = Vec::new();
                while !headers.ends_with(b"\r\n\r\n") {
                    headers.push(stream.read_u8().await.unwrap());
                    assert!(headers.len() < 8192);
                }
                assert!(
                    String::from_utf8(headers)
                        .unwrap()
                        .starts_with(&format!("GET {path} "))
                );
                stream.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
            }
        };
        let calls = async {
            let options = WebFetchOptions {
                respect_robots_txt: true,
                ..Default::default()
            };
            for path in ["first", "second"] {
                let page = transport
                    .fetch(&url.join(path).unwrap(), &options, &pacing, &resolve)
                    .await
                    .unwrap();
                assert_eq!(page.body, path);
            }
            let blocked = transport
                .fetch(&url.join("private").unwrap(), &options, &pacing, &resolve)
                .await
                .unwrap_err();
            assert!(
                blocked
                    .diagnostic_message()
                    .contains("robots.txt disallows")
            );
            deny_robots.store(true, std::sync::atomic::Ordering::Relaxed);
            let error = transport
                .fetch(&url.join("third").unwrap(), &options, &pacing, &resolve)
                .await
                .unwrap_err();
            assert_eq!(error.kind, agena_plugin_sdk::PluginErrorKind::PolicyDenied);
        };
        tokio::time::timeout(Duration::from_secs(3), async {
            tokio::join!(server, calls);
        })
        .await
        .unwrap();
        assert_eq!(
            *checks.lock().unwrap(),
            [
                "/robots.txt",
                "/first",
                "/robots.txt",
                "/second",
                "/robots.txt",
                "/robots.txt"
            ]
        );
    }

    #[tokio::test]
    async fn fetch_and_robots_reauthorize_redirects_before_the_next_connection() {
        for check_robots in [false, true] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let endpoint = listener.local_addr().unwrap();
            let denied = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            denied.set_nonblocking(true).unwrap();
            let url = url::Url::parse(&format!(
                "http://approved.invalid:{}/start",
                endpoint.port()
            ))
            .unwrap();
            let next = format!(
                "http://denied.invalid:{}/private",
                denied.local_addr().unwrap().port()
            );
            let next_for_server = next.clone();
            let server = tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut headers = Vec::new();
                while !headers.ends_with(b"\r\n\r\n") {
                    headers.push(stream.read_u8().await.unwrap());
                    assert!(headers.len() < 8192);
                }
                stream.write_all(format!("HTTP/1.1 302 Found\r\nLocation: {next_for_server}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes()).await.unwrap();
                String::from_utf8(headers).unwrap()
            });
            let seen = std::sync::Mutex::new(Vec::new());
            let resolve = |target: url::Url| {
                seen.lock().unwrap().push(target.to_string());
                std::future::ready(if target.host_str() == Some("approved.invalid") {
                    Ok(agena_web::WebHttpRoute::default().with_addresses(vec![endpoint]))
                } else {
                    Err(PluginError::from_kind(
                        agena_plugin_sdk::PluginErrorKind::PolicyDenied,
                        "redirect destination denied",
                    ))
                })
            };
            let options = WebFetchOptions {
                timeout: Duration::from_secs(3),
                user_agent: "Agena-Worker-Header-Fixture".into(),
                respect_robots_txt: false,
                ..Default::default()
            };
            let transport = HttpTransport::default();
            let pacing = WebFetchCoordinator::new(WebFetchCoordinatorConfig {
                cache_ttl: Duration::ZERO,
                cache_capacity: 0,
                per_host_delay: Duration::from_millis(1),
            });
            let error = if check_robots {
                transport
                    .robots(&url, &options, &pacing, &resolve)
                    .await
                    .unwrap_err()
            } else {
                transport
                    .fetch(&url, &options, &pacing, resolve)
                    .await
                    .unwrap_err()
            };
            assert_eq!(error.kind, agena_plugin_sdk::PluginErrorKind::PolicyDenied);
            {
                let requests = seen.lock().unwrap();
                assert_eq!(requests.len(), 2);
                assert_eq!(requests[1], next);
            }
            assert_eq!(
                denied.accept().unwrap_err().kind(),
                std::io::ErrorKind::WouldBlock
            );
            let headers = tokio::time::timeout(Duration::from_secs(3), server)
                .await
                .unwrap()
                .unwrap()
                .to_ascii_lowercase();
            assert!(headers.contains("user-agent: agena-worker-header-fixture\r\n"));
            assert!(headers.contains("accept: text/html"));
        }
    }
}
