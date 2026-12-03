use super::*;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct WebConfig {
    pub network: network_policy::WebNetworkConfig,
    pub fetch: WebFetchConfig,
    pub crawl: WebCrawlConfig,
    pub search: WebSearchConfig,
    pub store: WebStoreConfig,
    pub browser: WebRenderConfig,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
/// Fetch configuration of the web plugin.
pub struct WebFetchConfig {
    pub extractor: agena_web::ExtractionBackend,
    #[serde(default = "default_web_fetch_enabled")]
    pub enabled: bool,
    pub request: WebRequestConfig,
    pub cache: WebFetchCacheConfig,
}

impl Default for WebFetchConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            extractor: agena_web::ExtractionBackend::default(),
            request: WebRequestConfig::default(),
            cache: WebFetchCacheConfig::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
/// Request behavior of the web plugin.
pub struct WebRequestConfig {
    pub delay_ms: u64,
    pub timeout_secs: u64,
    pub max_body_bytes: u64,
    pub respect_robots_txt: bool,
}

impl Default for WebRequestConfig {
    fn default() -> Self {
        Self {
            delay_ms: 400,
            timeout_secs: 30,
            max_body_bytes: 5 * 1024 * 1024,
            respect_robots_txt: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
/// Cache configuration of the web plugin.
pub struct WebFetchCacheConfig {
    pub ttl_secs: u64,
    pub capacity: u64,
}

impl Default for WebFetchCacheConfig {
    fn default() -> Self {
        Self {
            ttl_secs: 15 * 60,
            capacity: 128,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
/// Crawl configuration of the web plugin.
pub struct WebCrawlConfig {
    pub defaults: WebCrawlDefaultsConfig,
    pub limits: WebCrawlLimitsConfig,
    pub indexing: WebCrawlIndexingConfig,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
/// Default crawl settings of the web plugin.
pub struct WebCrawlDefaultsConfig {
    pub max_pages: u32,
    pub concurrency: u32,
    pub max_depth: u32,
    pub same_host_only: bool,
}

impl Default for WebCrawlDefaultsConfig {
    fn default() -> Self {
        Self {
            max_pages: 10,
            concurrency: 4,
            max_depth: 1,
            same_host_only: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
/// Crawl limits of the web plugin.
pub struct WebCrawlLimitsConfig {
    pub max_pages: u32,
    pub concurrency: u32,
    pub max_depth: u32,
}

impl Default for WebCrawlLimitsConfig {
    fn default() -> Self {
        Self {
            max_pages: 100,
            concurrency: 16,
            max_depth: 4,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
/// Indexing settings of the web plugin.
pub struct WebCrawlIndexingConfig {
    pub document_cache_ttl_secs: u64,
    pub chunk_chars: u32,
    pub near_duplicate_hamming_distance: u32,
}

impl Default for WebCrawlIndexingConfig {
    fn default() -> Self {
        Self {
            document_cache_ttl_secs: 24 * 60 * 60,
            chunk_chars: 1800,
            near_duplicate_hamming_distance: 3,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
/// Search settings of the web plugin.
pub struct WebSearchConfig {
    pub default_limit: u32,
    pub max_limit: u32,
    /// Default candidate budget for each HTML engine, independent of the final limit.
    pub default_results_per_engine: u32,
    pub max_results_per_engine: u32,
    /// Default page budget for each HTML engine, including its first page.
    pub default_pages_per_engine: u32,
    pub max_pages_per_engine: u32,
    /// Overall active budget for an automatic one-page HTML search.
    #[schemars(range(min = 1, max = 120))]
    pub auto_timeout_secs: u64,
    /// Time to collect additional engines once enough distinct, filtered results are available.
    /// Zero waits for all engines within the overall budget.
    #[schemars(range(max = 30000))]
    pub auto_grace_ms: u64,
    pub provider: WebSearchBackend,
    /// Full API search endpoint. SearXNG requires an explicit endpoint.
    pub endpoint: Option<String>,
    /// Environment variable name only; credentials never belong in settings.
    pub api_key_env: Option<String>,
    /// Allow a configured SearXNG endpoint on a private network.
    pub allow_private_endpoint: bool,
}

impl Default for WebSearchConfig {
    fn default() -> Self {
        Self {
            default_limit: 5,
            max_limit: 20,
            default_results_per_engine: 10,
            max_results_per_engine: 50,
            default_pages_per_engine: 1,
            max_pages_per_engine: 5,
            auto_timeout_secs: 8,
            auto_grace_ms: 750,
            provider: WebSearchBackend::default(),
            endpoint: None,
            api_key_env: None,
            allow_private_endpoint: false,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
/// Store settings of the web plugin.
pub struct WebStoreConfig {
    pub retention: WebStoreRetentionConfig,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
/// Retention settings of the web plugin store.
pub struct WebStoreRetentionConfig {
    pub max_documents: u32,
    pub max_bytes: u64,
}

impl Default for WebStoreRetentionConfig {
    fn default() -> Self {
        Self {
            max_documents: 200,
            max_bytes: 100 * 1024 * 1024,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
/// Chrome settings for ephemeral page rendering.
pub struct WebRenderConfig {
    pub enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub executable_path: Option<String>,
    pub wait: WebRenderWaitConfig,
    /// Seconds of inactivity after which the managed browser process is shut
    /// down automatically. `0` disables idle auto-close.
    #[serde(default = "default_web_browser_idle_timeout_secs")]
    pub idle_timeout_secs: u64,
}

impl Default for WebRenderConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            executable_path: None,
            wait: WebRenderWaitConfig::default(),
            idle_timeout_secs: default_web_browser_idle_timeout_secs(),
        }
    }
}

impl WebRenderConfig {
    pub(super) fn chrome_options(&self) -> ChromeOptions {
        ChromeOptions::new(
            self.executable_path.as_deref(),
            self.wait.timeout_secs,
            self.idle_timeout_secs,
            ChromeSandbox::Automatic,
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
/// Readiness conditions for rendered fetches.
pub struct WebRenderWaitConfig {
    pub for_network_idle: bool,
    pub timeout_secs: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub for_selector: Option<String>,
    pub delay_ms: u64,
}

impl Default for WebRenderWaitConfig {
    fn default() -> Self {
        Self {
            for_network_idle: true,
            timeout_secs: 10,
            for_selector: None,
            delay_ms: 0,
        }
    }
}

fn default_web_fetch_enabled() -> bool {
    true
}

fn default_web_browser_idle_timeout_secs() -> u64 {
    300
}

pub(super) fn default_true() -> bool {
    true
}

pub(super) fn is_true(value: &bool) -> bool {
    *value
}

pub(super) fn web_settings_metadata() -> &'static [(&'static str, &'static str, &'static str)] {
    &[
        (
            "",
            "Web Plugin Config",
            "Fetch, crawl, search, embedded cache, and browser defaults for the agena.web plugin.",
        ),
        (
            "/fetch",
            "Fetch",
            "Controls direct page fetch operations, request throttling, and fetch cache behavior.",
        ),
        (
            "/network",
            "Network",
            "HTTP/SOCKS proxy selection, public-address validation and trusted local Fake-IP DNS routing.",
        ),
        (
            "/network/proxy",
            "HTTP / SOCKS Proxy",
            "Optional socks4:// or socks5:// proxy with local DNS, or an empty string for direct connections. When omitted, system proxy settings apply. NO_PROXY exceptions are honored. Routes that resolve DNS at the proxy are rejected because they cannot pin approved destination IPs.",
        ),
        (
            "/network/fake_ip_ranges",
            "Additional Fake-IP Ranges",
            "Common TUN Fake-IP pools (198.18.0.0/15, fc00::/18 and fdfe:dcba:9876::/64) work automatically. Add exact custom synthetic CIDRs here if needed. Accepts subnets of 198.18.0.0/15, fc00::/18 and IPv6 ULA /64 or narrower. Applies to public hostname DNS answers.",
        ),
        (
            "/fetch/extractor",
            "HTML Extractor",
            "Readability (local Rust default) or optional local Trafilatura via AGENA_EXTRACT_PYTHON. No remote extraction or automatic dependency installation.",
        ),
        (
            "/fetch/enabled",
            "Enabled",
            "Allows web.fetch and web.crawl to run. Disable this to turn off network page retrieval.",
        ),
        (
            "/fetch/request",
            "Request",
            "Default timing, timeout, and body-size limits for HTTP page fetches.",
        ),
        (
            "/fetch/request/delay_ms",
            "Delay (ms)",
            "Minimum delay between fetches to the same host.",
        ),
        (
            "/fetch/request/timeout_secs",
            "Timeout (sec)",
            "Maximum time allowed for one fetch request before it fails.",
        ),
        (
            "/fetch/request/max_body_bytes",
            "Max Body Bytes",
            "Largest response body accepted from a fetched page.",
        ),
        (
            "/fetch/request/respect_robots_txt",
            "Respect robots.txt",
            "Honors robots.txt restrictions during fetch and crawl operations.",
        ),
        (
            "/fetch/cache",
            "Cache",
            "Short-lived cache for fetched page content and metadata.",
        ),
        (
            "/fetch/cache/ttl_secs",
            "TTL (sec)",
            "How long cached fetch results stay valid.",
        ),
        (
            "/fetch/cache/capacity",
            "Capacity",
            "Maximum number of cached fetch results kept in memory.",
        ),
        (
            "/crawl",
            "Crawl",
            "Defaults, limits, and indexing behavior for site crawls.",
        ),
        (
            "/crawl/defaults",
            "Defaults",
            "Default crawl options used when callers omit them.",
        ),
        (
            "/crawl/defaults/concurrency",
            "Concurrent Pages",
            "Default simultaneous page reads per crawl, capped by the configured crawl limit.",
        ),
        (
            "/crawl/limits/concurrency",
            "Maximum Concurrent Pages",
            "Upper bound on crawl concurrency (default 16, maximum 32).",
        ),
        (
            "/crawl/defaults/max_pages",
            "Max Pages",
            "Default page limit for one crawl run.",
        ),
        (
            "/crawl/defaults/max_depth",
            "Max Depth",
            "Default traversal depth for one crawl run.",
        ),
        (
            "/crawl/defaults/same_host_only",
            "Same Host Only",
            "Keeps crawls on the original host unless the caller opts out.",
        ),
        (
            "/crawl/limits",
            "Limits",
            "Hard upper bounds enforced for crawl requests.",
        ),
        (
            "/crawl/limits/max_pages",
            "Max Pages Limit",
            "Largest page count any crawl request may ask for.",
        ),
        (
            "/crawl/limits/max_depth",
            "Max Depth Limit",
            "Largest traversal depth any crawl request may ask for.",
        ),
        (
            "/crawl/indexing",
            "Indexing",
            "Controls how crawled documents are cached and chunked before storage.",
        ),
        (
            "/crawl/indexing/document_cache_ttl_secs",
            "Document Cache TTL (sec)",
            "How long indexed crawl documents stay in the crawl document cache.",
        ),
        (
            "/crawl/indexing/chunk_chars",
            "Chunk Size (chars)",
            "Target character size for indexed text chunks.",
        ),
        (
            "/crawl/indexing/near_duplicate_hamming_distance",
            "Near-Duplicate Distance",
            "Similarity threshold used when suppressing near-duplicate crawl content.",
        ),
        (
            "/search",
            "Search",
            "Search backend, credentials and result limits.",
        ),
        (
            "/search/provider",
            "Search Provider",
            "Use the free HTML engines, a configured Brave/Tavily/Exa API, or SearXNG. API failures do not silently switch providers.",
        ),
        (
            "/search/endpoint",
            "Search API Endpoint",
            "Full search URL. Required for SearXNG; hosted providers use their official endpoint by default.",
        ),
        (
            "/search/api_key_env",
            "API Key Environment Variable",
            "Name of the server environment variable holding the credential, never the credential itself.",
        ),
        (
            "/search/allow_private_endpoint",
            "Allow Private SearXNG Endpoint",
            "Permit only the configured SearXNG search endpoint on a private network. Page fetching keeps its public-network policy.",
        ),
        (
            "/search/default_limit",
            "Default Output Limit",
            "Final result limit when max_results is omitted (default 5). Independent of HTML retrieval budgets.",
        ),
        (
            "/search/max_limit",
            "Max Output Limit",
            "Largest final result limit a caller may request (default 20, ceiling 50). Does not trigger extra HTML pages.",
        ),
        (
            "/search/default_results_per_engine",
            "Default Candidates Per Engine",
            "Distinct candidates to collect from each HTML engine before domain filtering (default 10). Independent of the final result limit.",
        ),
        (
            "/search/max_results_per_engine",
            "Max Candidates Per Engine",
            "Largest candidate budget callers may request for each HTML engine (default and ceiling 50).",
        ),
        (
            "/search/default_pages_per_engine",
            "Default Pages Per Engine",
            "Search result pages to fetch from each HTML engine, including its first page (default 1). Stops earlier at the candidate budget or a page with no new URLs.",
        ),
        (
            "/search/max_pages_per_engine",
            "Max Pages Per Engine",
            "Largest page budget callers may request for each HTML engine (default and ceiling 5). API providers do not use HTML budgets.",
        ),
        (
            "/search/auto_timeout_secs",
            "Automatic HTML Search Timeout (sec)",
            "Active time budget for automatic one-page HTML searches (default 8 seconds), capped by the fetch timeout.",
        ),
        (
            "/search/auto_grace_ms",
            "Extra Time for Search Sources (ms)",
            "Time to collect more HTML engines once enough distinct results pass the domain filters in automatic one-page mode (default 750 ms). Zero waits until all engines finish or the search times out.",
        ),
        (
            "/store",
            "Cache",
            "Retention defaults for the embedded crawl document cache.",
        ),
        (
            "/store/retention",
            "Retention",
            "Maximum document count and byte size retained in the local crawl cache.",
        ),
        (
            "/store/retention/max_documents",
            "Max Documents",
            "Maximum number of cached crawl documents retained locally.",
        ),
        (
            "/store/retention/max_bytes",
            "Max Bytes",
            "Maximum total byte size retained by the local crawl cache.",
        ),
        (
            "/browser",
            "Rendering",
            "Optional browser rendering support for JavaScript-heavy pages.",
        ),
        (
            "/browser/enabled",
            "Enabled",
            "Allows explicit and automatic rendering in fetch, crawl and HTML search. Rendering requires direct execution mode and uses a disposable Chromium context with popups, workers, WebSocket and WebRTC APIs restricted.",
        ),
        (
            "/browser/executable_path",
            "Executable Path",
            "Optional browser executable path. Leave unset to use the default browser resolution logic.",
        ),
        (
            "/browser/idle_timeout_secs",
            "Idle Timeout (sec)",
            "Seconds of inactivity before the managed browser process is closed automatically. 0 disables auto-close.",
        ),
        (
            "/browser/wait",
            "Wait",
            "Browser rendering wait strategy applied before capturing page content.",
        ),
        (
            "/browser/wait/for_network_idle",
            "Wait for Network Idle",
            "Waits for the page network to go idle before reading rendered content.",
        ),
        (
            "/browser/wait/timeout_secs",
            "Timeout (sec)",
            "Maximum browser wait time before rendered capture fails.",
        ),
        (
            "/browser/wait/for_selector",
            "Wait for Selector",
            "Optional CSS selector that must appear before rendered capture continues.",
        ),
        (
            "/browser/wait/delay_ms",
            "Extra Delay (ms)",
            "Additional delay after wait conditions succeed before capturing the page.",
        ),
    ]
}

pub(super) fn default_web_config() -> WebConfig {
    WebConfig {
        network: network_policy::WebNetworkConfig::default(),
        fetch: WebFetchConfig::default(),
        crawl: WebCrawlConfig::default(),
        search: WebSearchConfig::default(),
        store: WebStoreConfig::default(),
        browser: WebRenderConfig::default(),
    }
}

pub(super) fn parse_web_config(value: serde_json::Value) -> SdkResult<WebConfig> {
    let config = if value.is_null() {
        WebConfig::default()
    } else {
        serde_json::from_value(value).map_err(|error| PluginError::invalid_params_error(&error))?
    };
    validate_web_config(&config)?;
    Ok(config)
}

fn validate_web_config(web: &WebConfig) -> SdkResult<()> {
    network_policy::validate_config(&web.network)?;
    if let Some(proxy) = web
        .network
        .proxy
        .as_deref()
        .filter(|proxy| !proxy.is_empty())
        && !proxy.split_once("://").is_some_and(|(scheme, _)| {
            scheme.eq_ignore_ascii_case("socks4") || scheme.eq_ignore_ascii_case("socks5")
        })
    {
        return Err(PluginError::invalid_params(
            "network.proxy requires socks4:// or socks5:// with local DNS, or an empty string for a direct route",
        ));
    }
    if web.fetch.request.max_body_bytes > 32 * 1024 * 1024 || web.fetch.request.timeout_secs > 120 {
        return Err(PluginError::invalid_params(
            "fetch.request allows at most 32 MiB and 120 seconds",
        ));
    }
    if !(1..=agena_web::MAX_CRAWL_CONCURRENCY).contains(&web.crawl.limits.concurrency)
        || web.crawl.defaults.concurrency == 0
        || web.crawl.defaults.concurrency > web.crawl.limits.concurrency
    {
        return Err(PluginError::invalid_params(format!(
            "crawl concurrency requires 1 <= defaults.concurrency <= limits.concurrency <= {}",
            agena_web::MAX_CRAWL_CONCURRENCY
        )));
    }
    if web.crawl.limits.max_pages > 1000 || web.crawl.limits.max_depth > 16 {
        return Err(PluginError::invalid_params(
            "crawl limits allow at most 1000 pages and depth 16",
        ));
    }
    search_provider::validate_config(&web.search)?;
    for (label, value) in [
        ("crawl.defaults.max_pages", web.crawl.defaults.max_pages),
        ("crawl.limits.max_pages", web.crawl.limits.max_pages),
        ("crawl.limits.max_depth", web.crawl.limits.max_depth),
        ("crawl.indexing.chunk_chars", web.crawl.indexing.chunk_chars),
        (
            "crawl.indexing.near_duplicate_hamming_distance",
            web.crawl.indexing.near_duplicate_hamming_distance,
        ),
        ("search.default_limit", web.search.default_limit),
        ("search.max_limit", web.search.max_limit),
    ] {
        if value == 0 {
            return Err(PluginError::internal(format!(
                "web plugin config `{label}` must be greater than 0"
            )));
        }
    }
    for (label, value) in [
        ("fetch.request.delay_ms", web.fetch.request.delay_ms),
        ("fetch.request.timeout_secs", web.fetch.request.timeout_secs),
        (
            "fetch.request.max_body_bytes",
            web.fetch.request.max_body_bytes,
        ),
        ("browser.wait.timeout_secs", web.browser.wait.timeout_secs),
        (
            "crawl.indexing.document_cache_ttl_secs",
            web.crawl.indexing.document_cache_ttl_secs,
        ),
        ("fetch.cache.ttl_secs", web.fetch.cache.ttl_secs),
        ("fetch.cache.capacity", web.fetch.cache.capacity),
        ("store.retention.max_bytes", web.store.retention.max_bytes),
    ] {
        if value == 0 {
            return Err(PluginError::internal(format!(
                "web plugin config `{label}` must be greater than 0"
            )));
        }
    }
    if web.store.retention.max_documents == 0 {
        return Err(PluginError::internal(
            "web plugin config `store.retention.max_documents` must be greater than 0",
        ));
    }
    if web.crawl.defaults.max_pages > web.crawl.limits.max_pages {
        return Err(PluginError::internal(
            "web plugin config `crawl.defaults.max_pages` must be less than or equal to `crawl.limits.max_pages`",
        ));
    }
    if web.crawl.defaults.max_depth > web.crawl.limits.max_depth {
        return Err(PluginError::internal(
            "web plugin config `crawl.defaults.max_depth` must be less than or equal to `crawl.limits.max_depth`",
        ));
    }
    if web.search.default_limit > web.search.max_limit {
        return Err(PluginError::internal(
            "web plugin config `search.default_limit` must be less than or equal to `search.max_limit`",
        ));
    }
    web.browser.chrome_options().validate()?;
    if web
        .browser
        .wait
        .for_selector
        .as_deref()
        .is_some_and(|value| value.trim().is_empty())
    {
        return Err(PluginError::internal(
            "web plugin config `browser.wait.for_selector` must not be empty when set",
        ));
    }
    Ok(())
}
