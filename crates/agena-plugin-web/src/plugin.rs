mod config;
mod content;
mod crawl;
mod fetch_transport;
mod page_cache;
mod rendered_fetch;
mod search_aggregate;
mod search_output;
mod search_provider;
mod search_selection;
use config::*;
use crawl::{PluginPageFetcher, format_crawl_run};
use search_provider::WebSearchBackend;
use search_selection::WebSearchEngineSelection;
use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use agena_web::{
    BrowserRenderOptions, CrawlPageFetcher, CrawlRunOptions, CrawlRunReport, CrawlStore,
    CrawlStoreRetention, FetchedPage, WebFetchCoordinator, WebFetchCoordinatorConfig,
    WebFetchOptions, WebSearchCoordinator, WebSearchEngine, WebSearchOptions, WebSearchResponse,
    crawl_site, prepare_fetch_url,
};
use futures_util::StreamExt;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, mpsc};

use agena_plugin_browser::runtime::{ChromeOptions, ChromeRuntime, ChromeSandbox};
use agena_plugin_support::network_policy::{
    self, authorized_network_addresses, resolve_public_network_target,
};

use agena_plugin_host::PluginError;
use agena_plugin_host::sdk::host_api::HostClient;
use agena_plugin_host::sdk::{
    Result as SdkResult, ToolInvokeContext, ToolInvokeOutput, ToolStreamSink,
};

pub const WEB_PLUGIN_ID: &str = "agena.web";
const MAX_FETCH_BATCH: u32 = 16;
const DEFAULT_FETCH_BATCH_CONCURRENCY: u32 = 8;

fn web_storage_root(context: &ToolInvokeContext<'_>, project: &Path) -> PathBuf {
    if context.is_global() {
        agena_storage_layout::StorageLayout::current().session_assets_dir(context.session_id)
    } else {
        project.to_path_buf()
    }
}

pub struct WebPlugin {
    state: OnceLock<WebPluginState>,
    workspace_root: OnceLock<PathBuf>,
    renderer: ChromeRuntime,
    user_agent: String,
}

impl Default for WebPlugin {
    fn default() -> Self {
        Self::new()
    }
}

struct WebPluginState {
    config: WebConfig,
    fetch_coordinator: Arc<WebFetchCoordinator>,
    http_transport: Arc<fetch_transport::HttpTransport>,
    search_coordinator: WebSearchCoordinator,
    pages: page_cache::PageCache,
    host: Arc<dyn HostClient>,
}

impl WebPluginState {
    fn new(config: WebConfig, host: Arc<dyn HostClient>) -> Self {
        Self {
            fetch_coordinator: Arc::new(WebFetchCoordinator::new(WebFetchCoordinatorConfig {
                cache_ttl: Duration::ZERO,
                cache_capacity: 0,
                per_host_delay: Duration::from_millis(config.fetch.request.delay_ms),
            })),
            http_transport: Arc::default(),
            pages: page_cache::PageCache::new(&config.fetch.cache),
            search_coordinator: WebSearchCoordinator::new(Duration::from_millis(
                config.fetch.request.delay_ms,
            )),
            config,
            host,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, agena_plugin_sdk::ToolInput)]
#[input(
    trim("url", "prompt"),
    non_empty("url"),
    non_empty_if_present("prompt")
)]
#[serde(deny_unknown_fields)]
struct CrawlFetchInput {
    url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    prompt: Option<String>,
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    use_cache: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    /// Omit for HTTP first and one JavaScript-shell retry if browser.enabled; false forces HTTP, true forces an isolated browser.
    render_js: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    extractor: Option<agena_web::ExtractionBackend>,
    /// Initial Unicode-character preview. Default 8000, maximum 24000; use web.read for continuation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 24000))]
    max_chars: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, agena_plugin_sdk::ToolInput)]
#[input(trim("start_url"), non_empty("start_url"))]
#[serde(deny_unknown_fields)]
struct CrawlRunInput {
    start_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    max_pages: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    max_depth: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    same_host_only: Option<bool>,
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    use_cache: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    /// Omit for HTTP first and one JavaScript-shell retry if browser.enabled; false forces HTTP, true forces an isolated browser.
    render_js: Option<bool>,
    /// Concurrent page reads; default 4, maximum 32, capped by crawl.limits.concurrency.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = agena_web::MAX_CRAWL_CONCURRENCY))]
    concurrency: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, agena_plugin_sdk::ToolInput)]
#[serde(deny_unknown_fields)]
struct FetchManyInput {
    /// One to sixteen known HTTP(S) URLs; normalized duplicates are fetched once, in first-occurrence order.
    #[schemars(length(min = 1, max = MAX_FETCH_BATCH))]
    urls: Vec<String>,
    /// In-flight page reads, default 8, maximum 16. Per-host pacing still applies.
    #[serde(default)]
    #[schemars(range(min = 1, max = MAX_FETCH_BATCH))]
    concurrency: Option<u32>,
    /// Per-page Unicode-character preview, default 4000, maximum 8000. Continue each page with web.read.
    #[serde(default)]
    #[schemars(range(min = 1, max = 8000))]
    max_chars: Option<u32>,
    #[serde(default = "default_true")]
    use_cache: bool,
    /// Omit for HTTP first with conditional rendering when browser.enabled; false forces HTTP; true forces browser.
    #[serde(default)]
    render_js: Option<bool>,
    #[serde(default)]
    extractor: Option<agena_web::ExtractionBackend>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, agena_plugin_sdk::ToolInput)]
#[input(trim("page_id"), non_empty("page_id"))]
#[serde(deny_unknown_fields)]
struct ReadPageInput {
    /// Immutable snapshot handle returned by fetch, fetch_many, or query. Expires after 15 minutes or memory eviction.
    page_id: String,
    /// Unicode character offset from next_offset; default 0. No network refetch.
    #[serde(default)]
    offset: usize,
    /// Characters to return, default 8000, maximum 24000.
    #[serde(default)]
    #[schemars(range(min = 1, max = 24000))]
    max_chars: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, agena_plugin_sdk::ToolInput)]
#[input(trim("query"), non_empty("query"))]
#[serde(deny_unknown_fields)]
struct QueryCrawlInput {
    /// Search the local crawl index; does not search the public web or refresh stored pages.
    #[schemars(length(min = 1, max = 4096))]
    query: String,
    #[serde(default)]
    #[schemars(range(min = 1, max = 20))]
    max_results: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, agena_plugin_sdk::ToolInput)]
#[input(trim("query"), non_empty("query"))]
#[serde(deny_unknown_fields)]
struct CrawlWebSearchInput {
    #[schemars(length(max = 8192))]
    query: String,
    /// Maximum total results after domain filtering, URL deduplication and ranking.
    /// Default 5, capped by search.max_limit (default 20). Does not increase HTML retrieval budgets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 50))]
    max_results: Option<u32>,
    /// HTML only: distinct candidates to collect per engine before domain filtering.
    /// Default 10 (configurable); independent of max_results and capped by search.max_results_per_engine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 50))]
    max_results_per_engine: Option<u32>,
    /// HTML only: maximum pages per engine, including the first page; not a starting page or offset.
    /// Default 1 (configurable), capped by search.max_pages_per_engine. Stops early when the candidate
    /// budget is reached or a page has no new URLs. Increase both HTML budgets for deeper retrieval.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 5))]
    max_pages_per_engine: Option<u32>,
    /// Omit or use auto for the configured provider. HTML auto searches all eight engines concurrently.
    /// Use one name or a comma-separated list, e.g. "baidu,google", to query only those free HTML
    /// websites concurrently, overriding the configured API provider. Names: duckduckgo, bing, baidu,
    /// yandex, google, yahoo, brave, naver. Case and surrounding spaces are ignored; duplicates run
    /// once, in first-occurrence order. auto must stand alone; empty or unknown names are errors.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>", length(min = 1, max = 256))]
    engine: Option<WebSearchEngineSelection>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(length(max = 64))]
    allowed_domains: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(length(max = 64))]
    blocked_domains: Vec<String>,
}

#[agena_plugin_host::sdk::agena_plugin(
    namespace = "agena",
    name = "web",
    version = env!("CARGO_PKG_VERSION"),
    mcp_exposure = exposed,
    display_name = "Web",
    icon = agena_plugin_support::icons::web(),
    authors = ["canxin121"],
    help = "Search, fetch and index web pages. Fetch and extract content from JavaScript-heavy pages with optional rendering.",
    tags(agena_plugin_host::sdk::ToolTag::Network, agena_plugin_host::sdk::ToolTag::Fetch, agena_plugin_host::sdk::ToolTag::Discovery),
    summary = "Web search, fetch and crawl with a local index and optional page rendering.",
    translations(
        locale("zh-CN", summary = "搜索、抓取和索引网页，支持渲染依赖 JavaScript 的页面。", help = "搜索和抓取网页，将正文存入本地索引。可渲染依赖 JavaScript 的页面并提取内容。"),
        locale("zh-TW", summary = "本機網頁搜尋、擷取與爬取工具，內建爬取快取與去重，並可選擇使用瀏覽器呈現。"),
        locale("ja-JP", summary = "ローカルのWeb検索・取得・クロール機能です。クロール結果をキャッシュして重複を除去し、必要に応じてブラウザーで描画します。"),
        locale("ko-KR", summary = "로컬 웹 검색, 가져오기, 크롤링 도구입니다. 크롤링 캐시와 중복 제거 기능이 있으며 브라우저 렌더링을 선택할 수 있습니다."),
        locale("fr-FR", summary = "Recherche, récupération et exploration Web locales, avec cache intégré, déduplication et rendu par navigateur en option."),
        locale("de-DE", summary = "Lokale Websuche, Abruf und Crawling mit integriertem Crawling-Cache, Duplikaterkennung und optionalem Browser-Rendering."),
        locale("es-ES", summary = "Búsqueda, descarga y rastreo web local con caché integrada, eliminación de duplicados y renderizado opcional en navegador."),
        locale("hi-IN", summary = "स्थानीय वेब खोज, फ़ेच और क्रॉल टूल; इसमें क्रॉल कैश, डुप्लिकेट हटाना और वैकल्पिक ब्राउज़र रेंडरिंग है।"),
        locale("ar-SA", summary = "أدوات محلية للبحث في الويب وجلب الصفحات والزحف إليها، مع ذاكرة زحف مدمجة وإزالة للتكرار وخيار العرض عبر المتصفح."),
        locale("pt-BR", summary = "Busca, obtenção e rastreamento web locais, com cache integrado, remoção de duplicatas e renderização opcional no navegador.")
    ),
    settings = WebConfig,
    settings_default = default_web_config(),
    settings_metadata = web_settings_metadata(),
)]
impl WebPlugin {
    pub fn new() -> Self {
        Self {
            state: OnceLock::new(),
            workspace_root: OnceLock::new(),
            renderer: ChromeRuntime::default(),
            user_agent: "agena-web".to_owned(),
        }
    }

    #[hook(
        init,
        summary = "Initialize web tools",
        help = "Loads browser configuration and initializes the network-authorized web tools.",
        translations(
            locale(
                "zh-CN",
                summary = "初始化网页工具",
                help = "准备网页工具功能并连接所需的 Host 服务。"
            ),
            locale(
                "zh-TW",
                summary = "初始化網頁工具",
                help = "準備網頁工具功能並連接所需的 Host 服務。"
            ),
            locale(
                "fr-FR",
                summary = "Initialiser les outils web",
                help = "Prépare les outils web et connecte les services hôtes nécessaires."
            ),
            locale(
                "es-ES",
                summary = "Inicializar las herramientas web",
                help = "Prepara las herramientas web y conecta los servicios del host necesarios."
            ),
            locale(
                "pt-BR",
                summary = "Inicializar as ferramentas web",
                help = "Prepara as ferramentas web e conecta os serviços necessários do host."
            ),
            locale(
                "de-DE",
                summary = "Die Webwerkzeuge initialisieren",
                help = "Bereitet die Webwerkzeuge vor und verbindet die erforderlichen Host-Dienste."
            ),
            locale(
                "ja-JP",
                summary = "Web ツールを初期化",
                help = "必要なホストサービスに接続し、Web ツールを利用できるようにします。"
            ),
            locale(
                "ko-KR",
                summary = "웹 도구 초기화",
                help = "필요한 호스트 서비스에 연결하고 웹 도구 기능을 준비합니다."
            ),
            locale(
                "hi-IN",
                summary = "वेब टूल प्रारंभ करें",
                help = "“वेब टूल” के लिए ज़रूरी होस्ट सेवाओं से जुड़कर संबंधित कार्यक्षमता तैयार करता है।"
            ),
            locale(
                "ar-SA",
                summary = "تهيئة أدوات الويب",
                help = "يُعِدّ أدوات الويب ويربط خدمات المضيف اللازمة."
            )
        )
    )]
    async fn init(
        &self,
        ctx: agena_plugin_host::sdk::InitContext,
        host: Arc<dyn HostClient>,
    ) -> SdkResult<agena_plugin_host::sdk::InitOutcome> {
        self.state
            .set(WebPluginState::new(
                parse_web_config(ctx.settings)?,
                host.clone(),
            ))
            .map_err(|_| PluginError::internal("web plugin initialized more than once"))?;
        self.workspace_root.set(ctx.workspace_root).map_err(|_| {
            PluginError::internal("web plugin workspace root initialized more than once")
        })?;
        let mut manifest = agena_plugin_host::sdk::Plugin::manifest(self);
        agena_plugin_support::plugin_tool_docs::localize_builtin_tool_docs(&mut manifest);
        Ok(agena_plugin_host::sdk::InitOutcome::ack(manifest))
    }

    #[hook(
        shutdown,
        summary = "Close the web renderer",
        help = "Stop the Chrome process used by rendered fetches and searches.",
        translations(
            locale(
                "zh-CN",
                summary = "关闭网页渲染器",
                help = "停止网页抓取和搜索用于渲染的 Chrome 进程。"
            ),
            locale(
                "zh-TW",
                summary = "關閉網頁渲染器",
                help = "停止網頁擷取和搜尋用於渲染的 Chrome 程序。"
            ),
            locale(
                "fr-FR",
                summary = "Arrêter le moteur de rendu web",
                help = "Arrête le processus Chrome qui rend les pages récupérées et les résultats de recherche."
            ),
            locale(
                "es-ES",
                summary = "Detener el renderizador web",
                help = "Detiene el proceso de Chrome que renderiza las páginas recuperadas y las de búsqueda."
            ),
            locale(
                "pt-BR",
                summary = "Encerrar a renderização web",
                help = "Encerra o processo do Chrome usado para renderizar páginas coletadas e de pesquisa."
            ),
            locale(
                "de-DE",
                summary = "Web-Rendering beenden",
                help = "Beendet den Chrome-Prozess, der abgerufene Seiten und Suchergebnisse rendert."
            ),
            locale(
                "ja-JP",
                summary = "Web レンダラーを終了",
                help = "ページ取得や検索時のレンダリングに使用する Chrome プロセスを終了します。"
            ),
            locale(
                "ko-KR",
                summary = "웹 렌더러 종료",
                help = "페이지 수집과 검색의 렌더링에 사용하는 Chrome 프로세스를 종료합니다."
            ),
            locale(
                "hi-IN",
                summary = "वेब रेंडरर बंद करें",
                help = "पेज प्राप्ति और खोज में रेंडरिंग के लिए इस्तेमाल होने वाली Chrome प्रक्रिया बंद करता है।"
            ),
            locale(
                "ar-SA",
                summary = "إيقاف عارض صفحات الويب",
                help = "يوقف عملية Chrome التي تُستخدم لعرض الصفحات المسترجعة وصفحات البحث."
            )
        )
    )]
    async fn shutdown(&self) -> SdkResult<()> {
        self.renderer.shutdown().await
    }

    fn state(&self) -> SdkResult<&WebPluginState> {
        self.state
            .get()
            .ok_or_else(|| PluginError::internal("web plugin invoked before init"))
    }

    fn config(&self) -> SdkResult<&WebConfig> {
        Ok(&self.state()?.config)
    }

    fn workspace_root(&self) -> SdkResult<&Path> {
        self.workspace_root
            .get()
            .map(PathBuf::as_path)
            .ok_or_else(|| PluginError::internal("web plugin invoked before init"))
    }

    fn store(&self, context: &ToolInvokeContext<'_>) -> SdkResult<CrawlStore> {
        let project = if context.is_global() {
            Path::new("")
        } else {
            self.workspace_root()?
        };
        let legacy = CrawlStore::for_workspace(&web_storage_root(context, project));
        if context.is_global() {
            let root = agena_storage_layout::StorageLayout::current()
                .session_web_cache_dir(context.session_id);
            if root.is_dir() || !legacy.dir().is_dir() {
                return Ok(CrawlStore::at(&root));
            }
        }
        Ok(legacy)
    }

    fn web_fetch_options(&self) -> SdkResult<WebFetchOptions> {
        let config = self.config()?;
        let delay = (config.browser.wait.delay_ms > 0)
            .then(|| Duration::from_millis(config.browser.wait.delay_ms));
        Ok(WebFetchOptions {
            extractor: config.fetch.extractor,
            max_body_bytes: config.fetch.request.max_body_bytes as usize,
            timeout: Duration::from_secs(config.fetch.request.timeout_secs),
            user_agent: self.user_agent.clone(),
            respect_robots_txt: config.fetch.request.respect_robots_txt,
            browser: BrowserRenderOptions {
                wait_for_network_idle: config.browser.wait.for_network_idle,
                wait_for_selector: config.browser.wait.for_selector.clone(),
                wait_timeout: Duration::from_secs(config.browser.wait.timeout_secs),
                delay,
            },
        })
    }

    #[tool(
        summary = "Fetch one web page and inspect its actual content.",
        help = "Read actual page evidence after search. Markdown preserves main content, sibling articles, code, tables and resolved links. Returns content_status, extraction_strategy, final_url, warnings, page_id and next_offset. max_chars covers Markdown, focus excerpts and URLs together (default 8000, maximum 24000). Continue long pages with web.read. prompt selects excerpts from the full snapshot. Use fetch_many for independent known URLs. Omit render_js for HTTP first and one JavaScript-shell browser retry when browser.enabled; false forces HTTP, true requires browser.enabled and runs an isolated browser. One shared fetch deadline includes admission, HTTP, rendering and extraction. Blocked/empty/partial pages are not reusable cache entries. Read statuses before using the text as evidence.",
        tags(network, read_only),
        translations(
            locale("ar-SA", summary = "اجلب صفحة ويب واحدة وافحص محتواها الفعلي."),
            locale(
                "de-DE",
                summary = "Ruft eine Webseite ab und prüft ihren tatsächlichen Inhalt."
            ),
            locale(
                "es-ES",
                summary = "Obtiene una página web e inspecciona su contenido real."
            ),
            locale(
                "fr-FR",
                summary = "Récupère une page web et inspecte son contenu réel."
            ),
            locale("hi-IN", summary = "एक वेब पेज प्राप्त करके उसकी वास्तविक सामग्री देखता है।"),
            locale("ja-JP", summary = "ウェブページを1件取得し、実際の内容を確認します。"),
            locale("ko-KR", summary = "웹 페이지 하나를 가져와 실제 내용을 확인합니다."),
            locale(
                "pt-BR",
                summary = "Obtém uma página web e inspeciona seu conteúdo real."
            ),
            locale("zh-CN", summary = "获取一个网页并检查其实际内容。"),
            locale("zh-TW", summary = "取得一個網頁並檢查其實際內容。")
        )
    )]
    async fn invoke_fetch(&self, input: &CrawlFetchInput) -> SdkResult<ToolInvokeOutput> {
        let max_chars = content::bounded(input.max_chars, 8000, 24000, "max_chars")?;
        let url = prepare_fetch_url(input.url.as_str()).map_err(crawl_error_to_plugin)?;
        let page = self
            .fetch_selected(&url, input.use_cache, input.render_js, input.extractor)
            .await?;
        self.page_output(page, input.prompt.as_deref(), max_chars)
            .await
    }

    #[tool(
        summary = "Read several independent web pages concurrently.",
        help = "Fetch 1–16 known URLs concurrently (default concurrency 8, maximum 16), deduplicating normalized URLs in input order. Use after search to gather independent sources in one call. Each result includes its own status/error, content_status, bounded Markdown, page_id and next_offset for web.read. Failures do not discard other pages; partial also flags unreadable or truncated sources. Per-host pacing and global HTTP/browser limits still apply. Omit render_js for HTTP first and one conditional JavaScript-shell browser retry if enabled; true requires browser.enabled, false forces HTTP. No CAPTCHA bypass. max_chars is per page (default 4000, maximum 8000).",
        stream = invoke_fetch_many_stream,
        tags(network, read_only),
    translations(
        locale("ar-SA", summary = "اقرأ عدة صفحات ويب مستقلة في وقت واحد."),
        locale("de-DE", summary = "Liest mehrere unabhängige Webseiten gleichzeitig."),
        locale("es-ES", summary = "Lee varias páginas web independientes a la vez."),
        locale("fr-FR", summary = "Lit plusieurs pages web indépendantes en parallèle."),
        locale("hi-IN", summary = "कई स्वतंत्र वेब पेज एक साथ पढ़ता है।"),
        locale("ja-JP", summary = "複数の独立したウェブページを同時に読み取ります。"),
        locale("ko-KR", summary = "여러 독립 웹 페이지를 동시에 읽습니다."),
        locale("pt-BR", summary = "Lê várias páginas web independentes ao mesmo tempo."),
        locale("zh-CN", summary = "并发阅读多个独立网页。"),
        locale("zh-TW", summary = "同時讀取多個獨立網頁。")
)
)]
    async fn invoke_fetch_many(&self, input: &FetchManyInput) -> SdkResult<ToolInvokeOutput> {
        self.run_fetch_many(input, None).await
    }

    /// Streaming variant: report every URL as it settles, so a reader watches
    /// the pages arrive instead of waiting for the slowest one.
    async fn invoke_fetch_many_stream(
        &self,
        sink: ToolStreamSink,
        input: &FetchManyInput,
    ) -> SdkResult<ToolInvokeOutput> {
        self.run_fetch_many(input, Some(&sink)).await
    }

    async fn run_fetch_many(
        &self,
        input: &FetchManyInput,
        progress: Option<&ToolStreamSink>,
    ) -> SdkResult<ToolInvokeOutput> {
        let urls = content::unique_urls(&input.urls)?;
        let concurrency = content::bounded(
            input.concurrency,
            DEFAULT_FETCH_BATCH_CONCURRENCY,
            MAX_FETCH_BATCH,
            "concurrency",
        )?;
        let max_chars = content::bounded(input.max_chars, 4000, 8000, "max_chars")?;
        let total = urls.len();
        let done = std::sync::atomic::AtomicUsize::new(0);
        let done = &done;
        if let Some(sink) = progress {
            sink.text(format!(
                "Fetching {total} URL(s), concurrency {concurrency}\n"
            ))
            .await;
        }
        let results = content::batch(urls, concurrency, |raw| async move {
            let result = async {
                let url = prepare_fetch_url(&raw).map_err(crawl_error_to_plugin)?;
                let page = self.fetch_selected(&url, input.use_cache, input.render_js, input.extractor).await?;
                let usable = (200..300).contains(&page.status) && !page.truncated && page.content_status == agena_web::PageContentStatus::Readable;
                let output = self.page_output(page, None, max_chars).await?;
                Ok::<_, PluginError>((output, usable))
            }.await;
            if let Some(sink) = progress {
                let position = done.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                let state = if result.is_ok() { "ok" } else { "failed" };
                sink.text(format!("[{position}/{total}] {state} {raw}\n")).await;
            }
            match result {
                Ok((output, usable)) => (serde_json::json!({"url":raw,"ok":true,"usable":usable,"page":output.payload}), output.output_text, usable, None),
                Err(error) => {
                    tracing::warn!(url = %raw, diagnostic = %error.diagnostic_message(), "batch page failed");
                    let message = &error.failure.user.fallback;
                    (serde_json::json!({"url":raw,"ok":false,"usable":false,"error_kind":error.kind,"error":message,"failure_id":error.failure.id}), format!("URL: {raw}\n{message}"), false, Some(error))
                }
            }
        }).await;
        let mut results = results;
        if results.iter().all(|entry| entry.3.is_some())
            && let Some(error) = results.iter_mut().find_map(|entry| {
                entry.3.as_ref().filter(|error| {
                    matches!(
                        error.kind,
                        agena_plugin_host::sdk::PluginErrorKind::PolicyDenied
                            | agena_plugin_host::sdk::PluginErrorKind::UserDeclined
                    )
                })?;
                entry.3.take()
            })
        {
            return Err(error);
        }
        let usable = results.iter().filter(|entry| entry.2).count();
        let text = results
            .iter()
            .map(|entry| entry.1.as_str())
            .collect::<Vec<_>>()
            .join("\n\n---\n\n");
        let payload = serde_json::json!({"input_count":input.urls.len(),"unique_url_count":results.len(),"concurrency":concurrency,"usable_count":usable,"partial":usable < results.len(),"results":results.into_iter().map(|entry| entry.0).collect::<Vec<_>>()});
        Ok(ToolInvokeOutput::from_parts(
            "web fetch_many",
            format!("{usable} readable page(s)"),
            text,
            Some(payload),
            BTreeMap::new(),
            Vec::new(),
        ))
    }

    #[tool(
        summary = "Continue reading an immutable fetched-page snapshot.",
        help = "Use page_id and next_offset returned by fetch, fetch_many or query. Returns a contiguous slice of the same extracted Markdown without refetching; offset counts Unicode characters, not bytes. max_chars defaults to 8000, maximum 24000. next_offset=null means the end of available extracted text, not necessarily a complete source: inspect truncated and content_status. Snapshots expire after 15 minutes and share a 32 MiB memory budget; if evicted, fetch the URL or query the crawl index again. Revalidates requested and final URL permissions.",
        tags(network, read_only),
        translations(
            locale("ar-SA", summary = "تابع قراءة لقطة ثابتة لصفحة تم جلبها."),
            locale(
                "de-DE",
                summary = "Liest einen unveränderlichen Schnappschuss einer abgerufenen Seite weiter."
            ),
            locale(
                "es-ES",
                summary = "Continúa leyendo una instantánea inmutable de una página obtenida."
            ),
            locale(
                "fr-FR",
                summary = "Poursuit la lecture d’un instantané immuable d’une page récupérée."
            ),
            locale("hi-IN", summary = "प्राप्त पेज के अपरिवर्तनीय स्नैपशॉट को पढ़ना जारी रखता है।"),
            locale(
                "ja-JP",
                summary = "取得済みページの不変スナップショットの読み取りを続けます。"
            ),
            locale("ko-KR", summary = "가져온 페이지의 변경 불가 스냅샷을 계속 읽습니다."),
            locale(
                "pt-BR",
                summary = "Continua a leitura de um instantâneo imutável de uma página obtida."
            ),
            locale("zh-CN", summary = "继续阅读已获取页面的不可变快照。"),
            locale("zh-TW", summary = "繼續閱讀已取得頁面的不可變快照。")
        )
    )]
    async fn invoke_read(&self, input: &ReadPageInput) -> SdkResult<ToolInvokeOutput> {
        let max_chars = content::bounded(input.max_chars, 8000, 24000, "max_chars")?;
        let page = self.state()?.pages.snapshot(&input.page_id).await?;
        self.authorize_page(&page).await?;
        self.slice_output(&input.page_id, &page, input.offset, max_chars, None)
    }

    #[tool(
        summary = "Find evidence in locally crawled pages and obtain readable snapshots.",
        help = "Search the index populated by web.crawl, without new network requests. max_results defaults to 5, maximum 20. Hits include source URL, stored fetch time, chunk preview, page_id, and read_offset for web.read. Stored content may be stale; refetch its URL when freshness matters. Permissions are revalidated before exposing each hit; denied hits are omitted and counted. This searches stored documents only; use web.search to discover public pages.",
        tags(network, read_only),
        translations(
            locale(
                "ar-SA",
                summary = "ابحث عن الأدلة في الصفحات المزحوفة محليًا واحصل على لقطات قابلة للقراءة."
            ),
            locale(
                "de-DE",
                summary = "Findet Belege in lokal gecrawlten Seiten und liefert lesbare Schnappschüsse."
            ),
            locale(
                "es-ES",
                summary = "Busca pruebas en páginas rastreadas localmente y obtiene instantáneas legibles."
            ),
            locale(
                "fr-FR",
                summary = "Trouve des preuves dans les pages explorées localement et fournit des instantanés lisibles."
            ),
            locale(
                "hi-IN",
                summary = "स्थानीय रूप से क्रॉल किए गए पेजों में साक्ष्य खोजता है और पठनीय स्नैपशॉट देता है।"
            ),
            locale(
                "ja-JP",
                summary = "ローカルでクロール済みのページから根拠を探し、読めるスナップショットを返します。"
            ),
            locale(
                "ko-KR",
                summary = "로컬에서 크롤링한 페이지에서 근거를 찾아 읽을 수 있는 스냅샷을 제공합니다."
            ),
            locale(
                "pt-BR",
                summary = "Encontra evidências em páginas rastreadas localmente e fornece instantâneos legíveis."
            ),
            locale("zh-CN", summary = "在本地已抓取的页面中查找证据并获取可读快照。"),
            locale("zh-TW", summary = "在本機已檢索的頁面中尋找證據並取得可讀快照。")
        )
    )]
    async fn invoke_query(
        &self,
        context: &ToolInvokeContext<'_>,
        input: &QueryCrawlInput,
    ) -> SdkResult<ToolInvokeOutput> {
        self.query_crawl(context, input).await
    }

    #[tool(
        summary = "Crawl a site and cache indexed pages locally.",
        help = "Traverse links breadth first with bounded concurrency (default 4, maximum 32, capped by crawl.limits.concurrency). max_pages counts attempts and cache hits, including failures. same_host_only defaults true. Per-host pacing, robots, depth and URL-discovery budgets still apply. Omit render_js for HTTP first with conditional rendering when enabled; true requires browser.enabled and false forces HTTP. Report includes per-URL page_errors and effective concurrency. Only complete, readable 2xx documents enter storage. Use web.query to locate evidence in the resulting local index and web.read to read it.",
        stream = invoke_crawl_stream,
        tags(network, discovery, mutate),
    translations(
        locale("ar-SA", summary = "ازحف موقعًا واخزّن الصفحات المفهرسة محليًا."),
        locale("de-DE", summary = "Crawlt eine Website und speichert indizierte Seiten lokal zwischen."),
        locale("es-ES", summary = "Rastrea un sitio y almacena en caché local las páginas indexadas."),
        locale("fr-FR", summary = "Explore un site et met en cache local les pages indexées."),
        locale("hi-IN", summary = "किसी साइट को क्रॉल करता है और अनुक्रमित पेज स्थानीय रूप से कैश करता है।"),
        locale("ja-JP", summary = "サイトをクロールし、索引付けしたページをローカルにキャッシュします。"),
        locale("ko-KR", summary = "사이트를 크롤링하고 색인된 페이지를 로컬에 캐시합니다."),
        locale("pt-BR", summary = "Rastreia um site e armazena em cache local as páginas indexadas."),
        locale("zh-CN", summary = "抓取站点并在本地缓存已索引页面。"),
        locale("zh-TW", summary = "檢索網站並在本機快取已索引頁面。")
)
)]
    async fn invoke_crawl(
        &self,
        context: &ToolInvokeContext<'_>,
        input: &CrawlRunInput,
    ) -> SdkResult<ToolInvokeOutput> {
        self.run_crawl(context, input, None).await
    }

    /// Streaming variant: a crawl runs for a while, so report where it starts
    /// before the final report arrives.
    async fn invoke_crawl_stream(
        &self,
        sink: ToolStreamSink,
        context: &ToolInvokeContext<'_>,
        input: &CrawlRunInput,
    ) -> SdkResult<ToolInvokeOutput> {
        self.run_crawl(context, input, Some(&sink)).await
    }

    async fn run_crawl(
        &self,
        context: &ToolInvokeContext<'_>,
        input: &CrawlRunInput,
        progress: Option<&ToolStreamSink>,
    ) -> SdkResult<ToolInvokeOutput> {
        if let Some(sink) = progress {
            sink.text(format!("Crawling {}\n", input.start_url)).await;
        }
        let start_url =
            prepare_fetch_url(input.start_url.as_str()).map_err(crawl_error_to_plugin)?;
        let store = self.store(context)?;
        let config = self.config()?;
        if input.render_js == Some(true) && !config.browser.enabled {
            return Err(PluginError::configuration_required(
                "web.crawl",
                "Enable browser.enabled to use render_js: true.",
            ));
        }
        let options = CrawlRunOptions {
            extraction_backend: config.fetch.extractor,
            concurrency: content::bounded(
                input.concurrency,
                config.crawl.defaults.concurrency,
                agena_web::MAX_CRAWL_CONCURRENCY,
                "concurrency",
            )?
            .min(config.crawl.limits.concurrency as usize),
            max_pages: clamp_limit(
                input.max_pages,
                config.crawl.defaults.max_pages as usize,
                config.crawl.limits.max_pages as usize,
            ),
            max_depth: input
                .max_depth
                .unwrap_or(config.crawl.defaults.max_depth)
                .clamp(0, config.crawl.limits.max_depth),
            same_host_only: input
                .same_host_only
                .unwrap_or(config.crawl.defaults.same_host_only),
            use_cache: input.use_cache,
            render_js: input.render_js == Some(true),
            allow_rendered_cache: input.render_js.is_none() && config.browser.enabled,
            document_cache_ttl: Duration::from_secs(config.crawl.indexing.document_cache_ttl_secs),
            max_chunk_chars: config.crawl.indexing.chunk_chars as usize,
            near_duplicate_hamming_distance: config.crawl.indexing.near_duplicate_hamming_distance,
            store_retention: Some(CrawlStoreRetention {
                max_documents: config.store.retention.max_documents as usize,
                max_total_bytes: config.store.retention.max_bytes,
            }),
        };
        let fetcher = PluginPageFetcher {
            plugin: self,
            render_js: input.render_js,
        };
        let report = crawl_site(&start_url, &store, &options, &fetcher)
            .await
            .map_err(crawl_error_to_plugin)?;
        if report.pruned_document_count != 0 {
            crawl::prune_offsets(&store).await;
        }
        let text = format_crawl_run(&report);
        let summary = format!(
            "{} indexed · {} cached · {} failures",
            report.stored_count, report.cached_count, report.failure_count
        );
        let payload =
            serde_json::to_value(report).map_err(|err| PluginError::internal_error(&err))?;
        Ok(ToolInvokeOutput::from_parts(
            format!("web crawl {}", start_url),
            summary,
            text,
            Some(payload),
            std::collections::BTreeMap::new(),
            Vec::new(),
        ))
    }

    #[tool(
        summary = "Find candidate public-web pages to fetch.",
        help = "Discover candidate pages; fetch 1-3 relevant URLs for factual answers. Omit engine or use auto for the configured provider (HTML, Brave, Tavily, Exa or SearXNG). HTML auto starts with DuckDuckGo, Bing and Baidu, then opens additional sources when the first sources are slow or return too few matches. Auto deduplicates URLs and combines rankings. Set engine to one name or a comma-separated list such as baidu,google to search only those HTML websites, overriding API settings. Case and surrounding spaces are ignored; duplicates run once in first-occurrence order. auto must stand alone; empty and unknown names are errors. max_results caps the final total; max_results_per_engine and max_pages_per_engine independently cap each selected HTML source (defaults: 10 candidates, 1 page including the first). Increase both source budgets for deeper retrieval; filtering or a larger final limit never triggers extra pages. No global offset or continuation cursor. Effective limits appear in the HTML response. Each result's engines lists contributing engines. The source field identifies the publisher. Multi-engine HTML searches preserve successful sources with partial and engine_errors; all selected engines failing is an error. A single engine's failure is returned directly. Inspect engine_reports for per-source result counts, page counts, cache hits and structured issues. Automatic one-page HTML searches have an 8-second active budget and wait 750 ms for extra engines after reaching max_results with distinct, domain-matching URLs. Unused sources appear as skipped in engine_reports. Both timings are configurable. Explicit engine selections and multi-page searches wait within the configured fetch timeout. Request starts are paced per engine. Up to four requests to the same engine can overlap, and successful identical queries are reused for two minutes. Rate limits honor Retry-After and verification failures enter cooldown: respect retry_after_secs, use other working sources and avoid bursts of overlapping queries. Verification and unknown pages are failures, not empty results. A confirmed JavaScript shell gets one browser attempt per page when browser.enabled and the current tool session supports rendering. Later-page failures preserve earlier results with partial diagnostics. Browser rendering does not solve human verification or consent. API providers return at most 20 results without switching providers and reject HTML-only budget arguments. Domain filters accept bare hostnames; exclusions win. Snippets are previews, not fetched-page evidence.",
        tags(network, discovery, read_only),
        translations(
            locale("ar-SA", summary = "اعثر على صفحات ويب عامة مرشحة لجلبها."),
            locale(
                "de-DE",
                summary = "Findet Kandidatenseiten im offenen Web zum Abrufen."
            ),
            locale(
                "es-ES",
                summary = "Encuentra páginas web públicas candidatas para obtener."
            ),
            locale(
                "fr-FR",
                summary = "Trouve des pages web publiques candidates à récupérer."
            ),
            locale("hi-IN", summary = "प्राप्त करने योग्य सार्वजनिक वेब पेजों के उम्मीदवार ढूँढता है।"),
            locale("ja-JP", summary = "取得候補となる公開ウェブページを探します。"),
            locale("ko-KR", summary = "가져올 공개 웹 페이지 후보를 찾습니다."),
            locale(
                "pt-BR",
                summary = "Encontra páginas web públicas candidatas para obter."
            ),
            locale("zh-CN", summary = "查找可获取的候选公开网页。"),
            locale("zh-TW", summary = "尋找可取得的候選公開網頁。")
        )
    )]
    async fn invoke_search(&self, input: &CrawlWebSearchInput) -> SdkResult<ToolInvokeOutput> {
        search_provider::validate_input(input)?;
        let query = input.query.as_str();
        let config = self.config()?;
        let limits = search_aggregate::HtmlSearchLimits::from_input(input, &config.search);
        if input
            .engine
            .as_ref()
            .is_none_or(WebSearchEngineSelection::is_auto)
            && config.search.provider != WebSearchBackend::Html
        {
            if input.max_results_per_engine.is_some() || input.max_pages_per_engine.is_some() {
                return Err(PluginError::invalid_params(
                    "max_results_per_engine and max_pages_per_engine require HTML search; select an explicit engine or configure search.provider=html",
                ));
            }
            return self.search_with_provider(input, limits.max_results).await;
        }
        let fast_auto = limits.max_pages_per_engine == 1
            && input
                .engine
                .as_ref()
                .is_none_or(WebSearchEngineSelection::is_auto);
        let timeout = if fast_auto {
            config
                .search
                .auto_timeout_secs
                .min(config.fetch.request.timeout_secs)
        } else {
            config.fetch.request.timeout_secs
        };
        let timeout = Duration::from_secs(timeout);
        let grace = (fast_auto && config.search.auto_grace_ms > 0)
            .then(|| Duration::from_millis(config.search.auto_grace_ms));
        search_aggregate::search(
            input,
            limits,
            timeout,
            grace,
            |engine, source_limit, max_pages, remaining| {
                Box::pin(self.search_with_engine(query, source_limit, max_pages, engine, remaining))
            },
        )
        .await?
        .into_tool_output()
    }

    async fn search_with_engine(
        &self,
        query: &str,
        limit: usize,
        max_pages: usize,
        engine: WebSearchEngine,
        timeout: Duration,
    ) -> SdkResult<WebSearchResponse> {
        // Let a later page return already collected results before the aggregate ends.
        let deadline = agena_plugin_host::sdk::permission_wait::Deadline::new(
            timeout.saturating_sub(Duration::from_millis(50)),
        );
        let engine_url = url::Url::parse(engine.permission_url())
            .map_err(|err| PluginError::internal_error(&err))?;
        let state = self.state()?;
        state
            .host
            .require_pinned_http_permission(engine_url.to_string())
            .await?;
        let route =
            resolve_public_http_route(&engine_url, &state.config.network, state.host.as_ref())
                .await?;
        let config = &state.config;
        let options = WebSearchOptions {
            engine,
            route: Some(route),
            limit,
            max_pages,
            timeout: deadline.remaining(),
            user_agent: self.user_agent.clone(),
        };
        state
            .search_coordinator
            .search_with_renderer(
                query,
                &options,
                config.browser.enabled && rendered_fetch::runtime_available(),
                |url, remaining| {
                    Box::pin(async move {
                        rendered_fetch::search_source(self, &url, remaining)
                            .await
                            .map(Some)
                            .map_err(plugin_error_to_crawl)
                    })
                },
            )
            .await
            .map_err(search_error_to_plugin)
    }
}

async fn resolve_public_http_route(
    url: &url::Url,
    network: &network_policy::WebNetworkConfig,
    host: &dyn HostClient,
) -> SdkResult<agena_web::WebHttpRoute> {
    let route = agena_web::WebHttpRoute::for_url(url, network.proxy.as_deref())
        .map_err(crawl_error_to_plugin)?;
    if route.remote_dns() {
        return Err(PluginError::from_kind(
            agena_plugin_host::sdk::PluginErrorKind::PolicyDenied,
            "the web proxy uses remote DNS, so approved destination IPs cannot be pinned; configure a direct route or a SOCKS proxy with local DNS",
        ));
    }
    let addresses = resolve_public_network_target(url, network).await?;
    let addresses = authorized_network_addresses(url, addresses, host, false).await?;
    agena_plugin_support::sandbox_operations::http_route(host, url, route.with_addresses(addresses))
        .await
}

fn ensure_search_available(successes: usize, failures: &[String]) -> SdkResult<()> {
    if successes == 0 && !failures.is_empty() {
        let mut error = PluginError::internal(format!(
            "all search engines failed; this is not an empty search result: {}",
            failures.join("; ")
        ));
        error.failure.recovery = agena_failure::RecoveryDirective::ChooseAlternative;
        error.failure.retry = agena_failure::RetryDirective::UseAlternative;
        return Err(error);
    }
    Ok(())
}

fn plugin_error_to_crawl(error: PluginError) -> agena_web::CrawlError {
    use agena_plugin_host::sdk::PluginErrorKind;
    match error.kind {
        PluginErrorKind::PolicyDenied | PluginErrorKind::UserDeclined => {
            agena_web::CrawlError::AccessRejected(Box::new(error))
        }
        PluginErrorKind::Timeout => {
            agena_web::CrawlError::Io(std::io::Error::new(std::io::ErrorKind::TimedOut, error))
        }
        _ => agena_web::CrawlError::InvalidInput(error.diagnostic_message().to_owned()),
    }
}

fn crawl_error_to_plugin(err: agena_web::CrawlError) -> PluginError {
    match err {
        agena_web::CrawlError::AccessRejected(source) => match source.downcast::<PluginError>() {
            Ok(error) => *error,
            Err(error) => PluginError::internal(error.to_string()),
        },
        agena_web::CrawlError::Io(error) if error.kind() == std::io::ErrorKind::TimedOut => error
            .get_ref()
            .and_then(|error| error.downcast_ref::<PluginError>())
            .cloned()
            .unwrap_or_else(content::fetch_timeout),
        agena_web::CrawlError::Http(error) if error.is_timeout() => content::fetch_timeout(),
        agena_web::CrawlError::InvalidInput(ref message)
            if message.starts_with("HTML extraction timed out") =>
        {
            content::fetch_timeout()
        }
        _ => PluginError::internal_error(&err),
    }
}

fn search_error_to_plugin(err: agena_web::CrawlError) -> PluginError {
    if matches!(err, agena_web::CrawlError::AccessRejected(_)) {
        return crawl_error_to_plugin(err);
    }
    if let agena_web::CrawlError::SearchUnavailable { issue, .. } = &err {
        let mut error = if issue.kind == agena_web::SearchIssueKind::Timeout {
            PluginError::timeout_with_public_detail(
                err.to_string(),
                "The search source exceeded its time budget.",
            )
        } else {
            PluginError::internal_error(&err)
        };
        error.diagnostic.data = Some(serde_json::json!({"search_issue": issue}));
        error.failure.recovery = agena_failure::RecoveryDirective::ChooseAlternative;
        error.failure.retry = agena_failure::RetryDirective::UseAlternative;
        return error;
    }
    crawl_error_to_plugin(err)
}

fn clamp_limit(limit: Option<u32>, default_limit: usize, max_limit: usize) -> usize {
    limit
        .unwrap_or(default_limit as u32)
        .clamp(1, max_limit as u32) as usize
}

fn domain_allowed(url: &str, allow: &[String], block: &[String]) -> bool {
    agena_web::search_domain_allowed(url, allow, block)
}

#[cfg(test)]
mod permission_tests;
#[cfg(test)]
mod sandbox_network_tests;
