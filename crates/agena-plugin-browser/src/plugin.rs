mod browser_tools;
mod downloads;
mod managed_preview;
mod screenshots;
mod sessions;
mod uploads;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use agena_domain::{BackgroundActivity, BackgroundActivityKind, BackgroundActivityStatus};
use agena_plugin_host::sdk::attachment::{AttachmentItem, AttachmentKind, AttachmentSource};
use agena_plugin_host::sdk::{
    Result as SdkResult, ToolInvokeContext, ToolInvokeOutput, async_trait,
    browser::BrowserController, permission_wait::Deadline,
};
use agena_plugin_host::{
    PluginError,
    sdk::host_api::{self, HostClient},
};
use agena_web::{managed_preview::ManagedPreviewTarget, prepare_fetch_url};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, mpsc};

use super::driver::BrowserDriver;
use super::runtime::{ChromeOptions, ChromeRuntime, ChromeSandbox};
use agena_plugin_support::network_policy;
use browser_tools::{
    BrowserContentInput, BrowserDiagnosticsInput, BrowserEvaluateInput, BrowserInspectInput,
};
use sessions::{
    BrowserActionInput, BrowserSessions, BrowserSnapshotInput, default_return_snapshot,
};
use uploads::BrowserUploadInput;

pub const BROWSER_PLUGIN_ID: &str = "agena.browser";

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum BrowserNetworkAction {
    Allow,
    Deny,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum BrowserNetworkProtocol {
    #[default]
    Any,
    Tcp,
    Udp,
    Icmp,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct BrowserNetworkRuleConfig {
    /// Destination IP address, CIDR block (e.g. 10.0.0.0/8), or '*' for any destination.
    to: String,
    /// Transport protocol. Defaults to 'any'.
    #[serde(default)]
    protocol: BrowserNetworkProtocol,
    /// Optional port numbers or ranges (e.g. "443", "8000-8080"). Omit to match all ports.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ports: Option<Vec<String>>,
    /// Optional excluded subnet CIDRs within `to`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    except: Option<Vec<String>>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
struct BrowserNetworkConfig {
    /// Default outbound (egress) action when no allow/deny rule matches.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    default: Option<BrowserNetworkAction>,
    /// Default inbound (ingress) action.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    inbound: Option<BrowserNetworkAction>,
    /// Whether connections to host loopback (127.0.0.1 / ::1) are allowed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    host_loopback: Option<BrowserNetworkAction>,
    /// Outbound destinations explicitly allowed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    allow: Option<Vec<BrowserNetworkRuleConfig>>,
    /// Outbound destinations explicitly denied (takes precedence over allow).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    deny: Option<Vec<BrowserNetworkRuleConfig>>,
}

impl BrowserNetworkConfig {
    fn is_empty(&self) -> bool {
        self.default.is_none()
            && self.inbound.is_none()
            && self.host_loopback.is_none()
            && self.allow.is_none()
            && self.deny.is_none()
    }

    fn to_domain(&self) -> SdkResult<agena_domain::NetworkPermissionConfig> {
        let mut doc = serde_json::Map::new();
        doc.insert("version".to_string(), serde_json::json!(2));
        if let Some(default) = self.default {
            doc.insert(
                "default".to_string(),
                serde_json::to_value(default).map_err(|e| PluginError::invalid_params_error(&e))?,
            );
        }
        if let Some(inbound) = self.inbound {
            doc.insert(
                "inbound".to_string(),
                serde_json::to_value(inbound).map_err(|e| PluginError::invalid_params_error(&e))?,
            );
        }
        if let Some(host_loopback) = self.host_loopback {
            doc.insert(
                "hostLoopback".to_string(),
                serde_json::to_value(host_loopback)
                    .map_err(|e| PluginError::invalid_params_error(&e))?,
            );
        }
        let encode_rules = |rules: &[BrowserNetworkRuleConfig]| -> SdkResult<serde_json::Value> {
            let mut out = Vec::with_capacity(rules.len());
            for rule in rules {
                let mut item = serde_json::Map::new();
                item.insert(
                    "to".to_string(),
                    serde_json::Value::String(rule.to.trim().to_string()),
                );
                if rule.protocol != BrowserNetworkProtocol::Any {
                    item.insert(
                        "protocol".to_string(),
                        serde_json::to_value(rule.protocol)
                            .map_err(|e| PluginError::invalid_params_error(&e))?,
                    );
                }
                if let Some(except) = &rule.except {
                    let cleaned: Vec<String> = except
                        .iter()
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .collect();
                    if !cleaned.is_empty() {
                        item.insert("except".to_string(), serde_json::json!(cleaned));
                    }
                }
                if let Some(ports) = &rule.ports {
                    let encoded: Vec<serde_json::Value> = ports
                        .iter()
                        .map(|s| s.trim())
                        .filter(|s| !s.is_empty())
                        .map(|s| {
                            if let Ok(port) = s.parse::<u16>() {
                                serde_json::Value::from(port)
                            } else {
                                serde_json::Value::String(s.to_string())
                            }
                        })
                        .collect();
                    if !encoded.is_empty() {
                        item.insert("ports".to_string(), serde_json::Value::Array(encoded));
                    }
                }
                out.push(serde_json::Value::Object(item));
            }
            Ok(serde_json::Value::Array(out))
        };
        if let Some(allow) = &self.allow {
            doc.insert("allow".to_string(), encode_rules(allow)?);
        }
        if let Some(deny) = &self.deny {
            doc.insert("deny".to_string(), encode_rules(deny)?);
        }
        let parsed: agena_domain::NetworkPermissionConfig =
            serde_json::from_value(serde_json::Value::Object(doc))
                .map_err(|error| PluginError::invalid_params_error(&error))?;
        parsed.validate().map_err(PluginError::invalid_params)?;
        Ok(parsed)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
struct BrowserConfig {
    /// Executable path for Chrome or Chromium. Auto-detect when omitted.
    #[serde(skip_serializing_if = "Option::is_none")]
    executable_path: Option<String>,
    /// Maximum time to wait for Chrome to start.
    #[schemars(range(min = 1, max = 120))]
    startup_timeout_secs: u64,
    /// Inactivity before Chrome closes. Zero disables idle shutdown.
    idle_timeout_secs: u64,
    /// Include page messages in console diagnostics.
    capture_console_text: bool,
    /// Additional synthetic DNS ranges owned by the local TUN proxy.
    fake_ip_ranges: Vec<String>,
    /// Isolate Chrome inside Agena's native MXC process & network sandbox on supported Linux hosts.
    mxc_sandbox: bool,
    /// Optional network policy override for global browser contexts. Inherits the
    /// instance global network policy when omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    network: Option<BrowserNetworkConfig>,
}

impl Default for BrowserConfig {
    fn default() -> Self {
        Self {
            executable_path: None,
            startup_timeout_secs: 10,
            idle_timeout_secs: 300,
            capture_console_text: false,
            fake_ip_ranges: Vec::new(),
            mxc_sandbox: true,
            network: None,
        }
    }
}

impl BrowserConfig {
    fn chrome_options(&self) -> ChromeOptions {
        ChromeOptions::new(
            self.executable_path.as_deref(),
            self.startup_timeout_secs,
            self.idle_timeout_secs,
            ChromeSandbox::Required,
        )
        .with_mxc_sandbox(self.mxc_sandbox)
    }

    fn parse(value: serde_json::Value) -> SdkResult<Self> {
        let config: Self = if value.is_null() {
            Self::default()
        } else {
            serde_json::from_value(value)
                .map_err(|error| PluginError::invalid_params_error(&error))?
        };
        config.chrome_options().validate()?;
        network_policy::validate_fake_ip_ranges(&config.fake_ip_ranges)?;
        let _ = config.network_policy()?;
        Ok(config)
    }

    fn network_policy(&self) -> SdkResult<Option<agena_domain::NetworkPermissionConfig>> {
        match &self.network {
            Some(network) if !network.is_empty() => Ok(Some(network.to_domain()?)),
            _ => Ok(None),
        }
    }
}

fn browser_settings_metadata() -> &'static [(&'static str, &'static str, &'static str)] {
    &[
        ("", "Browser", "Settings for interactive Chrome pages."),
        (
            "/executable_path",
            "Executable Path",
            "Path to Chrome or Chromium. Auto-detect when omitted.",
        ),
        (
            "/startup_timeout_secs",
            "Startup Timeout (sec)",
            "Maximum time to wait for Chrome to start.",
        ),
        (
            "/idle_timeout_secs",
            "Idle Timeout (sec)",
            "Seconds of inactivity before Chrome closes. Zero disables idle shutdown.",
        ),
        (
            "/capture_console_text",
            "Capture Console Text",
            "Include page messages in console diagnostics.",
        ),
        (
            "/fake_ip_ranges",
            "Synthetic DNS Ranges",
            "Additional Fake-IP ranges owned by the local TUN proxy.",
        ),
        (
            "/mxc_sandbox",
            "MXC Sandbox",
            "Isolate Chrome inside Agena's native MXC process and network sandbox on supported Linux hosts.",
        ),
        (
            "/network",
            "Global Browser Network Policy",
            "Optional network policy override for global browser contexts. Inherits the instance global network policy when omitted.",
        ),
        (
            "/network/default",
            "Default Outbound Action",
            "Default egress action when no allow or deny rule matches (allow or deny).",
        ),
        (
            "/network/inbound",
            "Inbound Action",
            "Default ingress action for incoming connections (allow or deny).",
        ),
        (
            "/network/hostLoopback",
            "Host Loopback Access",
            "Whether global browser contexts can connect to host loopback (127.0.0.1 / ::1).",
        ),
        (
            "/network/allow",
            "Allowed Destinations",
            "Outbound destinations explicitly permitted for global browser contexts.",
        ),
        (
            "/network/allow/*",
            "Allow Rule",
            "Allowed destination CIDR/IP, protocol, ports, and optional exclusions.",
        ),
        (
            "/network/allow/*/to",
            "Destination",
            "Target IP address, CIDR block (e.g. 10.0.0.0/8), or '*' for any destination.",
        ),
        (
            "/network/allow/*/protocol",
            "Protocol",
            "Transport protocol for this rule (any, tcp, udp, or icmp).",
        ),
        (
            "/network/allow/*/ports",
            "Ports",
            "Optional port numbers or ranges (e.g. 443 or 8000-8080). Omit to match all ports.",
        ),
        (
            "/network/allow/*/except",
            "Excluded Subnets",
            "Optional subnet CIDRs excluded from the destination range.",
        ),
        (
            "/network/deny",
            "Denied Destinations",
            "Outbound destinations explicitly blocked (takes precedence over allowed destinations).",
        ),
        (
            "/network/deny/*",
            "Deny Rule",
            "Denied destination CIDR/IP, protocol, ports, and optional exclusions.",
        ),
        (
            "/network/deny/*/to",
            "Destination",
            "Target IP address, CIDR block (e.g. 10.0.0.0/8), or '*' for any destination.",
        ),
        (
            "/network/deny/*/protocol",
            "Protocol",
            "Transport protocol for this rule (any, tcp, udp, or icmp).",
        ),
        (
            "/network/deny/*/ports",
            "Ports",
            "Optional port numbers or ranges (e.g. 443 or 8000-8080). Omit to match all ports.",
        ),
        (
            "/network/deny/*/except",
            "Excluded Subnets",
            "Optional subnet CIDRs excluded from the destination range.",
        ),
    ]
}

pub struct BrowserPlugin {
    state: OnceLock<BrowserPluginState>,
    browser_state: Arc<BrowserSessions>,
}

/// Chrome contexts and tabs shared by the instance's Browser hosts.
/// Tool permissions come from each call's own host.
#[derive(Clone, Default)]
pub struct BrowserSessionPool(Arc<BrowserSessions>);

const _: fn(&BrowserSessions) = |sessions| {
    fn assert_send_sync<T: Send + Sync>(_: &T) {}
    assert_send_sync(sessions);
};

// SAFETY: `BrowserSessions` is statically proven `Send + Sync` above.
unsafe impl Send for BrowserSessionPool {}
unsafe impl Sync for BrowserSessionPool {}

impl BrowserSessionPool {
    pub fn new(activity_host: Arc<dyn HostClient>) -> Self {
        Self(Arc::new(BrowserSessions::with_activity_host(activity_host)))
    }

    pub fn with_storage(activity_host: Arc<dyn HostClient>, storage_dir: PathBuf) -> Self {
        Self(Arc::new(BrowserSessions::with_activity_host_and_storage(
            activity_host,
            Some(storage_dir),
        )))
    }

    pub fn plugin(&self) -> BrowserPlugin {
        BrowserPlugin {
            state: OnceLock::new(),
            browser_state: self.0.clone(),
        }
    }

    pub fn controller(&self, fake_ip_ranges: Vec<String>) -> Arc<dyn BrowserController> {
        self.0.controller(fake_ip_ranges)
    }

    /// Whether an `agena.browser` plugin instance is currently initialized and active.
    pub fn is_active(&self) -> bool {
        self.0.is_active()
    }

    /// Keep the shared managed Chrome alive while an ephemeral render is active.
    pub fn lease(&self) -> SdkResult<crate::runtime::ChromeLease> {
        self.0.lease()
    }

    /// Whether the shared managed Chrome process is currently running.
    pub async fn running(&self) -> SdkResult<bool> {
        self.0.running().await
    }

    /// Whether ephemeral page rendering can run via `agena.browser` for the current call.
    pub fn render_runtime_available(&self) -> bool {
        self.0.render_runtime_available()
    }

    /// Validate that ephemeral page rendering is permitted and available via `agena.browser`.
    pub fn require_render_runtime(&self) -> SdkResult<()> {
        self.0.require_render_runtime()
    }

    /// Obtain the DevTools endpoint for `agena.browser`'s shared managed Chrome,
    /// inheriting `agena.browser`'s settings and MXC sandboxing.
    pub async fn render_endpoint(&self, host: &Arc<dyn HostClient>) -> SdkResult<String> {
        self.0.render_endpoint(host).await
    }
}

struct BrowserPluginState {
    config: BrowserConfig,
    workspace_root: PathBuf,
    host: Arc<dyn HostClient>,
    generation_lease: std::sync::Mutex<Option<Arc<()>>>,
}

impl Default for BrowserPlugin {
    fn default() -> Self {
        Self::new()
    }
}

#[agena_plugin_host::sdk::agena_plugin(
    namespace = "agena",
    name = "browser",
    version = env!("CARGO_PKG_VERSION"),
    mcp_exposure = exposed,
    display_name = "Browser",
    icon = agena_plugin_support::icons::inline_ui(),
    authors = ["canxin121"],
    summary = "Drive managed Chrome tabs and workspace previews: click, type, inspect DOM/network/console, screenshot, download/upload, or hand off for user login.",
    help = "Use when a web task needs real browser interaction—login/cookies, clicking, form filling, DOM/console/network debugging, screenshots, file uploads/downloads, or testing local workspace previews. Prefer agena.web for read-only public web search/fetching and agena.desktop for native desktop apps. Workflow: call browser.contexts or browser.create_context for isolated cookie/storage profiles (omit context_id for the private session default), open with browser.open, list with browser.list, act via session_id with browser.snapshot/click/type/action, and call browser.request_takeover when the user must sign in or solve a challenge.",
    tags(agena_plugin_host::sdk::ToolTag::Network, agena_plugin_host::sdk::ToolTag::Interactive),
    translations(locale(
        "zh-CN",
        summary = "驱动受管 Chrome 标签页与工作区预览：点击、输入、检查 DOM/网络/控制台、截屏、上传下载，或交由用户登录接管。",
        help = "需要真实浏览器交互（登录/Cookie、点击、填表、调试 DOM/网络/控制台、截图、上传下载或验证本地预览）时使用；只读抓取公开网页优先用 agena.web，操作原生桌面软件改用 agena.desktop。流程：用 browser.contexts/create_context 管理独立 Cookie 上下文（省略则用会话私有默认上下文），browser.open 打开页面，browser.list 查标签页，按 session_id 执行 snapshot/click/type/action，需用户登录或验证时调用 browser.request_takeover。"
    )),
    settings = BrowserConfig,
    settings_default = BrowserConfig::default(),
    settings_metadata = browser_settings_metadata(),
)]
impl BrowserPlugin {
    pub fn new() -> Self {
        BrowserSessionPool::default().plugin()
    }

    #[hook(
        init,
        summary = "Initialize interactive browser tools",
        help = "Load Chrome settings and bind the browser tools to the workspace host.",
        translations(
            locale(
                "zh-CN",
                summary = "初始化浏览器工具",
                help = "读取 Chrome 设置并连接工作区宿主服务。"
            ),
            locale(
                "zh-TW",
                summary = "初始化瀏覽器工具",
                help = "讀取 Chrome 設定並連接工作區主機服務。"
            ),
            locale(
                "fr-FR",
                summary = "Initialiser les outils du navigateur",
                help = "Charge les paramètres de Chrome et relie les outils au service hôte de l’espace de travail."
            ),
            locale(
                "es-ES",
                summary = "Inicializar las herramientas del navegador",
                help = "Carga la configuración de Chrome y conecta las herramientas al servicio del espacio de trabajo."
            ),
            locale(
                "pt-BR",
                summary = "Inicializar as ferramentas do navegador",
                help = "Carrega as configurações do Chrome e conecta as ferramentas ao serviço do espaço de trabalho."
            ),
            locale(
                "de-DE",
                summary = "Browserwerkzeuge initialisieren",
                help = "Lädt die Chrome-Einstellungen und verbindet die Werkzeuge mit dem Hostdienst des Arbeitsbereichs."
            ),
            locale(
                "ja-JP",
                summary = "ブラウザーツールを初期化",
                help = "Chrome の設定を読み込み、ツールをワークスペースのホストサービスに接続します。"
            ),
            locale(
                "ko-KR",
                summary = "브라우저 도구 초기화",
                help = "Chrome 설정을 읽고 도구를 작업 공간의 호스트 서비스에 연결합니다."
            ),
            locale(
                "hi-IN",
                summary = "ब्राउज़र टूल शुरू करें",
                help = "Chrome की सेटिंग लोड करके टूल को कार्यक्षेत्र की होस्ट सेवा से जोड़ता है।"
            ),
            locale(
                "ar-SA",
                summary = "تهيئة أدوات المتصفح",
                help = "يحمّل إعدادات Chrome ويربط الأدوات بخدمة المضيف في مساحة العمل."
            )
        )
    )]
    async fn init(
        &self,
        ctx: agena_plugin_host::sdk::InitContext,
        host: Arc<dyn HostClient>,
    ) -> SdkResult<agena_plugin_host::sdk::InitOutcome> {
        let config = BrowserConfig::parse(ctx.settings)?;
        self.browser_state
            .set_chrome_options(config.chrome_options());
        self.browser_state
            .set_global_network_override(config.network_policy()?);
        let state = BrowserPluginState {
            config,
            workspace_root: ctx.workspace_root,
            host,
            generation_lease: std::sync::Mutex::new(Some(self.browser_state.attach_plugin().await)),
        };
        self.state
            .set(state)
            .map_err(|_| PluginError::internal("browser plugin initialized more than once"))?;
        let mut manifest = agena_plugin_host::sdk::Plugin::manifest(self);
        agena_plugin_support::plugin_tool_docs::localize_builtin_tool_docs(&mut manifest);
        Ok(agena_plugin_host::sdk::InitOutcome::ack(manifest))
    }

    fn state(&self) -> SdkResult<&BrowserPluginState> {
        self.state
            .get()
            .ok_or_else(|| PluginError::internal("browser plugin invoked before init"))
    }

    fn config(&self) -> SdkResult<&BrowserConfig> {
        Ok(&self.state()?.config)
    }

    fn workspace_root(&self) -> SdkResult<&Path> {
        Ok(&self.state()?.workspace_root)
    }

    #[hook(
        shutdown,
        summary = "Close browser resources",
        help = "Closes managed Chrome pages and the interactive browser process.",
        translations(
            locale(
                "zh-CN",
                summary = "关闭浏览器资源",
                help = "插件停止时关闭受管 Chrome 页面和交互式浏览器进程。"
            ),
            locale(
                "zh-TW",
                summary = "關閉瀏覽器資源",
                help = "外掛停止時關閉受管 Chrome 頁面及互動式瀏覽器程序。"
            ),
            locale(
                "fr-FR",
                summary = "Fermer les ressources du navigateur",
                help = "Ferme les pages Chrome gérées et le processus du navigateur interactif à l’arrêt du plugin."
            ),
            locale(
                "es-ES",
                summary = "Cerrar los recursos del navegador",
                help = "Cierra las páginas gestionadas de Chrome y el proceso del navegador interactivo al detener el plugin."
            ),
            locale(
                "pt-BR",
                summary = "Fechar recursos do navegador",
                help = "Fecha as páginas gerenciadas do Chrome e o processo do navegador interativo ao encerrar o plugin."
            ),
            locale(
                "de-DE",
                summary = "Browserressourcen schließen",
                help = "Schließt beim Beenden des Plugins die verwalteten Chrome-Seiten und den interaktiven Browserprozess."
            ),
            locale(
                "ja-JP",
                summary = "ブラウザーのリソースを終了",
                help = "プラグイン停止時に管理対象の Chrome ページと対話型ブラウザープロセスを終了します。"
            ),
            locale(
                "ko-KR",
                summary = "브라우저 리소스 종료",
                help = "플러그인을 중지할 때 관리되는 Chrome 페이지와 대화형 브라우저 프로세스를 종료합니다."
            ),
            locale(
                "hi-IN",
                summary = "ब्राउज़र संसाधन बंद करें",
                help = "प्लगइन बंद होने पर प्रबंधित Chrome पेज और इंटरैक्टिव ब्राउज़र प्रक्रिया बंद करता है।"
            ),
            locale(
                "ar-SA",
                summary = "إغلاق موارد المتصفح",
                help = "يغلق صفحات Chrome المُدارة وعملية المتصفح التفاعلي عند إيقاف الإضافة."
            )
        )
    )]
    async fn shutdown(&self) -> SdkResult<()> {
        if let Some(state) = self.state.get() {
            let lease = state
                .generation_lease
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .take();
            return self
                .browser_state
                .detach_plugin(
                    lease,
                    self.browser_state.activity_host(&state.host).as_ref(),
                )
                .await;
        }
        Ok(())
    }

    #[tool(
        tags(network, interactive, mutate),
        name = "open",
        summary = "Open a public page or an owned running preview in a managed interactive browser session.",
        help = "Supply exactly one of url or preview_id. Set context_id to open a tab in a context from browser.contexts. When omitted, the tab opens in the conversation's private default context. browser.list discovers owned preview IDs. Managed previews require a session-scoped context and network permission to the upstream. The grant covers the registered run and its isolated origin. Stop or restart revokes it. Managed previews restrict external requests, frames, workers and popups. Blocked requests describe the browser's policy.",
        translations(
            locale("ar-SA", summary = "افتح صفحة في جلسة متصفح تفاعلية مُدارة."),
            locale(
                "de-DE",
                summary = "Öffnet eine Seite in einer verwalteten interaktiven Browser-Sitzung."
            ),
            locale(
                "es-ES",
                summary = "Abre una página en una sesión de navegador interactiva gestionada."
            ),
            locale(
                "fr-FR",
                summary = "Ouvre une page dans une session de navigateur interactive gérée."
            ),
            locale("hi-IN", summary = "प्रबंधित इंटरैक्टिव ब्राउज़र सत्र में पेज खोलता है।"),
            locale(
                "ja-JP",
                summary = "管理された対話型ブラウザーセッションでページを開きます。"
            ),
            locale(
                "ko-KR",
                summary = "관리되는 대화형 브라우저 세션에서 페이지를 엽니다."
            ),
            locale(
                "pt-BR",
                summary = "Abre uma página em uma sessão de navegador interativa gerenciada."
            ),
            locale("zh-CN", summary = "在受管交互式浏览器会话中打开页面。"),
            locale("zh-TW", summary = "在受管理的互動式瀏覽器工作階段中開啟頁面。")
        )
    )]
    async fn browser_open(
        &self,
        context: &ToolInvokeContext<'_>,
        input: &BrowserOpenInput,
    ) -> SdkResult<ToolInvokeOutput> {
        self.open_browser(context, input).await
    }

    #[tool(
        tags(interactive, query, discovery, read_only),
        name = "contexts",
        summary = "List Chrome contexts available to this Agena conversation.",
        help = "Each context has independent cookies and website storage and can contain several tabs. The results include context_id, scope, name, and keep_alive. Use browser.list with a context_id to find tabs in that context.",
        translations(locale("zh-CN", summary = "列出此 Agena 会话可用的 Chrome 上下文。"))
    )]
    async fn browser_contexts(
        &self,
        context: &ToolInvokeContext<'_>,
        _input: &BrowserNoInput,
    ) -> SdkResult<ToolInvokeOutput> {
        self.list_contexts(context).await
    }

    #[tool(
        tags(interactive, mutate),
        name = "create_context",
        summary = "Create a named Chrome context with independent cookies and website storage.",
        help = "Use scope session for this conversation, workspace for conversations in its workspace, bot for conversations owned by the current AI Bot, or global for all conversations in this instance. Eligible conversations can open, use, and close tabs in the context. A repeat with the same name and scope returns the existing context. Persistent contexts (default) save cookies, logins, and website storage to disk across Agena restarts. Set persistent=false for a temporary in-memory context, and keep_alive to keep Chrome running during idle periods.",
        translations(locale(
            "zh-CN",
            summary = "创建一个有独立 Cookie 和网站存储的命名 Chrome 上下文。"
        ))
    )]
    async fn browser_create_context(
        &self,
        context: &ToolInvokeContext<'_>,
        input: &BrowserContextCreateInput,
    ) -> SdkResult<ToolInvokeOutput> {
        self.create_browser_context(context, input).await
    }

    #[tool(
        tags(interactive, mutate),
        name = "close_context",
        summary = "Close a Chrome context, its tabs, and its website storage.",
        help = "Use the context_id from browser.contexts. Closing a shared context also closes its tabs opened by other conversations. Use browser.close to close one tab and keep the context's cookies and storage.",
        translations(locale(
            "zh-CN",
            summary = "关闭 Chrome 上下文及其全部标签页，并清除该上下文的网站存储。"
        ))
    )]
    async fn browser_close_context(
        &self,
        context: &ToolInvokeContext<'_>,
        input: &BrowserContextInput,
    ) -> SdkResult<ToolInvokeOutput> {
        self.close_browser_context(context, &input.context_id).await
    }

    #[tool(
        tags(interactive, mutate),
        name = "keep_alive",
        summary = "Enable or disable idle auto-close protection (keep-alive) for a browser tab or context.",
        help = "Supply exactly one of session_id (a tab from browser.open/browser.list) or context_id (a context from browser.contexts), together with keep_alive: true/false. When keep_alive is true, the tab or context holds a browser lease so idle timeout will not automatically close it. Set keep_alive: false to allow normal idle shutdown.",
        translations(locale(
            "zh-CN",
            summary = "为浏览器标签页或上下文开启/关闭防空闲自动关闭（常驻保护）。"
        ))
    )]
    async fn browser_keep_alive(
        &self,
        context: &ToolInvokeContext<'_>,
        input: &BrowserKeepAliveInput,
    ) -> SdkResult<ToolInvokeOutput> {
        self.set_keep_alive(context, input).await
    }

    #[tool(
        tags(interactive),
        name = "request_takeover",
        mcp_exposure = hidden,
        summary = "Pause the browser task so the user can operate the current page in Agena Web.",
        help = "Open the page first. Request takeover for sign-in, verification or other steps the user needs to perform. State what the user should do in reason. Ask the user to enter credentials only in the browser. When status is returned, take a fresh snapshot of the returned session_id. If browser.list reports waiting_for_user, wait for the user before doing more browser work.",
        translations(locale(
            "zh-CN",
            summary = "暂停浏览器任务，请用户在 Agena Web 接管当前页面。",
            help = "先打开页面，再说明需要用户完成的登录、验证或其他操作。请用户直接在浏览器输入凭据。返回状态为 returned 时，使用返回的 session_id 重新获取页面快照。browser.list 返回 waiting_for_user 时，等待用户交还控制权。"
        ))
    )]
    async fn browser_request_takeover(
        &self,
        context: &ToolInvokeContext<'_>,
        input: &BrowserTakeoverInput,
    ) -> SdkResult<ToolInvokeOutput> {
        self.request_takeover(context, &input.session_id, &input.reason)
            .await
    }

    #[tool(
        tags(network, interactive, query, discovery, read_only),
        name = "list",
        summary = "List available browser tabs and owned previews, optionally filtered by context.",
        help = "Pass context_id from browser.contexts to list tabs in one context. Each tab has a session_id for browser actions. Shared contexts can include tabs opened by another conversation.",
        translations(
            locale(
                "ar-SA",
                summary = "اعرض أهداف الصفحات المفتوحة في المتصفح التفاعلي المُدار."
            ),
            locale(
                "de-DE",
                summary = "Listet offene Seitenziele im verwalteten interaktiven Browser auf."
            ),
            locale(
                "es-ES",
                summary = "Lista los destinos de página abiertos en el navegador interactivo gestionado."
            ),
            locale(
                "fr-FR",
                summary = "Liste les cibles de page ouvertes dans le navigateur interactif géré."
            ),
            locale(
                "hi-IN",
                summary = "प्रबंधित इंटरैक्टिव ब्राउज़र में खुले पेज लक्ष्यों की सूची बनाता है।"
            ),
            locale(
                "ja-JP",
                summary = "管理された対話型ブラウザーで開いているページターゲットを一覧表示します。"
            ),
            locale(
                "ko-KR",
                summary = "관리되는 대화형 브라우저에서 열린 페이지 대상을 나열합니다."
            ),
            locale(
                "pt-BR",
                summary = "Lista os destinos de página abertos no navegador interativo gerenciado."
            ),
            locale("zh-CN", summary = "列出受管交互式浏览器中打开的页面目标。"),
            locale("zh-TW", summary = "列出受管理互動式瀏覽器中開啟的頁面目標。")
        )
    )]
    async fn browser_list(
        &self,
        context: &ToolInvokeContext<'_>,
        input: &BrowserListInput,
    ) -> SdkResult<ToolInvokeOutput> {
        self.list_browsers(context, input.context_id.as_deref())
            .await
    }

    #[tool(
        tags(network, interactive, mutate),
        name = "close",
        summary = "Close one page target in the managed interactive browser.",
        translations(
            locale("ar-SA", summary = "أغلق هدف صفحة واحدًا في المتصفح التفاعلي المُدار."),
            locale(
                "de-DE",
                summary = "Schließt ein Seitenziel im verwalteten interaktiven Browser."
            ),
            locale(
                "es-ES",
                summary = "Cierra un destino de página en el navegador interactivo gestionado."
            ),
            locale(
                "fr-FR",
                summary = "Ferme une cible de page dans le navigateur interactif géré."
            ),
            locale("hi-IN", summary = "प्रबंधित इंटरैक्टिव ब्राउज़र में एक पेज लक्ष्य बंद करता है।"),
            locale(
                "ja-JP",
                summary = "管理された対話型ブラウザーのページターゲットを1つ閉じます。"
            ),
            locale(
                "ko-KR",
                summary = "관리되는 대화형 브라우저에서 페이지 대상 하나를 닫습니다."
            ),
            locale(
                "pt-BR",
                summary = "Fecha um destino de página no navegador interativo gerenciado."
            ),
            locale("zh-CN", summary = "关闭受管交互式浏览器中的一个页面目标。"),
            locale("zh-TW", summary = "關閉受管理互動式瀏覽器中的一個頁面目標。")
        )
    )]
    async fn browser_close(
        &self,
        context: &ToolInvokeContext<'_>,
        input: &BrowserSessionInput,
    ) -> SdkResult<ToolInvokeOutput> {
        self.close_browser(context, &input.session_id).await
    }
    #[tool(
        tags(network, interactive, mutate),
        name = "shutdown",
        summary = "Close browser pages owned by the current Agena session without affecting other callers.",
        help = "Close this conversation's tabs and its session-scoped contexts. Use browser.close_context with an explicit ID to discard an entire shared context.",
        translations(
            locale(
                "ar-SA",
                summary = "أغلق صفحات المتصفح التي تملكها جلسة Agena الحالية دون التأثير على المتصلين الآخرين."
            ),
            locale(
                "de-DE",
                summary = "Schließt Browserseiten der aktuellen Agena-Sitzung, ohne andere Aufrufer zu beeinflussen."
            ),
            locale(
                "es-ES",
                summary = "Cierra las páginas del navegador de la sesión actual de Agena sin afectar a otros usuarios."
            ),
            locale(
                "fr-FR",
                summary = "Ferme les pages du navigateur de la session Agena en cours sans affecter les autres appelants."
            ),
            locale(
                "hi-IN",
                summary = "वर्तमान Agena सत्र के स्वामित्व वाले ब्राउज़र पेज बंद करता है, अन्य कॉलर प्रभावित नहीं होते।"
            ),
            locale(
                "ja-JP",
                summary = "現在の Agena セッションが所有するブラウザーのページを閉じます。他の呼び出し元には影響しません。"
            ),
            locale(
                "ko-KR",
                summary = "현재 Agena 세션이 소유한 브라우저 페이지를 닫습니다. 다른 호출자에는 영향을 주지 않습니다."
            ),
            locale(
                "pt-BR",
                summary = "Fecha as páginas do navegador pertencentes à sessão atual do Agena sem afetar outros chamadores."
            ),
            locale(
                "zh-CN",
                summary = "关闭当前 Agena 会话拥有的浏览器页面，不影响其他调用方。"
            ),
            locale(
                "zh-TW",
                summary = "關閉目前 Agena 工作階段擁有的瀏覽器頁面，不影響其他呼叫方。"
            )
        )
    )]
    async fn browser_shutdown(
        &self,
        context: &ToolInvokeContext<'_>,
        _input: &BrowserNoInput,
    ) -> SdkResult<ToolInvokeOutput> {
        self.close_owned_browsers(context).await
    }

    #[tool(
        tags(network, interactive, query, read_only),
        name = "snapshot",
        summary = "Read the browser accessibility tree and get element refs for browser actions.",
        help = "Read snapshot.tree for page text and controls. For a node marked [ref=e7], use @e7 as a selector in browser.click, browser.type or browser.action. If the tree is truncated, pass selector to inspect a specific CSS region, interactive to focus on controls, or max_depth for a shallower tree. Use refs from the latest snapshot in the same session.",
        translations(
            locale(
                "ar-SA",
                summary = "افحص النص المرئي والعناصر التفاعلية في جلسة متصفح."
            ),
            locale(
                "de-DE",
                summary = "Prüft sichtbaren Text und interaktive Elemente in einer Browser-Sitzung."
            ),
            locale(
                "es-ES",
                summary = "Inspecciona el texto visible y los elementos interactivos de una sesión de navegador."
            ),
            locale(
                "fr-FR",
                summary = "Inspecte le texte visible et les éléments interactifs d’une session de navigateur."
            ),
            locale(
                "hi-IN",
                summary = "ब्राउज़र सत्र में दिखाई देने वाला पाठ और इंटरैक्टिव तत्व देखता है।"
            ),
            locale(
                "ja-JP",
                summary = "ブラウザーセッションの表示テキストと操作可能な要素を確認します。"
            ),
            locale(
                "ko-KR",
                summary = "브라우저 세션에서 표시되는 텍스트와 상호작용 요소를 확인합니다."
            ),
            locale(
                "pt-BR",
                summary = "Inspeciona o texto visível e os elementos interativos de uma sessão de navegador."
            ),
            locale(
                "zh-CN",
                summary = "读取浏览器无障碍树，获取可用于后续操作的元素引用。"
            ),
            locale(
                "zh-TW",
                summary = "讀取瀏覽器無障礙樹，取得可用於後續操作的元素參照。"
            )
        )
    )]
    async fn browser_snapshot(
        &self,
        context: &ToolInvokeContext<'_>,
        input: &BrowserSnapshotInput,
    ) -> SdkResult<ToolInvokeOutput> {
        self.inspect_browser(context, input).await
    }

    #[tool(
        tags(network, interactive, mutate),
        name = "evaluate",
        summary = "Execute JavaScript in an owned browser page or frame and return a bounded structured result.",
        help = "Pass an expression such as document.title, an immediately invoked function, or a Promise. Use browser.frames for frame_id. The script runs in the page and can change it. Use browser.content or browser.inspect for standard reads. Check status for exceptions, timeout and context changes. Inspect page state before retrying a script with side effects.",
        translations(locale(
            "zh-CN",
            summary = "在受管页面或 frame 中执行 JavaScript 并返回有大小限制的结构化结果。"
        ))
    )]
    async fn browser_evaluate(
        &self,
        context: &ToolInvokeContext<'_>,
        input: &BrowserEvaluateInput,
    ) -> SdkResult<ToolInvokeOutput> {
        self.evaluate_in_browser(context, input).await
    }

    #[tool(
        tags(network, interactive, query, read_only),
        name = "content",
        summary = "Read visible text, current DOM HTML, or the captured main-document HTTP response.",
        help = "Use text or dom_html with an optional selector and frame_id to read the current page. Use response_html for the main document's captured HTTP response. Continue the same immutable capture using session_id, content_id and next_offset as offset. Check truncated for the capture size limit and status for an unavailable response.",
        translations(locale(
            "zh-CN",
            summary = "读取页面可见文本、当前 DOM HTML 或捕获的主文档 HTTP 响应。"
        ))
    )]
    async fn browser_content(
        &self,
        context: &ToolInvokeContext<'_>,
        input: &BrowserContentInput,
    ) -> SdkResult<ToolInvokeOutput> {
        self.read_browser_content(context, input).await
    }

    #[tool(
        tags(network, interactive, query, read_only),
        name = "inspect",
        summary = "Read element properties and match count for a CSS selector or a snapshot ref.",
        help = "Returns text, form value, visible, enabled, checked, requested attributes, and bounds of the first match. Bounds use CSS pixels relative to the element's own frame viewport. Use match_count to detect missing or ambiguous CSS matches.",
        translations(locale(
            "zh-CN",
            summary = "读取 CSS 或快照引用匹配的元素属性、状态、坐标与匹配数量。"
        ))
    )]
    async fn browser_inspect(
        &self,
        context: &ToolInvokeContext<'_>,
        input: &BrowserInspectInput,
    ) -> SdkResult<ToolInvokeOutput> {
        self.inspect_browser_element(context, input).await
    }

    #[tool(
        tags(network, interactive, query, discovery, read_only),
        name = "frames",
        summary = "List frames in an owned browser page, including frame IDs, ancestry, and URLs.",
        help = "Pass frame_id to browser.snapshot, browser.content, browser.inspect, browser.evaluate or an element operation. Refresh the list if a frame was removed or its execution context is still loading.",
        translations(locale("zh-CN", summary = "列出受管页面的 frame ID、父级关系和 URL。"))
    )]
    async fn browser_frames(
        &self,
        context: &ToolInvokeContext<'_>,
        input: &BrowserSessionInput,
    ) -> SdkResult<ToolInvokeOutput> {
        self.list_browser_frames(context, &input.session_id).await
    }

    #[tool(
        tags(network, interactive, query, read_only),
        name = "diagnostics",
        summary = "Read a browser page's recent network requests, selected response body, console, or exceptions.",
        help = "Use query.kind network to locate requests, request with request_id for details and an optional text body, or logs for console and exceptions. Pass next_seq as since_seq to continue. Console message text follows the capture_console_text plugin setting. Inspect body.status for unavailable and non-text responses.",
        translations(locale(
            "zh-CN",
            summary = "查看当前页面近期的网络请求、指定响应体、控制台日志或异常。"
        ))
    )]
    async fn browser_diagnostics(
        &self,
        context: &ToolInvokeContext<'_>,
        input: &BrowserDiagnosticsInput,
    ) -> SdkResult<ToolInvokeOutput> {
        self.read_browser_diagnostics(context, input).await
    }

    #[tool(
        tags(network, interactive, mutate),
        name = "click",
        summary = "Click a browser element by @ref from the latest snapshot or by CSS selector.",
        translations(
            locale("ar-SA", summary = "انقر عنصر متصفح محددًا بـ CSS أو مرجع أحدث لقطة."),
            locale(
                "de-DE",
                summary = "Klickt ein Browserelement an, das per CSS oder neuester Snapshot-Referenz gewählt wurde."
            ),
            locale(
                "es-ES",
                summary = "Hace clic en un elemento del navegador seleccionado por CSS o la referencia de la última instantánea."
            ),
            locale(
                "fr-FR",
                summary = "Clique sur un élément du navigateur sélectionné par CSS ou la référence du dernier instantané."
            ),
            locale(
                "hi-IN",
                summary = "CSS या नवीनतम स्नैपशॉट संदर्भ से चुने गए ब्राउज़र तत्व पर क्लिक करता है।"
            ),
            locale(
                "ja-JP",
                summary = "CSS または最新スナップショットの参照で選んだブラウザー要素をクリックします。"
            ),
            locale(
                "ko-KR",
                summary = "CSS 또는 최신 스냅샷 참조로 선택한 브라우저 요소를 클릭합니다."
            ),
            locale(
                "pt-BR",
                summary = "Clica em um elemento do navegador selecionado por CSS ou pela referência do instantâneo mais recente."
            ),
            locale("zh-CN", summary = "点击由 CSS 或最新快照引用选定的浏览器元素。"),
            locale("zh-TW", summary = "點擊由 CSS 或最新快照參照選定的瀏覽器元素。")
        )
    )]
    async fn browser_click(
        &self,
        context: &ToolInvokeContext<'_>,
        input: &BrowserClickInput,
    ) -> SdkResult<ToolInvokeOutput> {
        let deadline = Deadline::new(Duration::from_millis(input.timeout_ms));
        let access = self
            .browser_access_until(context, &input.session_id, false, &deadline)
            .await?;
        self.run_browser_command(
            &access,
            "click",
            serde_json::json!({
                "action": "click", "selector": input.selector, "frameId": input.frame_id,
            }),
            &deadline,
            input.return_snapshot,
        )
        .await
    }

    #[tool(
        tags(network, interactive, mutate),
        name = "type",
        summary = "Fill an editable browser element by @ref or CSS selector, optionally pressing Enter.",
        help = "After submitting with press_enter, inspect the resulting page. Use browser.snapshot when return_snapshot is false.",
        translations(
            locale(
                "ar-SA",
                summary = "املأ حقل إدخال في المتصفح محددًا بـ CSS أو مرجع أحدث لقطة، مع إمكانية الضغط على Enter."
            ),
            locale(
                "de-DE",
                summary = "Füllt ein Browser-Eingabefeld, das per CSS oder neuester Snapshot-Referenz gewählt wurde, optional mit Enter."
            ),
            locale(
                "es-ES",
                summary = "Rellena un campo del navegador seleccionado por CSS o la referencia de la última instantánea, opcionalmente pulsando Enter."
            ),
            locale(
                "fr-FR",
                summary = "Remplit un champ du navigateur sélectionné par CSS ou la référence du dernier instantané, avec Entrée en option."
            ),
            locale(
                "hi-IN",
                summary = "CSS या नवीनतम स्नैपशॉट संदर्भ से चुने गए ब्राउज़र इनपुट को भरता है, वैकल्पिक रूप से Enter दबाता है।"
            ),
            locale(
                "ja-JP",
                summary = "CSS または最新スナップショットの参照で選んだブラウザーの入力欄を埋め、必要に応じて Enter を押します。"
            ),
            locale(
                "ko-KR",
                summary = "CSS 또는 최신 스냅샷 참조로 선택한 브라우저 입력란을 채우고 선택적으로 Enter를 누릅니다."
            ),
            locale(
                "pt-BR",
                summary = "Preenche um campo do navegador selecionado por CSS ou pela referência do instantâneo mais recente, opcionalmente pressionando Enter."
            ),
            locale(
                "zh-CN",
                summary = "填写由 CSS 或最新快照引用选定的浏览器输入框，可选择按回车。",
                help = "按回车提交后查看页面结果。return_snapshot 为 false 时可调用 browser.snapshot 查看。"
            ),
            locale(
                "zh-TW",
                summary = "填寫由 CSS 或最新快照參照選定的瀏覽器輸入框，可選擇按下 Enter。"
            )
        )
    )]
    async fn browser_type(
        &self,
        context: &ToolInvokeContext<'_>,
        input: &BrowserTypeInput,
    ) -> SdkResult<ToolInvokeOutput> {
        let deadline = Deadline::new(Duration::from_millis(input.timeout_ms));
        let access = self
            .browser_access_until(context, &input.session_id, false, &deadline)
            .await?;
        self.run_browser_command(&access, "fill", serde_json::json!({
            "action": "fill", "selector": input.selector, "value": input.text, "pressEnter": input.press_enter,
            "frameId": input.frame_id,
        }), &deadline, input.return_snapshot).await
    }

    #[tool(
        tags(network, interactive, query, read_only),
        name = "wait",
        summary = "Wait for an element state, visible text, a URL pattern, or a page load condition.",
        help = "Supply selector, text, url, or load_state. With selector, use state visible, hidden, attached, or detached. The default wait is domcontentloaded. A frame_id scopes the condition to that frame, and networkidle applies to the whole page.",
        translations(
            locale("ar-SA", summary = "انتظر جاهزية الصفحة أو محدد CSS أو نصًا مرئيًا."),
            locale(
                "de-DE",
                summary = "Wartet auf Seitenbereitschaft, einen CSS-Selektor oder sichtbaren Text."
            ),
            locale(
                "es-ES",
                summary = "Espera a que la página esté lista, a un selector CSS o a un texto visible."
            ),
            locale(
                "fr-FR",
                summary = "Attend que la page soit prête, un sélecteur CSS ou un texte visible."
            ),
            locale(
                "hi-IN",
                summary = "पेज तैयार होने, CSS चयनकर्ता या दिखाई देने वाले पाठ की प्रतीक्षा करता है।"
            ),
            locale(
                "ja-JP",
                summary = "ページの準備完了、CSS セレクター、または表示テキストを待ちます。"
            ),
            locale(
                "ko-KR",
                summary = "페이지 준비, CSS 선택자 또는 표시 텍스트를 기다립니다."
            ),
            locale(
                "pt-BR",
                summary = "Aguarda a página ficar pronta, um seletor CSS ou um texto visível."
            ),
            locale("zh-CN", summary = "等待页面就绪、CSS 选择器或可见文本。"),
            locale("zh-TW", summary = "等待頁面就緒、CSS 選擇器或可見文字。")
        )
    )]
    async fn browser_wait(
        &self,
        context: &ToolInvokeContext<'_>,
        input: &BrowserWaitInput,
    ) -> SdkResult<ToolInvokeOutput> {
        if [
            input.selector.is_some(),
            input.text.is_some(),
            input.url.is_some(),
            input.load_state.is_some(),
        ]
        .into_iter()
        .filter(|present| *present)
        .count()
            > 1
            || input.state.is_some() && input.selector.is_none()
        {
            return Err(PluginError::invalid_params(
                "Supply at most one of selector, text, url or load_state. state requires selector.",
            ));
        }
        let deadline = Deadline::new(Duration::from_millis(input.timeout_ms));
        let access = self
            .browser_access_until(context, &input.session_id, false, &deadline)
            .await?;
        let mut command = serde_json::json!({"action": "wait", "timeout": input.timeout_ms, "frameId": input.frame_id});
        if let Some(selector) = &input.selector {
            command["selector"] = serde_json::json!(selector);
            command["state"] =
                serde_json::json!(input.state.unwrap_or(BrowserElementState::Visible));
        } else if let Some(text) = &input.text {
            command["text"] = serde_json::json!(text);
        } else if let Some(url) = &input.url {
            command["url"] = serde_json::json!(url);
        } else {
            command["loadState"] = serde_json::json!(
                input
                    .load_state
                    .unwrap_or(BrowserLoadState::DomContentLoaded)
            );
        }
        self.run_browser_command(&access, "wait", command, &deadline, input.return_snapshot)
            .await
    }

    #[tool(
        tags(network, interactive, mutate),
        name = "action",
        summary = "Navigate, press keys, scroll, hover, double-click, focus, drag, operate form controls, or resolve a dialog.",
        help = "Use an owned session_id from browser.open or browser.list and select an action.kind. Element actions accept an optional frame_id from browser.frames. Take a fresh browser.snapshot when a ref becomes stale or an action outcome is unknown. A completed action can include an observation error; verify its result before retrying.",
        translations(locale(
            "zh-CN",
            summary = "在当前浏览器页面导航、使用历史记录、按键、滚动、操作表单控件或处理对话框。"
        ))
    )]
    async fn browser_action(
        &self,
        context: &ToolInvokeContext<'_>,
        input: &BrowserActionInput,
    ) -> SdkResult<ToolInvokeOutput> {
        self.control_browser(context, input).await
    }

    #[tool(
        tags(network, interactive, mutate, filesystem),
        name = "screenshot",
        summary = "Capture a browser screenshot and return it as an image attachment.",
        translations(
            locale("ar-SA", summary = "التقط لقطة شاشة للمتصفح وأعِدها كمرفق صورة."),
            locale(
                "de-DE",
                summary = "Erstellt einen Browser-Screenshot und gibt ihn als Bildanhang zurück."
            ),
            locale(
                "es-ES",
                summary = "Captura una captura de pantalla del navegador y la devuelve como adjunto de imagen."
            ),
            locale(
                "fr-FR",
                summary = "Capture une capture d’écran du navigateur et la renvoie comme pièce jointe image."
            ),
            locale(
                "hi-IN",
                summary = "ब्राउज़र स्क्रीनशॉट लेता है और उसे छवि अनुलग्नक के रूप में लौटाता है।"
            ),
            locale(
                "ja-JP",
                summary = "ブラウザーのスクリーンショットを取得し、画像添付として返します。"
            ),
            locale(
                "ko-KR",
                summary = "브라우저 스크린샷을 캡처해 이미지 첨부로 반환합니다."
            ),
            locale(
                "pt-BR",
                summary = "Captura uma captura de tela do navegador e a retorna como anexo de imagem."
            ),
            locale("zh-CN", summary = "捕获浏览器截图并将其作为图片附件返回。"),
            locale("zh-TW", summary = "擷取瀏覽器截圖並將其以圖片附件形式傳回。")
        )
    )]
    async fn browser_screenshot(
        &self,
        context: &ToolInvokeContext<'_>,
        input: &BrowserScreenshotInput,
    ) -> SdkResult<ToolInvokeOutput> {
        self.capture_browser_screenshot(context, input).await
    }

    #[tool(
        tags(network, interactive, mutate, filesystem),
        name = "download",
        summary = "Collect a browser download triggered by an HTTP(S) URL or by clicking a page control.",
        help = "Supply exactly one of url or selector. Use selector for an export button or a browser-generated file. Chrome download events confirm completion before the tool returns a managed file attachment.",
        translations(
            locale(
                "ar-SA",
                summary = "نزّل عنوان HTTP(S) واحدًا عبر جلسة متصفح مُدارة وأعِد ملفًا محليًا."
            ),
            locale(
                "de-DE",
                summary = "Lädt eine HTTP(S)-URL über eine verwaltete Browser-Sitzung herunter und liefert ein lokales Artefakt."
            ),
            locale(
                "es-ES",
                summary = "Descarga una URL HTTP(S) a través de una sesión de navegador gestionada y devuelve un archivo local."
            ),
            locale(
                "fr-FR",
                summary = "Télécharge une URL HTTP(S) via une session de navigateur gérée et renvoie un artefact local."
            ),
            locale(
                "hi-IN",
                summary = "प्रबंधित ब्राउज़र सत्र के माध्यम से एक HTTP(S) URL डाउनलोड करता है और स्थानीय फ़ाइल लौटाता है।"
            ),
            locale(
                "ja-JP",
                summary = "管理されたブラウザーセッション経由で HTTP(S) URL を1件ダウンロードし、ローカル成果物を返します。"
            ),
            locale(
                "ko-KR",
                summary = "관리되는 브라우저 세션을 통해 HTTP(S) URL 하나를 다운로드하고 로컬 산출물을 반환합니다."
            ),
            locale(
                "pt-BR",
                summary = "Baixa uma URL HTTP(S) por meio de uma sessão de navegador gerenciada e retorna um artefato local."
            ),
            locale(
                "zh-CN",
                summary = "通过受管浏览器会话下载一个 HTTP(S) URL，并返回本地文件。"
            ),
            locale(
                "zh-TW",
                summary = "透過受管理瀏覽器工作階段下載一個 HTTP(S) URL，並傳回本機產物。"
            )
        )
    )]
    async fn browser_download(
        &self,
        context: &ToolInvokeContext<'_>,
        input: &BrowserDownloadInput,
    ) -> SdkResult<ToolInvokeOutput> {
        self.download_browser_file(context, input).await
    }

    #[tool(
        tags(network, interactive, mutate, filesystem),
        name = "upload",
        summary = "Set a browser file input using authorized workspace files or local attachments.",
        help = "Pass a CSS selector or snapshot ref for the file input and a list of local file paths. Workspace-relative paths resolve inside the current workspace. Select an element, then use the normal page action to submit the form if needed.",
        translations(locale(
            "zh-CN",
            summary = "将有读取权限的工作区文件或本地附件选入页面的文件输入框。"
        ))
    )]
    async fn browser_upload(
        &self,
        context: &ToolInvokeContext<'_>,
        input: &BrowserUploadInput,
    ) -> SdkResult<ToolInvokeOutput> {
        self.upload_browser_files(context, input).await
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, agena_plugin_sdk::ToolInput)]
#[input(
    trim("url", "preview_id", "context_id"),
    non_empty_if_present("url", "preview_id", "context_id")
)]
#[serde(deny_unknown_fields)]
struct BrowserOpenInput {
    /// Public HTTP(S) URL. Supply exactly one of url and preview_id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    url: Option<String>,
    /// Running preview owned by this workspace and Agena session. Use browser.list
    /// to discover IDs. Private URLs are never accepted through the url field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    preview_id: Option<String>,
    /// Chrome context from browser.contexts. Defaults to this conversation's private context.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[arg(max_chars = 128)]
    context_id: Option<String>,
    /// Prevent idle auto-close for this tab by holding a keep-alive lease until disabled or the tab closes.
    #[serde(default)]
    keep_alive: bool,
    #[serde(default = "default_browser_action_timeout_ms")]
    #[schemars(range(min = 1, max = 120000))]
    timeout_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, agena_plugin_sdk::ToolInput)]
#[serde(deny_unknown_fields)]
struct BrowserKeepAliveInput {
    /// Page ID returned by browser.open or browser.list. Supply exactly one of session_id or context_id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[arg(max_chars = 128)]
    session_id: Option<String>,
    /// Context ID returned by browser.contexts. Supply exactly one of session_id or context_id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[arg(max_chars = 128)]
    context_id: Option<String>,
    /// True to keep the tab/context alive and prevent idle auto-close; false to allow normal idle auto-close.
    keep_alive: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, agena_plugin_sdk::ToolInput)]
#[input(trim("session_id"), non_empty("session_id"))]
#[serde(deny_unknown_fields)]
struct BrowserSessionInput {
    session_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, agena_plugin_sdk::ToolInput)]
#[input(trim("session_id", "reason"), non_empty("session_id", "reason"))]
#[serde(deny_unknown_fields)]
struct BrowserTakeoverInput {
    /// Page ID returned by browser.open or browser.list.
    #[arg(max_chars = 128)]
    session_id: String,
    /// What the user needs to do in the browser.
    #[arg(max_chars = 300)]
    reason: String,
}

#[derive(
    Debug, Clone, Default, Serialize, Deserialize, JsonSchema, agena_plugin_sdk::ToolInput,
)]
#[input(trim("context_id"), non_empty_if_present("context_id"))]
#[serde(deny_unknown_fields)]
struct BrowserListInput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[arg(max_chars = 128)]
    context_id: Option<String>,
}

#[derive(
    Debug, Clone, Default, Serialize, Deserialize, JsonSchema, agena_plugin_sdk::ToolInput,
)]
#[serde(deny_unknown_fields)]
struct BrowserNoInput {}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum BrowserContextScope {
    #[default]
    Session,
    Workspace,
    Bot,
    Global,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, agena_plugin_sdk::ToolInput)]
#[input(trim("name"), non_empty("name"))]
#[serde(deny_unknown_fields)]
struct BrowserContextCreateInput {
    /// A name unique within the chosen scope. The same name and scope reuse the context.
    #[arg(max_chars = 128)]
    name: String,
    #[serde(default)]
    scope: BrowserContextScope,
    /// Persist cookies, logins, and website storage on disk across Agena restarts.
    #[serde(default = "default_persistent_context")]
    persistent: bool,
    /// Keep Chrome running while this context exists, even during inactivity.
    #[serde(default)]
    keep_alive: bool,
}

fn default_persistent_context() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, agena_plugin_sdk::ToolInput)]
#[input(trim("context_id"), non_empty("context_id"))]
#[serde(deny_unknown_fields)]
struct BrowserContextInput {
    #[arg(max_chars = 128)]
    context_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, agena_plugin_sdk::ToolInput)]
#[input(
    trim("session_id", "selector", "frame_id"),
    non_empty("session_id", "selector"),
    non_empty_if_present("frame_id")
)]
#[serde(deny_unknown_fields)]
struct BrowserClickInput {
    session_id: String,
    /// Use @eN from the latest browser snapshot or a CSS selector.
    #[arg(max_chars = 4096)]
    selector: String,
    /// Frame ID from browser.frames for a CSS selector. Refs can identify their own frame.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[arg(max_chars = 128)]
    frame_id: Option<String>,
    #[serde(default = "default_browser_action_timeout_ms")]
    #[schemars(range(min = 1, max = 120000))]
    timeout_ms: u64,
    /// Return the updated accessibility snapshot. Disable when the next action already has a selector.
    #[serde(default = "default_return_snapshot")]
    return_snapshot: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, agena_plugin_sdk::ToolInput)]
#[input(
    trim("session_id", "selector", "frame_id"),
    non_empty("session_id", "selector"),
    non_empty_if_present("frame_id")
)]
#[serde(deny_unknown_fields)]
struct BrowserTypeInput {
    session_id: String,
    /// Use @eN from the latest browser snapshot or a CSS selector.
    #[arg(max_chars = 4096)]
    selector: String,
    /// Frame ID from browser.frames for a CSS selector. Refs can identify their own frame.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[arg(max_chars = 128)]
    frame_id: Option<String>,
    #[arg(max_chars = 65536)]
    text: String,
    /// Press the real Enter key after filling the field.
    #[serde(default)]
    press_enter: bool,
    #[serde(default = "default_browser_action_timeout_ms")]
    #[schemars(range(min = 1, max = 120000))]
    timeout_ms: u64,
    /// Return the updated accessibility snapshot. Disable when the next action already has a selector.
    #[serde(default = "default_return_snapshot")]
    return_snapshot: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, agena_plugin_sdk::ToolInput)]
#[input(
    trim("session_id", "selector", "text", "url", "frame_id"),
    non_empty("session_id"),
    non_empty_if_present("selector", "text", "url", "frame_id")
)]
#[serde(deny_unknown_fields)]
struct BrowserWaitInput {
    session_id: String,
    /// CSS selector or @eN ref from the latest snapshot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[arg(max_chars = 4096)]
    selector: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[arg(max_chars = 4096)]
    text: Option<String>,
    /// Substring or wildcard pattern for the page or frame URL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[arg(max_chars = 4096)]
    url: Option<String>,
    /// Element state to wait for. Use with selector.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    state: Option<BrowserElementState>,
    /// Page readiness condition. Network idle applies to the whole page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    load_state: Option<BrowserLoadState>,
    /// Frame ID from browser.frames. Defaults to the main document.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[arg(max_chars = 128)]
    frame_id: Option<String>,
    #[serde(default = "default_browser_action_timeout_ms")]
    #[schemars(range(min = 1, max = 120000))]
    timeout_ms: u64,
    /// Return the updated accessibility snapshot. Disable when the next action already has a selector.
    #[serde(default = "default_return_snapshot")]
    return_snapshot: bool,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum BrowserElementState {
    Visible,
    Hidden,
    Attached,
    Detached,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum BrowserLoadState {
    DomContentLoaded,
    Load,
    NetworkIdle,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, agena_plugin_sdk::ToolInput)]
#[input(trim("session_id", "path"), non_empty("session_id"))]
#[serde(deny_unknown_fields)]
struct BrowserScreenshotInput {
    session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    path: Option<String>,
    #[serde(default)]
    full_page: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, agena_plugin_sdk::ToolInput)]
#[input(
    trim("session_id", "url", "selector", "frame_id"),
    non_empty("session_id"),
    non_empty_if_present("url", "selector", "frame_id")
)]
#[serde(deny_unknown_fields)]
struct BrowserDownloadInput {
    /// Existing managed browser page to use for the navigation. Its browser
    /// profile (for example, authenticated cookies) remains intact.
    session_id: String,
    /// Navigate to this HTTP(S) download URL. Supply url or selector.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[arg(max_chars = 8192)]
    url: Option<String>,
    /// Click this CSS selector or snapshot @ref after Chrome starts listening for a download.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[arg(max_chars = 4096)]
    selector: Option<String>,
    /// Optional frame for selector. Discover it with browser.frames.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[arg(max_chars = 128)]
    frame_id: Option<String>,
    #[serde(default = "default_browser_action_timeout_ms")]
    #[schemars(range(min = 1, max = 120000))]
    timeout_ms: u64,
}

const fn default_browser_action_timeout_ms() -> u64 {
    30_000
}

fn browser_artifacts_root(context: &ToolInvokeContext<'_>, project: &Path) -> PathBuf {
    let layout = agena_storage_layout::StorageLayout::current();
    if context.is_global() {
        layout.session_artifacts_dir(context.session_id)
    } else {
        layout.artifacts_dir(project)
    }
}

fn log_secondary_plugin_failure(operation: &str, error: &PluginError) {
    tracing::warn!(
        operation,
        diagnostic = %error.diagnostic_message(),
        "secondary browser plugin operation failed"
    );
}

#[cfg(test)]
mod manifest_validation_tests {
    use super::*;
    use agena_plugin_host::sdk::{Plugin as _, PluginKey};

    #[test]
    fn browser_plugin_manifest_and_settings_validate_cleanly() {
        let plugin = BrowserPlugin::new();
        let manifest = plugin.manifest();
        let key: PluginKey = BROWSER_PLUGIN_ID.parse().expect("valid plugin key");

        for tool in &manifest.tools {
            if let Err(err) = agena_plugin_host::registry::validate_tool_definition(&key, tool) {
                panic!("tool `{}` failed validation: {err}", tool.name);
            }
        }
        if let Some(settings) = &manifest.settings {
            let network_node = match &settings.root.kind {
                agena_plugin_host::sdk::SettingsNodeKind::Object { fields } => fields
                    .iter()
                    .find(|field| field.id == "network")
                    .expect("network field present in settings contract"),
                other => panic!("expected root object settings contract, got {other:?}"),
            };
            assert!(
                matches!(
                    network_node.kind,
                    agena_plugin_host::sdk::SettingsNodeKind::Object { .. }
                ),
                "network setting must be a structured Object form, not raw JSON: {:?}",
                network_node.kind
            );
            for sample in [
                serde_json::json!({}),
                serde_json::json!({ "mxc_sandbox": true, "network": null }),
                serde_json::json!({
                    "mxc_sandbox": true,
                    "network": {
                        "default": "allow",
                        "inbound": "deny",
                        "hostLoopback": "deny",
                        "allow": [{ "to": "*", "protocol": "tcp", "ports": ["443", "8000-8080"] }],
                        "deny": [{ "to": "10.0.0.0/8" }]
                    }
                }),
            ] {
                settings.validate_value(&sample).unwrap_or_else(|err| {
                    panic!("settings {sample} failed contract validation: {err}")
                });
                BrowserConfig::parse(sample.clone()).unwrap_or_else(|err| {
                    panic!("BrowserConfig::parse failed for {sample}: {err}")
                });
            }
        }
        let serialized = serde_json::to_value(&manifest).expect("serialize manifest");
        let _roundtrip: agena_plugin_host::sdk::PluginManifest =
            serde_json::from_value(serialized).expect("deserialize manifest");
    }
}
