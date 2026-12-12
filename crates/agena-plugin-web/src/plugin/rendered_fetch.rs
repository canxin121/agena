//! Ephemeral JavaScript rendering powered by `agena.browser`'s shared managed
//! Chrome runtime (including Linux MXC process and network sandboxing when
//! active). CDP gates HTTP requests, pauses new targets, and disables
//! WebSocket, WebTransport and WebRTC page APIs.
use super::*;
use agena_plugin_browser::driver::{
    BrowserDriver, BrowserRequestPolicy, CdpEvent, DomFormat, PageEvents,
};
use agena_plugin_host::sdk::permission_wait::{self, Deadline};
use moka::future::Cache;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Mutex as SyncMutex, MutexGuard};
use tokio::{
    sync::{Semaphore, SemaphorePermit},
    time::Instant,
};

static RENDERS: Semaphore = Semaphore::const_new(2);

fn lock_unpoisoned<T>(mutex: &SyncMutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub(super) fn runtime_available(plugin: &WebPlugin) -> bool {
    plugin.browser.render_runtime_available()
}

pub(super) fn require_runtime(plugin: &WebPlugin) -> SdkResult<()> {
    plugin.browser.require_render_runtime()
}

pub(super) async fn fetch(
    plugin: &WebPlugin,
    url: &url::Url,
    options: &WebFetchOptions,
) -> SdkResult<FetchedPage> {
    require_runtime(plugin)?;
    let source = fetch_source(plugin, url, options, None).await?;
    let mut page = fetch_transport::extract(source, url.clone()).await?;
    page.rendered = true;
    Ok(page)
}

pub(super) async fn search_source(
    plugin: &WebPlugin,
    url: &url::Url,
    remaining: Duration,
) -> SdkResult<agena_web::WebSearchPage> {
    require_runtime(plugin)?;
    let mut options = plugin.web_fetch_options()?;
    options.timeout = remaining;
    options.max_body_bytes = 4 * 1024 * 1024;
    options.respect_robots_txt = false;
    options.browser.wait_timeout = options.browser.wait_timeout.min(remaining);
    options.browser.wait_for_selector = None;
    options.browser.delay = Some(Duration::from_millis(500));
    let source = permission_wait::timeout(
        remaining,
        fetch_source(plugin, url, &options, Some(url.origin())),
    )
    .await
    .map_err(|_| content::fetch_timeout())??;
    if source.truncated {
        return Err(PluginError::internal(
            "rendered search page exceeded its body budget",
        ));
    }
    Ok(agena_web::WebSearchPage {
        final_url: source.final_url,
        status: source.status,
        html: source.body,
        retry_after_secs: None,
    })
}

struct RenderPolicy {
    host: Arc<dyn HostClient>,
    network: network_policy::WebNetworkConfig,
    pacing: Arc<WebFetchCoordinator>,
    options: WebFetchOptions,
    transport: Arc<fetch_transport::HttpTransport>,
    robots: Mutex<BTreeMap<String, Option<Arc<str>>>>,
    approved: Cache<url::Url, ()>,
    search_origin: Option<url::Origin>,
}

impl RenderPolicy {
    async fn verify(&self, raw: &str, document: bool) -> SdkResult<url::Url> {
        if agena_plugin_host::sdk::host_api::current_host_callback_context().is_none() {
            return Err(PluginError::internal(
                "rendered network authorization requires an active tool call",
            ));
        }
        let target = prepare_fetch_url(raw).map_err(crawl_error_to_plugin)?;
        if document
            && self
                .search_origin
                .as_ref()
                .is_some_and(|origin| *origin != target.origin())
        {
            return Err(PluginError::invalid_params(
                "rendered search redirect left the selected engine origin",
            ));
        }
        self.approved
            .try_get_with(
                target.clone(),
                network_policy::require_browser_target(
                    &target,
                    &self.network.fake_ip_ranges,
                    self.host.as_ref(),
                ),
            )
            .await
            .map_err(|error| (*error).clone())?;
        if document && self.options.respect_robots_txt {
            let origin = target.origin().ascii_serialization();
            let mut policies = self.robots.lock().await;
            if let std::collections::btree_map::Entry::Vacant(entry) =
                policies.entry(origin.clone())
            {
                let rules = self
                    .transport
                    .robots(&target, &self.options, &self.pacing, &|url| async move {
                        self.host
                            .require_pinned_http_permission(url.to_string())
                            .await?;
                        resolve_public_http_route(&url, &self.network, self.host.as_ref()).await
                    })
                    .await?;
                entry.insert(rules);
            }
            if let Some(Some(rules)) = policies.get(&origin)
                && !agena_web::robots_allows(rules, &self.options.user_agent, target.as_str())
            {
                return Err(PluginError::invalid_params(
                    "robots.txt disallows this rendered document",
                ));
            }
        }
        Ok(target)
    }
}

async fn fetch_source(
    plugin: &WebPlugin,
    url: &url::Url,
    options: &WebFetchOptions,
    search_origin: Option<url::Origin>,
) -> SdkResult<fetch_transport::Source> {
    let _slot = RENDERS
        .acquire()
        .await
        .map_err(|error| PluginError::internal_error(&error))?;
    let admission = fetch_transport::admit(options.max_body_bytes).await?;
    let _lease = plugin.browser.lease()?;
    let state = plugin.state()?;
    let policy = Arc::new(RenderPolicy {
        host: state.host.clone(),
        network: state.config.network.clone(),
        pacing: state.fetch_coordinator.clone(),
        options: options.clone(),
        transport: state.http_transport.clone(),
        robots: Mutex::default(),
        approved: Cache::new(512),
        search_origin,
    });
    policy.verify(url.as_str(), true).await?;
    let endpoint = plugin.browser.render_endpoint(&state.host).await?;
    render(&endpoint, url, options, policy, admission).await
}

async fn render(
    endpoint: &str,
    url: &url::Url,
    options: &WebFetchOptions,
    policy: Arc<RenderPolicy>,
    admission: SemaphorePermit<'static>,
) -> SdkResult<fetch_transport::Source> {
    // This socket owns the disposable context. Dropping it abandons the
    // context even if cancellation happens during a provisioning command.
    let root = BrowserDriver::connect_root(endpoint, None).await?;
    let context = root.create_context().await?;
    let operation = async {
        let mut watcher = root.watch_new_pages().await?;
        let id = root.create_blank_target(Some(&context)).await?;
        let next_target = async {
            while let Some((root, event)) = watcher.next().await {
                let info = &event.params["targetInfo"];
                if info["browserContextId"] != context {
                    continue;
                }
                if info["targetId"] == id && info["url"] == "about:blank" {
                    // This exact created target has no author code. Its policy
                    // is installed on the blank document before navigating.
                    if event.params["waitingForDebugger"] == true {
                        let session = event.params["sessionId"].as_str().ok_or_else(|| {
                            PluginError::internal("Chrome returned no paused target session")
                        })?;
                        root.resume_new_page(session).await?;
                    }
                    return Ok(());
                }
                close_new_target(&root, info).await?;
            }
            Err(PluginError::internal(
                "Rendered target watch ended during page creation",
            ))
        };
        permission_wait::timeout(Duration::from_secs(5), next_target)
            .await
            .map_err(|_| content::fetch_timeout())??;
        let watched_context = context.clone();
        let watched_id = id.clone();
        let target_watch = async move {
            while let Some((root, event)) = watcher.next().await {
                let info = &event.params["targetInfo"];
                if info["browserContextId"] == watched_context && info["targetId"] != watched_id {
                    close_new_target(&root, info).await?;
                }
            }
            Err(PluginError::internal(
                "Rendered target watch ended before capture",
            ))
        };
        // The context watch runs throughout the operation, including startup
        // of the page socket and the interval in which Chrome serializes HTML.
        let capture = async {
            let (events, mut stream) = mpsc::channel(1024);
            let page = root
                .connect_page(endpoint, &id, Some(&context), PageEvents::Network(events))
                .await?;
            let request_policy = policy.clone();
            let authorize: BrowserRequestPolicy = Arc::new(move |raw, document| {
                let policy = request_policy.clone();
                Box::pin(async move {
                    let target = policy.verify(&raw, document).await?;
                    if document {
                        policy.pacing.wait_for_url_host(&target).await;
                    }
                    Ok(())
                })
            });
            let _authorization = page.authorize(authorize)?;
            let traffic = SyncMutex::new(Traffic::new(options.max_body_bytes));
            let content = async {
                let (final_url, status, body, warnings) =
                    capture_document(&page, url, options, &traffic).await?;
                policy.verify(final_url.as_str(), true).await?;
                Ok::<_, PluginError>((final_url, status, body, warnings))
            };
            let (final_url, status, body, warnings) = {
                let meter = async {
                    while let Some(event) = stream.recv().await {
                        lock_unpoisoned(&traffic).record(event)?;
                    }
                    Err(PluginError::internal(
                        "Render event stream closed before capture",
                    ))
                };
                tokio::select! {
                    biased;
                    failure = meter => return failure,
                    result = content => result?,
                }
            };
            while let Ok(event) = stream.try_recv() {
                lock_unpoisoned(&traffic).record(event)?;
            }
            Ok(fetch_transport::Source {
                final_url,
                status,
                content_type: "text/html; charset=utf-8".into(),
                body: body.text,
                truncated: body.truncated,
                etag: None,
                last_modified: None,
                decoding_errors: false,
                warnings,
                admission,
            })
        };
        tokio::select! {
            biased;
            failure = target_watch => failure,
            result = capture => result,
        }
    }
    .await;
    tokio::spawn(async move {
        if let Err(error) = root
            .command_with_timeout(
                "Target.disposeBrowserContext",
                json!({"browserContextId": context}),
                Duration::from_secs(1),
            )
            .await
        {
            root.disconnect();
            tracing::warn!(diagnostic = %error.diagnostic_message(), "render context cleanup failed");
        }
    });
    operation
}

async fn close_new_target(root: &BrowserDriver, info: &Value) -> SdkResult<()> {
    let target = info["targetId"]
        .as_str()
        .ok_or_else(|| PluginError::internal("Chrome returned an unidentified rendered target"))?;
    match root
        .command_with_timeout(
            "Target.closeTarget",
            json!({"targetId": target}),
            Duration::from_secs(2),
        )
        .await
    {
        Ok(result) if result["success"] == true => Ok(()),
        Err(error)
            if error
                .diagnostic_message()
                .contains("No target with given id") =>
        {
            Ok(())
        }
        Err(error) => Err(error),
        Ok(_) => Err(PluginError::internal(
            "Chrome did not close an unadmitted rendered target",
        )),
    }
}

async fn capture_document(
    page: &BrowserDriver,
    url: &url::Url,
    options: &WebFetchOptions,
    traffic: &SyncMutex<Traffic>,
) -> SdkResult<(
    url::Url,
    u16,
    agena_plugin_browser::driver::ResponseBody,
    Vec<String>,
)> {
    let navigation = page
        .command("Page.navigate", json!({"url":url.as_str()}))
        .await?;
    if navigation.get("errorText").is_some() {
        return Err(PluginError::internal("Rendered page navigation failed"));
    }
    let selector = serde_json::to_string(&options.browser.wait_for_selector)
        .map_err(|error| PluginError::internal_error(&error))?;
    let ready = format!(
        "document.readyState === 'complete' && ({selector} === null || document.querySelector({selector}) !== null)"
    );
    let fallback_ready = format!(
        "(document.readyState === 'complete' || document.readyState === 'interactive') && ({selector} === null || document.querySelector({selector}) !== null)"
    );
    let mut warnings = Vec::new();
    let readiness = Deadline::new(options.browser.wait_timeout);
    match readiness
        .run(async {
            loop {
                let frame = page.main_frame().await?;
                if lock_unpoisoned(traffic).ready(&frame, options.browser.wait_for_network_idle)
                    && page.evaluate(&ready).await?.as_bool() == Some(true)
                {
                    return Ok::<_, PluginError>(());
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
    {
        Ok(result) => result?,
        Err(_) => {
            // If the main document finished navigating and the DOM is ready, capture
            // the rendered page instead of discarding it due to long-polling or analytics.
            let frame = page.main_frame().await?;
            let dom_ready = lock_unpoisoned(traffic).status(&frame).is_some()
                && page.evaluate(&fallback_ready).await?.as_bool() == Some(true);
            if !dom_ready {
                return Err(content::fetch_timeout());
            }
            warnings.push(
                "Rendered page was captured before background network activity went idle.".into(),
            );
        }
    }
    if let Some(delay) = options.browser.delay {
        tokio::time::sleep(delay).await;
    }
    let before = page.main_frame().await?;
    let (captured_url, document) = page
        .capture_dom(
            DomFormat::Html,
            None,
            None,
            options.max_body_bytes,
            options.browser.wait_timeout,
        )
        .await?;
    let after = page.main_frame().await?;
    let final_url = prepare_fetch_url(&captured_url).map_err(crawl_error_to_plugin)?;
    let same_document = ["id", "loaderId", "url", "urlFragment"]
        .into_iter()
        .all(|key| before[key] == after[key]);
    if !same_document
        || before["url"]
            .as_str()
            .and_then(|url| prepare_fetch_url(url).ok())
            .as_ref()
            != Some(&final_url)
    {
        return Err(PluginError::internal(
            "Rendered document changed during capture",
        ));
    }
    let status = lock_unpoisoned(traffic).status(&after).ok_or_else(|| {
        PluginError::internal("No HTTP response matched the captured rendered document")
    })?;
    Ok((final_url, status, document, warnings))
}

struct Traffic {
    pending: HashMap<(Option<String>, String), (u64, u64)>,
    documents: BTreeMap<(String, String), u16>,
    bytes: u64,
    max_bytes: u64,
    redirects: usize,
    last_network: Instant,
}

impl Traffic {
    fn new(max_body_bytes: usize) -> Self {
        Self {
            pending: HashMap::new(),
            documents: BTreeMap::new(),
            bytes: 0,
            max_bytes: max_body_bytes.saturating_mul(4) as u64,
            redirects: 0,
            last_network: Instant::now(),
        }
    }

    fn record(&mut self, event: CdpEvent) -> SdkResult<()> {
        let p = &event.params;
        let Some(request) = p["requestId"].as_str() else {
            return Ok(());
        };
        let key = (event.session_id, request.to_owned());
        match event.method.as_str() {
            "Network.requestWillBeSent" => {
                if self.pending.len() >= 4096 {
                    return Err(PluginError::internal(
                        "Rendered outstanding request budget exceeded",
                    ));
                }
                self.pending.insert(key, (0, 0));
                if p["type"] == "Document" && p.get("redirectResponse").is_some() {
                    self.redirects += 1;
                    if self.redirects > 10 {
                        return Err(PluginError::internal("Rendered redirect budget exceeded"));
                    }
                }
            }
            "Network.dataReceived" => {
                let decoded = p["dataLength"].as_u64().unwrap_or_default();
                let encoded = p["encodedDataLength"].as_u64().unwrap_or_default();
                if self.pending.len() >= 4096 && !self.pending.contains_key(&key) {
                    return Err(PluginError::internal(
                        "Rendered outstanding request budget exceeded",
                    ));
                }
                let (body, wire) = self.pending.entry(key).or_default();
                let previous = (*body).max(*wire);
                *body = body.saturating_add(decoded);
                *wire = wire.saturating_add(encoded);
                self.bytes = self
                    .bytes
                    .saturating_add((*body).max(*wire).saturating_sub(previous));
            }
            "Network.loadingFinished" | "Network.loadingFailed" => {
                let (body, wire) = self.pending.remove(&key).unwrap_or_default();
                let total = p["encodedDataLength"].as_u64().unwrap_or_default();
                self.bytes = self
                    .bytes
                    .saturating_add(total.saturating_sub(body.max(wire)));
            }
            "Network.responseReceived" if p["type"] == "Document" => {
                if let (Some(frame), Some(loader), Some(url), Some(status)) = (
                    p["frameId"].as_str(),
                    p["loaderId"].as_str(),
                    p["response"]["url"].as_str(),
                    p["response"]["status"].as_f64(),
                ) {
                    if self.documents.len() >= 256 || url.len() > 8192 {
                        return Err(PluginError::internal("Rendered document budget exceeded"));
                    }
                    self.documents
                        .insert((frame.into(), loader.into()), status as u16);
                }
            }
            _ => return Ok(()),
        }
        self.last_network = Instant::now();
        if self.bytes > self.max_bytes {
            return Err(PluginError::internal(
                "Rendered resource data budget exceeded",
            ));
        }
        Ok(())
    }

    fn ready(&self, frame: &Value, idle: bool) -> bool {
        self.status(frame).is_some()
            && (!idle
                || (self.pending.is_empty()
                    && self.last_network.elapsed() >= Duration::from_millis(500)))
    }

    fn status(&self, frame: &Value) -> Option<u16> {
        // A same-document history update keeps the network response's loader.
        self.documents
            .get(&(
                frame["id"].as_str()?.into(),
                frame["loaderId"].as_str()?.into(),
            ))
            .copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metering_includes_child_frames_and_uses_the_captured_loader() {
        let mut traffic = Traffic::new(20);
        for (sid, frame, loader, status) in [
            ("main", "main", "old", 200),
            ("main", "main", "new", 404),
            ("child", "child", "new", 202),
        ] {
            traffic.record(CdpEvent {
                session_id: Some(sid.into()),
                method: "Network.responseReceived".into(),
                params: json!({"type":"Document", "requestId":"1", "frameId":frame,"loaderId":loader,
                    "response":{"url":"https://example.test/","status":status}}),
            }).unwrap();
        }
        let live = json!({"id":"main", "loaderId":"new", "url":"https://example.test/spa"});
        assert!(traffic.ready(&live, false));
        assert_eq!(traffic.status(&live), Some(404));
        assert_eq!(
            traffic.status(&json!({"id":"main", "loaderId":"unknown"})),
            None
        );
        for sid in ["main", "child"] {
            let result = traffic.record(CdpEvent {
                session_id: Some(sid.into()),
                method: "Network.dataReceived".into(),
                params: json!({"requestId":"1","dataLength":41}),
            });
            assert_eq!(result.is_ok(), sid == "main");
        }
    }
}
