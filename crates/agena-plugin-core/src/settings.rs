//! `agena.settings` plugin: inspect and edit Agena's layered `agena.json` files.

mod redaction;

use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock, RwLock},
};

use agena_macros::ToolInput;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;

use agena_plugin_host::sdk::host_api::{HostClient, HostConfigReloadRequestResponse};
use agena_plugin_host::sdk::{Result as SdkResult, ToolInvokeOutput, ToolTag};
use agena_plugin_host::{PluginError, PluginHost};
use agena_runtime_config::{
    ConfigError, ConfigSettingsDeleteInput, ConfigSettingsEditOptions, ConfigSettingsEditResponse,
    ConfigSettingsLayer, ConfigSettingsListResponse, ConfigSettingsPatchInput,
    ConfigSettingsPathInput, ConfigSettingsReadResponse, ConfigSettingsSetInput,
    ConfigSettingsSource, ProcessEnvironment, RuntimeConfigSettingsError,
    config_error_to_settings_error, delete_runtime_file_setting, list_json_path,
    patch_runtime_file_settings, read_file_setting, set_runtime_file_setting,
    settings_error_to_config_error, validate_layered_config_text, validate_layered_file_settings,
};
use agena_runtime_plugins::plugin_slot::current_plugin_host;

/// Canonical plugin ID for the bundled settings plugin (`agena.settings`).
pub const SETTINGS_PLUGIN_ID: &str = "agena.settings";

/// Built-in plugin for inspecting, validating, and editing Agena's layered
/// global and workspace `agena.json` settings.
pub struct SettingsPlugin {
    host: RwLock<Option<Arc<dyn HostClient>>>,
    config: OnceLock<SettingsPluginConfig>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum SettingsScope {
    Config,
    Meta,
}

/// Selects the persisted config file to read or mutate. `global` is the
/// user-level `~/agena/agena.json`; `workspace` is
/// `<workspace_root>/.agena/agena.json`.
type SettingsLayer = ConfigSettingsLayer;

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, Default)]
#[serde(default, deny_unknown_fields)]
struct SettingsPluginConfig {
    reads: SettingsReadDefaultsConfig,
    edits: SettingsEditDefaultsConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
struct SettingsReadDefaultsConfig {
    source: ConfigSettingsSource,
    file_layer: SettingsLayer,
    effective_scope: SettingsScope,
    list_recursive: bool,
}

impl Default for SettingsReadDefaultsConfig {
    fn default() -> Self {
        Self {
            source: ConfigSettingsSource::Effective,
            file_layer: SettingsLayer::Global,
            effective_scope: SettingsScope::Config,
            list_recursive: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
struct SettingsEditDefaultsConfig {
    file_layer: SettingsLayer,
    validate_by_default: bool,
    reload_after_write: bool,
}

impl Default for SettingsEditDefaultsConfig {
    fn default() -> Self {
        Self {
            file_layer: SettingsLayer::Global,
            validate_by_default: true,
            reload_after_write: true,
        }
    }
}

fn settings_plugin_metadata() -> &'static [(&'static str, &'static str, &'static str)] {
    &[
        (
            "",
            "Settings Plugin Config",
            "Default read and edit behavior for the agena.settings plugin.",
        ),
        (
            "/reads",
            "Reads",
            "Defaults applied when reading or listing settings through settings.",
        ),
        (
            "/reads/source",
            "Default Source",
            "Which settings source is used when get/list calls omit source.",
        ),
        (
            "/reads/file_layer",
            "Default Read Layer",
            "Which persisted config file is read when source=file and layer is omitted.",
        ),
        (
            "/reads/effective_scope",
            "Effective Scope",
            "Which branch of the effective settings snapshot is read when source=effective and scope is omitted.",
        ),
        (
            "/reads/list_recursive",
            "List Recursively",
            "Whether list calls recurse into nested structures when recursive is omitted.",
        ),
        (
            "/edits",
            "Edits",
            "Defaults applied when mutating agena.json through set, delete, or patch.",
        ),
        (
            "/edits/file_layer",
            "Default Edit Layer",
            "Which persisted config file is edited when layer is omitted.",
        ),
        (
            "/edits/validate_by_default",
            "Validate by Default",
            "Runs config validation unless the caller explicitly disables it.",
        ),
        (
            "/edits/reload_after_write",
            "Reload After Write",
            "Reloads the active runtime configuration after a successful write unless the caller overrides it.",
        ),
    ]
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, ToolInput, Default)]
#[input(trim("path"))]
#[serde(default, deny_unknown_fields)]
struct SettingsGetToolInput {
    path: Option<String>,
    scope: Option<SettingsScope>,
    source: Option<ConfigSettingsSource>,
    layer: Option<SettingsLayer>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, ToolInput, Default)]
#[input(trim("path"))]
#[serde(default, deny_unknown_fields)]
struct SettingsListToolInput {
    path: Option<String>,
    scope: Option<SettingsScope>,
    source: Option<ConfigSettingsSource>,
    layer: Option<SettingsLayer>,
    recursive: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, ToolInput, Default)]
#[input(trim("path"))]
#[serde(default, deny_unknown_fields)]
struct SettingsInspectToolInput {
    path: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, ToolInput, Default)]
#[serde(default, deny_unknown_fields)]
struct SettingsValidateToolInput {
    layer: Option<SettingsLayer>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, ToolInput)]
#[input(trim("path"), non_empty("path"))]
#[serde(deny_unknown_fields)]
struct SettingsSetToolInput {
    #[serde(default)]
    expected_revision: Option<String>,
    path: String,
    value: JsonValue,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    layer: Option<SettingsLayer>,
    #[serde(default)]
    dry_run: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    validate: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reload: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, ToolInput)]
#[input(trim("path"), non_empty("path"))]
#[serde(deny_unknown_fields)]
struct SettingsDeleteToolInput {
    #[serde(default)]
    expected_revision: Option<String>,
    path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    layer: Option<SettingsLayer>,
    #[serde(default)]
    dry_run: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    validate: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reload: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, ToolInput)]
#[input(trim("path"))]
#[serde(deny_unknown_fields)]
struct SettingsPatchToolInput {
    #[serde(default)]
    expected_revision: Option<String>,
    #[serde(default)]
    path: Option<String>,
    changes: JsonValue,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    layer: Option<SettingsLayer>,
    #[serde(default)]
    dry_run: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    validate: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reload: Option<bool>,
}

enum SettingsEdit {
    Set {
        path: String,
        value: JsonValue,
    },
    Delete {
        path: String,
    },
    Patch {
        path: Option<String>,
        changes: JsonValue,
    },
}

impl SettingsEdit {
    fn path(&self) -> Option<&str> {
        match self {
            Self::Set { path, .. } | Self::Delete { path } => Some(path),
            Self::Patch { path, .. } => path.as_deref(),
        }
    }

    fn copy(&self) -> EditCopy {
        let (title, text) = match self {
            Self::Set { .. } => ("Settings updated", "Updated settings value."),
            Self::Delete { .. } => ("Settings deleted", "Deleted settings value."),
            Self::Patch { .. } => ("Settings patched", "Patched settings."),
        };
        EditCopy { title, text }
    }
}

struct EditCopy {
    title: &'static str,
    text: &'static str,
}

#[derive(Debug, Clone)]
struct SettingsConfigMeta {
    global_path: PathBuf,
    global_found: bool,
    workspace_path: PathBuf,
    workspace_found: bool,
    applied_layers: JsonValue,
}

impl SettingsConfigMeta {
    fn from_value(meta: &JsonValue) -> SdkResult<Self> {
        let mut applied_layers = meta
            .get("applied_layers")
            .cloned()
            .unwrap_or_else(|| JsonValue::Array(Vec::new()));
        redaction::redact_value(&mut applied_layers, None, false);
        Ok(Self {
            global_path: required_meta_path(meta, "config_path")?,
            global_found: meta
                .get("config_found")
                .and_then(JsonValue::as_bool)
                .unwrap_or(false),
            workspace_path: required_meta_path(meta, "project_config_path")?,
            workspace_found: meta
                .get("project_config_found")
                .and_then(JsonValue::as_bool)
                .unwrap_or(false),
            applied_layers,
        })
    }

    fn file(&self, layer: SettingsLayer) -> (&PathBuf, bool) {
        match layer {
            SettingsLayer::Global => (&self.global_path, self.global_found),
            SettingsLayer::Workspace => (&self.workspace_path, self.workspace_found),
        }
    }
}

#[derive(Debug, Serialize)]
struct SettingsInspectFileValue {
    layer: SettingsLayer,
    config_path: PathBuf,
    config_found: bool,
    path: Option<String>,
    defined: bool,
    value: JsonValue,
}

#[derive(Debug, Serialize)]
struct SettingsInspectResponse {
    path: Option<String>,
    global: SettingsInspectFileValue,
    workspace: SettingsInspectFileValue,
    effective: JsonValue,
    applied_layers: JsonValue,
}

#[agena_plugin_host::sdk::agena_plugin(
    namespace = "agena",
    name = "settings",
    version = env!("CARGO_PKG_VERSION"),
    display_name = "Settings",
    icon = agena_plugin_support::icons::settings(),
    authors = ["canxin121"],
    help = "Use whenever inspecting or modifying Agena's global or workspace agena.json settings (models, providers, plugins, policies, and preferences). Prefer this over editing agena.json directly with agena.fs so the runtime settings service validates schema, merges effective scope, and applies changes safely.",
    tags(agena_plugin_host::sdk::ToolTag::Query, agena_plugin_host::sdk::ToolTag::Custom("configuration".to_owned())),
    summary = "Inspect and safely update Agena's global and workspace agena.json settings with runtime validation.",
    translations(
        locale("zh-CN", summary = "查看并安全修改 Agena 的全局与工作区 agena.json 配置（带运行时校验）。", help = "用于查询或修改 Agena 全局及工作区 agena.json 配置（模型、插件、权限策略与偏好）。优先使用本插件而非直接用 agena.fs 编辑配置文件，以便运行时服务校验格式并正确解析生效范围。"),
        locale("zh-TW", summary = "檢視並編輯 Agena 的全域與工作區 agena.json 設定。"),
        locale("ja-JP", summary = "Agena のグローバルおよびワークスペースの agena.json 設定を確認・編集します。"),
        locale("ko-KR", summary = "Agena의 전역 및 작업 공간 agena.json 설정을 확인하고 편집합니다."),
        locale("fr-FR", summary = "Consulter et modifier les paramètres agena.json globaux et de l’espace de travail."),
        locale("de-DE", summary = "Globale und arbeitsbereichsbezogene agena.json-Einstellungen von Agena prüfen und bearbeiten."),
        locale("es-ES", summary = "Consulta y edita la configuración global y del espacio de trabajo en agena.json."),
        locale("hi-IN", summary = "Agena की वैश्विक और वर्कस्पेस agena.json सेटिंग देखें और संपादित करें।"),
        locale("ar-SA", summary = "افحص إعدادات agena.json العامة والخاصة بمساحة العمل في Agena وعدّلها."),
        locale("pt-BR", summary = "Consulte e edite as configurações globais e do espaço de trabalho no agena.json do Agena.")
    ),
    settings = SettingsPluginConfig,
    settings_default = default,
    settings_metadata = settings_plugin_metadata(),
)]
impl SettingsPlugin {
    /// Creates a new `SettingsPlugin` instance.
    pub fn new() -> Self {
        Self {
            host: RwLock::new(None),
            config: OnceLock::new(),
        }
    }

    #[hook(
        init,
        summary = "Load settings management",
        help = "Validates plugin settings and initializes the host-backed settings service.",
        translations(
            locale(
                "zh-CN",
                summary = "初始化设置管理",
                help = "准备设置管理功能并连接所需的 Host 服务。"
            ),
            locale(
                "zh-TW",
                summary = "初始化設定管理",
                help = "準備設定管理功能並連接所需的 Host 服務。"
            ),
            locale(
                "fr-FR",
                summary = "Initialiser la gestion des paramètres",
                help = "Prépare la gestion des paramètres et connecte les services hôtes nécessaires."
            ),
            locale(
                "es-ES",
                summary = "Inicializar la gestión de ajustes",
                help = "Prepara la gestión de ajustes y conecta los servicios del host necesarios."
            ),
            locale(
                "pt-BR",
                summary = "Inicializar a gestão de configurações",
                help = "Prepara a gestão de configurações e conecta os serviços necessários do host."
            ),
            locale(
                "de-DE",
                summary = "Die Einstellungsverwaltung initialisieren",
                help = "Bereitet die Einstellungsverwaltung vor und verbindet die erforderlichen Host-Dienste."
            ),
            locale(
                "ja-JP",
                summary = "設定管理を初期化",
                help = "必要なホストサービスに接続し、設定管理を利用できるようにします。"
            ),
            locale(
                "ko-KR",
                summary = "설정 관리 초기화",
                help = "필요한 호스트 서비스에 연결하고 설정 관리 기능을 준비합니다."
            ),
            locale(
                "hi-IN",
                summary = "सेटिंग प्रबंधन प्रारंभ करें",
                help = "“सेटिंग प्रबंधन” के लिए ज़रूरी होस्ट सेवाओं से जुड़कर संबंधित कार्यक्षमता तैयार करता है।"
            ),
            locale(
                "ar-SA",
                summary = "تهيئة إدارة الإعدادات",
                help = "يُعِدّ إدارة الإعدادات ويربط خدمات المضيف اللازمة."
            )
        )
    )]
    async fn init(
        &self,
        ctx: agena_plugin_host::sdk::InitContext,
        host: Arc<dyn HostClient>,
    ) -> SdkResult<agena_plugin_host::sdk::InitOutcome> {
        let config = agena_plugin_host::sdk::macro_support::parse_defaulted_settings(
            ctx.settings,
            "invalid settings plugin config",
        )?;
        self.config
            .set(config)
            .map_err(|_| PluginError::internal("settings plugin config already initialized"))?;
        *self
            .host
            .write()
            .map_err(|_| PluginError::internal("settings plugin host lock poisoned"))? = Some(host);
        Ok(agena_plugin_host::sdk::InitOutcome::ack(
            agena_plugin_host::sdk::Plugin::manifest(self),
        ))
    }

    fn host(&self) -> SdkResult<Arc<dyn HostClient>> {
        self.host
            .read()
            .map_err(|_| PluginError::internal("settings plugin host lock poisoned"))?
            .clone()
            .ok_or_else(|| PluginError::internal("settings plugin invoked before init"))
    }

    fn config(&self) -> SdkResult<&SettingsPluginConfig> {
        self.config
            .get()
            .ok_or_else(|| PluginError::internal("settings plugin invoked before init"))
    }

    fn read_source(
        &self,
        requested: Option<ConfigSettingsSource>,
    ) -> SdkResult<ConfigSettingsSource> {
        Ok(requested.unwrap_or(self.config()?.reads.source))
    }

    fn read_layer(&self, requested: Option<SettingsLayer>) -> SdkResult<SettingsLayer> {
        Ok(requested.unwrap_or(self.config()?.reads.file_layer))
    }

    fn edit_layer(&self, requested: Option<SettingsLayer>) -> SdkResult<SettingsLayer> {
        Ok(requested.unwrap_or(self.config()?.edits.file_layer))
    }

    fn effective_scope(
        &self,
        requested: Option<SettingsScope>,
        source: ConfigSettingsSource,
    ) -> SdkResult<Option<SettingsScope>> {
        Ok(match source {
            ConfigSettingsSource::Effective => {
                Some(requested.unwrap_or(self.config()?.reads.effective_scope))
            }
            ConfigSettingsSource::File => requested,
        })
    }

    fn edit_options(
        &self,
        dry_run: bool,
        validate: Option<bool>,
        reload: Option<bool>,
    ) -> SdkResult<ConfigSettingsEditOptions> {
        let config = self.config()?;
        Ok(ConfigSettingsEditOptions {
            expected_revision: None,
            dry_run,
            validate: validate.unwrap_or(config.edits.validate_by_default),
            reload: reload.unwrap_or(config.edits.reload_after_write),
        })
    }

    async fn require_file(
        &self,
        path: &std::path::Path,
        kind: agena_domain::PathKind,
    ) -> SdkResult<()> {
        agena_plugin_support::permissions::require_path(
            self.host()?.as_ref(),
            kind,
            &path.to_string_lossy(),
        )
        .await
    }

    async fn require_layers(
        &self,
        meta: &SettingsConfigMeta,
        write: Option<SettingsLayer>,
    ) -> SdkResult<()> {
        // Validation merges both layers, even when only one is edited.
        for layer in [SettingsLayer::Global, SettingsLayer::Workspace] {
            self.require_file(meta.file(layer).0, agena_domain::PathKind::Read)
                .await?;
        }
        if let Some(layer) = write {
            self.require_file(meta.file(layer).0, agena_domain::PathKind::Write)
                .await?;
        }
        Ok(())
    }

    async fn config_meta(&self) -> SdkResult<SettingsConfigMeta> {
        let host = self.host()?;
        let meta = host.read_config(Some("meta".to_string())).await?;
        SettingsConfigMeta::from_value(&meta)
    }

    async fn effective_document(&self, registry: Option<&PluginHost>) -> SdkResult<JsonValue> {
        let mut document = self.host()?.read_config(None).await?;
        if let Some(config) = document.get_mut("config") {
            redaction::redact_config(config, registry);
        }
        if let Some(meta) = document.get_mut("meta") {
            redaction::redact_value(meta, None, false);
        }
        Ok(document)
    }

    #[tool(
        summary = "Read the effective and layered value of one agena.json setting path.",
        help = "Use `source=file` with `layer=global|workspace` for persisted values. Effective reads merge both files plus environment and CLI layers; prefer explicit `scope=config|meta` with a relative path.",
        translations(
            locale(
                "zh-CN",
                summary = "读取一个设置路径。",
                help = "读取持久化值时使用 `source=file` 和 `layer=global|workspace`。effective 读取会合并两个配置文件以及环境变量和命令行层；请优先通过相对路径明确指定 `scope=config|meta`。"
            ),
            locale(
                "zh-TW",
                summary = "讀取一個設定路徑。",
                help = "讀取持久化值時使用 `source=file` 與 `layer=global|workspace`。effective 讀取會合併兩個設定檔，以及環境變數和命令列層；請優先使用相對路徑明確指定 `scope=config|meta`。"
            ),
            locale(
                "ja-JP",
                summary = "設定パスを 1 つ読み取ります。",
                help = "永続化された値には `source=file` と `layer=global|workspace` を指定します。effective は両方の設定ファイルに環境変数と CLI の値を重ねて返します。相対パスで `scope=config|meta` を明示してください。"
            ),
            locale(
                "ko-KR",
                summary = "설정 경로 하나를 읽습니다.",
                help = "저장된 값을 읽으려면 `source=file`, `layer=global|workspace`를 사용하세요. effective 조회는 두 설정 파일과 환경 변수·CLI 계층을 병합합니다. 상대 경로와 함께 `scope=config|meta`를 명시하는 편이 좋습니다."
            ),
            locale(
                "fr-FR",
                summary = "Lire un chemin de configuration.",
                help = "Pour les valeurs enregistrées, utilisez `source=file` avec `layer=global|workspace`. Une lecture effective fusionne les deux fichiers, l’environnement et la ligne de commande. Précisez de préférence `scope=config|meta` avec un chemin relatif."
            ),
            locale(
                "de-DE",
                summary = "Einen Einstellungspfad lesen.",
                help = "Für gespeicherte Werte verwenden Sie `source=file` mit `layer=global|workspace`. Effektive Werte führen beide Dateien sowie Umgebungs- und CLI-Einstellungen zusammen. Geben Sie vorzugsweise `scope=config|meta` und einen relativen Pfad an."
            ),
            locale(
                "es-ES",
                summary = "Lee una ruta de configuración.",
                help = "Para valores guardados, usa `source=file` con `layer=global|workspace`. La lectura effective combina ambos archivos y las capas de entorno y CLI. Es preferible indicar `scope=config|meta` con una ruta relativa."
            ),
            locale(
                "hi-IN",
                summary = "एक सेटिंग पथ पढ़ें।",
                help = "सहेजे गए मान के लिए `source=file` और `layer=global|workspace` दें। effective रीड दोनों फ़ाइलों के साथ environment और CLI स्तरों को मिलाता है। सापेक्ष पथ के साथ `scope=config|meta` स्पष्ट रूप से देना बेहतर है।"
            ),
            locale(
                "ar-SA",
                summary = "اقرأ مسار إعداد واحدًا.",
                help = "للقيم المحفوظة استخدم `source=file` مع `layer=global|workspace`. تدمج القراءة الفعلية الملفين وطبقتي البيئة وسطر الأوامر. يُفضّل تحديد `scope=config|meta` صراحةً مع مسار نسبي."
            ),
            locale(
                "pt-BR",
                summary = "Leia um caminho de configuração.",
                help = "Para valores persistidos, use `source=file` com `layer=global|workspace`. A leitura effective combina os dois arquivos e as camadas de ambiente e CLI. Prefira indicar `scope=config|meta` explicitamente com um caminho relativo."
            )
        ),
        tags(
            ToolTag::Query,
            ToolTag::Discovery,
            ToolTag::Filesystem,
            settings_tag(),
            settings_read_tag()
        )
    )]
    async fn get(&self, input: SettingsGetToolInput) -> SdkResult<ToolInvokeOutput> {
        let meta = self.config_meta().await?;
        let source = self.read_source(input.source)?;
        let layer = self.read_layer(input.layer)?;
        let scope = self.effective_scope(input.scope, source)?;
        let registry = current_plugin_host();
        let response = match source {
            ConfigSettingsSource::File => {
                if scope == Some(SettingsScope::Meta) {
                    return Err(PluginError::invalid_params(
                        "settings get with source=file does not support scope=meta",
                    ));
                }
                let (config_path, _) = meta.file(layer);
                self.require_file(config_path, agena_domain::PathKind::Read)
                    .await?;
                let config_path = config_path.clone();
                crate::blocking::run("settings file read", move || {
                    read_projected_file(config_path, input.path, registry.as_deref())
                })
                .await?
            }
            ConfigSettingsSource::Effective => {
                let path = resolve_effective_settings_path(scope, input.path.as_deref())?;
                let document = self.effective_document(registry.as_deref()).await?;
                let (config_path, config_found) = meta.file(SettingsLayer::Global);
                ConfigSettingsReadResponse {
                    revision: None,
                    value: project(&document, path.as_deref())?,
                    config_path: config_path.clone(),
                    config_found,
                    source,
                    path: input.path,
                    has_override: None,
                    override_path: None,
                    requires_group_reset: None,
                    default_value: None,
                    layer_value: None,
                    inherited_value: None,
                }
            }
        };
        output_with_layer(
            "Settings value",
            "Read settings value.",
            &response,
            (source == ConfigSettingsSource::File).then_some(layer),
        )
    }

    #[tool(
        summary = "List available agena.json configuration paths, schemas, and effective scopes.",
        translations(
            locale("zh-CN", summary = "列出设置路径。"),
            locale("zh-TW", summary = "列出設定路徑。"),
            locale("ja-JP", summary = "設定パスを一覧表示します。"),
            locale("ko-KR", summary = "설정 경로를 나열합니다."),
            locale("fr-FR", summary = "Lister les chemins de configuration."),
            locale("de-DE", summary = "Einstellungspfade auflisten."),
            locale("es-ES", summary = "Enumera las rutas de configuración."),
            locale("hi-IN", summary = "सेटिंग पथ की सूची दें।"),
            locale("ar-SA", summary = "اعرض مسارات الإعدادات."),
            locale("pt-BR", summary = "Liste os caminhos de configuração.")
        ),
        tags(
            ToolTag::Query,
            ToolTag::Discovery,
            ToolTag::Filesystem,
            settings_tag(),
            settings_read_tag()
        )
    )]
    async fn list(&self, input: SettingsListToolInput) -> SdkResult<ToolInvokeOutput> {
        let meta = self.config_meta().await?;
        let source = self.read_source(input.source)?;
        let layer = self.read_layer(input.layer)?;
        let scope = self.effective_scope(input.scope, source)?;
        let recursive = input
            .recursive
            .unwrap_or(self.config()?.reads.list_recursive);
        let registry = current_plugin_host();
        let response = match source {
            ConfigSettingsSource::File => {
                if scope == Some(SettingsScope::Meta) {
                    return Err(PluginError::invalid_params(
                        "settings list with source=file does not support scope=meta",
                    ));
                }
                let (config_path, _) = meta.file(layer);
                self.require_file(config_path, agena_domain::PathKind::Read)
                    .await?;
                let config_path = config_path.clone();
                crate::blocking::run("settings file list", move || {
                    let mut file = read_document(config_path)?;
                    redaction::redact_config(&mut file.value, registry.as_deref());
                    let items = list_json_path(&file.value, input.path.as_deref(), recursive)
                        .map_err(map_err)?;
                    Ok(ConfigSettingsListResponse {
                        revision: file.revision,
                        config_path: file.config_path,
                        config_found: file.config_found,
                        source,
                        path: input.path,
                        items,
                    })
                })
                .await?
            }
            ConfigSettingsSource::Effective => {
                let path = resolve_effective_settings_path(scope, input.path.as_deref())?;
                let document = self.effective_document(registry.as_deref()).await?;
                let items =
                    list_json_path(&document, path.as_deref(), recursive).map_err(map_err)?;
                let (config_path, config_found) = meta.file(SettingsLayer::Global);
                ConfigSettingsListResponse {
                    revision: None,
                    config_path: config_path.clone(),
                    config_found,
                    source,
                    path: input.path,
                    items,
                }
            }
        };
        let count = response.items.len();
        output_with_layer(
            "Settings items",
            format!(
                "Listed {count} settings item{}.",
                if count == 1 { "" } else { "s" }
            ),
            &response,
            (source == ConfigSettingsSource::File).then_some(layer),
        )
    }

    #[tool(
        summary = "Inspect a setting across every config layer.",
        help = "Returns the persisted global value, persisted workspace value, effective merged value, source file paths, and applied-layer metadata. Secret values are always redacted.",
        translations(
            locale(
                "zh-CN",
                summary = "查看某项设置在所有配置层中的取值。",
                help = "返回已保存的全局值、工作区值、合并后的生效值、来源文件路径和应用层元数据。秘密值始终会脱敏。"
            ),
            locale(
                "zh-TW",
                summary = "檢視某項設定在所有設定層中的值。",
                help = "回傳已儲存的全域值、工作區值、合併後的生效值、來源檔案路徑與套用層中繼資料。機密值一律會遮蔽。"
            ),
            locale(
                "ja-JP",
                summary = "設定値をすべての構成レイヤーで確認します。",
                help = "保存済みのグローバル値、ワークスペース値、統合後の有効値、参照元ファイルのパス、適用レイヤーの情報を返します。秘密値は常に伏せられます。"
            ),
            locale(
                "ko-KR",
                summary = "모든 설정 계층에서 설정 값을 확인합니다.",
                help = "저장된 전역 값과 작업 공간 값, 병합된 유효 값, 원본 파일 경로, 적용된 계층 정보를 반환합니다. 비밀 값은 항상 가려집니다."
            ),
            locale(
                "fr-FR",
                summary = "Examiner une valeur dans toutes les couches de configuration.",
                help = "Renvoie les valeurs globales et d’espace de travail enregistrées, la valeur effective fusionnée, les chemins des fichiers source et les métadonnées des couches appliquées. Les secrets sont toujours masqués."
            ),
            locale(
                "de-DE",
                summary = "Eine Einstellung über alle Konfigurationsebenen hinweg prüfen.",
                help = "Liefert den gespeicherten globalen und Workspace-Wert, den zusammengeführten effektiven Wert, Quellpfade und Metadaten der angewendeten Ebenen. Geheimnisse werden immer ausgeblendet."
            ),
            locale(
                "es-ES",
                summary = "Inspecciona un ajuste en todas las capas de configuración.",
                help = "Devuelve el valor global guardado, el valor del espacio de trabajo, el valor efectivo combinado, las rutas de los archivos de origen y los metadatos de las capas aplicadas. Los secretos siempre se ocultan."
            ),
            locale(
                "hi-IN",
                summary = "हर कॉन्फ़िगरेशन स्तर में सेटिंग देखें।",
                help = "सहेजा गया वैश्विक मान, कार्यक्षेत्र मान, मिला हुआ प्रभावी मान, स्रोत फ़ाइल पथ और लागू स्तरों का मेटाडेटा लौटाता है। गोपनीय मान हमेशा छिपाए जाते हैं।"
            ),
            locale(
                "ar-SA",
                summary = "افحص إعدادًا عبر جميع طبقات التكوين.",
                help = "يعرض القيمة العامة المحفوظة وقيمة مساحة العمل والقيمة الفعلية المدمجة ومسارات ملفات المصدر وبيانات الطبقات المطبقة. تُحجب القيم السرية دائمًا."
            ),
            locale(
                "pt-BR",
                summary = "Inspecione uma configuração em todas as camadas.",
                help = "Retorna o valor global salvo, o valor do espaço de trabalho, o valor efetivo combinado, os caminhos dos arquivos de origem e os metadados das camadas aplicadas. Valores secretos são sempre ocultados."
            )
        ),
        tags(
            ToolTag::Query,
            ToolTag::Discovery,
            ToolTag::Filesystem,
            settings_tag(),
            settings_read_tag()
        )
    )]
    async fn inspect(&self, input: SettingsInspectToolInput) -> SdkResult<ToolInvokeOutput> {
        let meta = self.config_meta().await?;
        self.require_layers(&meta, None).await?;
        let registry = current_plugin_host();
        let effective_path =
            resolve_effective_settings_path(Some(SettingsScope::Config), input.path.as_deref())?;
        let effective = project(
            &self.effective_document(registry.as_deref()).await?,
            effective_path.as_deref(),
        )?;
        let path = input.path.clone();
        let response = crate::blocking::run("settings inspection", move || {
            Ok(SettingsInspectResponse {
                global: inspect_file_value(
                    meta.global_path,
                    SettingsLayer::Global,
                    path.clone(),
                    registry.as_deref(),
                )?,
                workspace: inspect_file_value(
                    meta.workspace_path,
                    SettingsLayer::Workspace,
                    path.clone(),
                    registry.as_deref(),
                )?,
                path,
                effective,
                applied_layers: meta.applied_layers,
            })
        })
        .await?;
        output(
            "Settings inspection",
            "Inspected global, workspace, and effective settings values.",
            &response,
        )
    }

    #[tool(
        summary = "Set one validated agena.json setting value in the chosen global or workspace scope.",
        help = "Writes the global or workspace config selected by `layer` and validates the combined layered configuration. Use `dry_run=true` to preview without writing; dry runs request read permission for both config files instead of write permission.",
        translations(
            locale(
                "zh-CN",
                summary = "设置一个配置值。",
                help = "写入 `layer` 指定的全局或工作区配置，并校验合并后的分层配置。使用 `dry_run=true` 可只预览不写入；此时会请求读取两个配置文件的权限，而不是写权限。"
            ),
            locale(
                "zh-TW",
                summary = "設定一個設定值。",
                help = "寫入 `layer` 指定的全域或工作區設定，並驗證合併後的分層設定。使用 `dry_run=true` 可預覽而不寫入；此時會要求讀取兩個設定檔的權限，而非寫入權限。"
            ),
            locale(
                "ja-JP",
                summary = "設定値を 1 つ書き込みます。",
                help = "`layer` で選んだグローバルまたはワークスペース設定を書き込み、統合後の構成を検証します。`dry_run=true` なら書き込まずに確認でき、その場合は両方の設定ファイルへの読み取り権限を求めます。"
            ),
            locale(
                "ko-KR",
                summary = "설정 값 하나를 지정합니다.",
                help = "`layer`로 선택한 전역 또는 작업 공간 설정을 쓰고 병합된 구성을 검증합니다. `dry_run=true`로 쓰지 않고 미리 볼 수 있으며, 이때는 쓰기 대신 두 설정 파일에 대한 읽기 권한을 요청합니다."
            ),
            locale(
                "fr-FR",
                summary = "Définir une valeur de configuration.",
                help = "Écrit dans la configuration globale ou d’espace de travail choisie par `layer`, puis valide l’ensemble fusionné. `dry_run=true` permet de prévisualiser sans écrire ; il demande alors l’accès en lecture aux deux fichiers plutôt qu’un accès en écriture."
            ),
            locale(
                "de-DE",
                summary = "Einen Einstellungswert setzen.",
                help = "Schreibt in die mit `layer` gewählte globale oder Workspace-Konfiguration und validiert die zusammengeführte Konfiguration. Mit `dry_run=true` wird nur eine Vorschau erstellt; dafür werden Leserechte auf beide Dateien statt Schreibrechte angefordert."
            ),
            locale(
                "es-ES",
                summary = "Establece un valor de configuración.",
                help = "Escribe en la configuración global o del espacio de trabajo indicada por `layer` y valida la configuración combinada. Con `dry_run=true` puedes previsualizar sin escribir; se solicita permiso de lectura para ambos archivos en lugar de permiso de escritura."
            ),
            locale(
                "hi-IN",
                summary = "एक सेटिंग मान लिखें।",
                help = "`layer` से चुने गए वैश्विक या कार्यक्षेत्र कॉन्फ़िगरेशन में लिखकर संयुक्त परतों की जाँच करता है। `dry_run=true` बिना लिखे पूर्वावलोकन करता है; तब लिखने की जगह दोनों कॉन्फ़िग फ़ाइलों की पढ़ने की अनुमति माँगी जाती है।"
            ),
            locale(
                "ar-SA",
                summary = "عيّن قيمة إعداد واحدة.",
                help = "اكتب في التكوين العام أو الخاص بمساحة العمل الذي يحدده `layer` ثم تحقّق من التكوين المدمج. استخدم `dry_run=true` للمعاينة دون كتابة؛ عندها يُطلب إذن القراءة للملفين بدلًا من إذن الكتابة."
            ),
            locale(
                "pt-BR",
                summary = "Defina um valor de configuração.",
                help = "Grava na configuração global ou do espaço de trabalho escolhida por `layer` e valida a configuração combinada. Use `dry_run=true` para visualizar sem gravar; nesse caso, é solicitada permissão de leitura para os dois arquivos em vez de permissão de escrita."
            )
        ),
        tags(
            ToolTag::Mutate,
            ToolTag::Filesystem,
            settings_tag(),
            settings_write_tag()
        )
    )]
    async fn set(&self, input: SettingsSetToolInput) -> SdkResult<ToolInvokeOutput> {
        let mut options = self.edit_options(input.dry_run, input.validate, input.reload)?;
        options.expected_revision = input.expected_revision;
        self.run_edit(
            input.layer,
            options,
            SettingsEdit::Set {
                path: input.path,
                value: input.value,
            },
        )
        .await
    }

    #[tool(
        summary = "Delete one agena.json setting override from the chosen scope so defaults apply.",
        help = "Deletes from the global or workspace config selected by `layer` and validates the combined layered configuration. Use `dry_run=true` to preview without writing.",
        translations(
            locale(
                "zh-CN",
                summary = "删除一个设置值。",
                help = "从 `layer` 指定的全局或工作区配置中删除，并校验合并后的分层配置。使用 `dry_run=true` 可只预览不写入。"
            ),
            locale(
                "zh-TW",
                summary = "刪除一個設定值。",
                help = "從 `layer` 指定的全域或工作區設定中刪除，並驗證合併後的分層設定。使用 `dry_run=true` 可預覽而不寫入。"
            ),
            locale(
                "ja-JP",
                summary = "設定値を 1 つ削除します。",
                help = "`layer` で選んだグローバルまたはワークスペース設定から削除し、統合後の構成を検証します。`dry_run=true` なら書き込みなしで確認できます。"
            ),
            locale(
                "ko-KR",
                summary = "설정 값 하나를 삭제합니다.",
                help = "`layer`로 선택한 전역 또는 작업 공간 설정에서 삭제하고 병합된 구성을 검증합니다. `dry_run=true`로 쓰지 않고 미리 볼 수 있습니다."
            ),
            locale(
                "fr-FR",
                summary = "Supprimer une valeur de configuration.",
                help = "Supprime la valeur de la configuration globale ou d’espace de travail choisie par `layer`, puis valide l’ensemble fusionné. Utilisez `dry_run=true` pour prévisualiser sans écrire."
            ),
            locale(
                "de-DE",
                summary = "Einen Einstellungswert löschen.",
                help = "Löscht den Wert aus der mit `layer` gewählten globalen oder Workspace-Konfiguration und validiert die zusammengeführte Konfiguration. Mit `dry_run=true` können Sie die Änderung ohne Schreiben prüfen."
            ),
            locale(
                "es-ES",
                summary = "Elimina un valor de configuración.",
                help = "Elimina el valor de la configuración global o del espacio de trabajo indicada por `layer` y valida la configuración combinada. Usa `dry_run=true` para previsualizar sin escribir."
            ),
            locale(
                "hi-IN",
                summary = "एक सेटिंग मान हटाएँ।",
                help = "`layer` से चुने गए वैश्विक या कार्यक्षेत्र कॉन्फ़िगरेशन से हटाकर संयुक्त कॉन्फ़िगरेशन की जाँच करता है। `dry_run=true` बिना लिखे पूर्वावलोकन देता है।"
            ),
            locale(
                "ar-SA",
                summary = "احذف قيمة إعداد واحدة.",
                help = "احذف من التكوين العام أو تكوين مساحة العمل الذي يحدده `layer` ثم تحقّق من التكوين المدمج. استخدم `dry_run=true` للمعاينة دون كتابة."
            ),
            locale(
                "pt-BR",
                summary = "Exclua um valor de configuração.",
                help = "Exclui da configuração global ou do espaço de trabalho escolhida por `layer` e valida a configuração combinada. Use `dry_run=true` para visualizar sem gravar."
            )
        ),
        tags(
            ToolTag::Mutate,
            ToolTag::Filesystem,
            settings_tag(),
            settings_write_tag()
        )
    )]
    async fn delete(&self, input: SettingsDeleteToolInput) -> SdkResult<ToolInvokeOutput> {
        let mut options = self.edit_options(input.dry_run, input.validate, input.reload)?;
        options.expected_revision = input.expected_revision;
        self.run_edit(
            input.layer,
            options,
            SettingsEdit::Delete { path: input.path },
        )
        .await
    }

    #[tool(
        summary = "Apply a validated multi-key JSON patch to global or workspace agena.json settings.",
        help = "Deep-merges a JSON object into the global or workspace config selected by `layer`, then validates the combined layered configuration; null object entries delete keys. Use `dry_run=true` to preview without writing.",
        translations(
            locale(
                "zh-CN",
                summary = "以补丁方式更新 agena.json 设置。",
                help = "将 JSON 对象深度合并到 `layer` 指定的全局或工作区配置，再校验合并后的分层配置；对象项为 null 时会删除对应键。使用 `dry_run=true` 可只预览不写入。"
            ),
            locale(
                "zh-TW",
                summary = "以補丁方式更新 agena.json 設定。",
                help = "將 JSON 物件深度合併至 `layer` 指定的全域或工作區設定，再驗證合併後的分層設定；物件項目為 null 時會刪除對應索引鍵。使用 `dry_run=true` 可預覽而不寫入。"
            ),
            locale(
                "ja-JP",
                summary = "agena.json の設定にパッチを適用します。",
                help = "JSON オブジェクトを `layer` で選んだグローバルまたはワークスペース設定に深くマージし、統合後の構成を検証します。オブジェクト内の null はキーを削除します。`dry_run=true` なら書き込みなしで確認できます。"
            ),
            locale(
                "ko-KR",
                summary = "agena.json 설정에 패치를 적용합니다.",
                help = "JSON 객체를 `layer`로 선택한 전역 또는 작업 공간 설정에 깊게 병합한 뒤 통합 구성을 검증합니다. 객체 항목이 null이면 해당 키를 삭제합니다. `dry_run=true`로 쓰지 않고 미리 볼 수 있습니다."
            ),
            locale(
                "fr-FR",
                summary = "Appliquer un patch aux réglages de agena.json.",
                help = "Fusionne récursivement un objet JSON dans la configuration globale ou d’espace de travail choisie par `layer`, puis valide l’ensemble ; une valeur null dans un objet supprime la clé correspondante. Utilisez `dry_run=true` pour prévisualiser sans écrire."
            ),
            locale(
                "de-DE",
                summary = "Einstellungen in agena.json patchen.",
                help = "Führt ein JSON-Objekt tief in die mit `layer` gewählte globale oder Workspace-Konfiguration ein und validiert danach die Gesamtkonfiguration. Null-Einträge löschen den jeweiligen Schlüssel. Mit `dry_run=true` ist eine Vorschau ohne Schreiben möglich."
            ),
            locale(
                "es-ES",
                summary = "Aplica un parche a los ajustes de agena.json.",
                help = "Combina en profundidad un objeto JSON con la configuración global o del espacio de trabajo indicada por `layer` y valida el resultado conjunto. Las entradas null eliminan la clave correspondiente. Usa `dry_run=true` para previsualizar sin escribir."
            ),
            locale(
                "hi-IN",
                summary = "agena.json सेटिंग पर पैच लगाएँ।",
                help = "JSON ऑब्जेक्ट को `layer` से चुने गए वैश्विक या कार्यक्षेत्र कॉन्फ़िगरेशन में गहराई से मिलाकर संयुक्त कॉन्फ़िगरेशन जाँचता है। ऑब्जेक्ट में null संबंधित कुंजी हटाता है। `dry_run=true` बिना लिखे पूर्वावलोकन देता है।"
            ),
            locale(
                "ar-SA",
                summary = "طبّق تحديثًا على إعدادات agena.json.",
                help = "ادمج كائن JSON بعمق في التكوين العام أو تكوين مساحة العمل الذي يحدده `layer` ثم تحقّق من التكوين المدمج. تحذف قيمة null داخل الكائن المفتاح المقابل. استخدم `dry_run=true` للمعاينة دون كتابة."
            ),
            locale(
                "pt-BR",
                summary = "Aplique um patch às configurações de agena.json.",
                help = "Mescla profundamente um objeto JSON à configuração global ou do espaço de trabalho escolhida por `layer` e valida o conjunto. Entradas null em objetos excluem as chaves correspondentes. Use `dry_run=true` para visualizar sem gravar."
            )
        ),
        tags(
            ToolTag::Mutate,
            ToolTag::Filesystem,
            settings_tag(),
            settings_write_tag()
        )
    )]
    async fn patch(&self, input: SettingsPatchToolInput) -> SdkResult<ToolInvokeOutput> {
        let mut options = self.edit_options(input.dry_run, input.validate, input.reload)?;
        options.expected_revision = input.expected_revision;
        self.run_edit(
            input.layer,
            options,
            SettingsEdit::Patch {
                path: input.path,
                changes: input.changes,
            },
        )
        .await
    }

    #[tool(
        summary = "Validate global and workspace agena.json configuration without modifying files.",
        translations(
            locale("zh-CN", summary = "校验分层的 agena.json 设置。"),
            locale("zh-TW", summary = "驗證分層的 agena.json 設定。"),
            locale("ja-JP", summary = "階層化された agena.json 設定を検証します。"),
            locale("ko-KR", summary = "계층형 agena.json 설정을 검증합니다."),
            locale("fr-FR", summary = "Valider les réglages agena.json par couche."),
            locale("de-DE", summary = "Geschichtete agena.json-Einstellungen validieren."),
            locale("es-ES", summary = "Valida los ajustes por capas de agena.json."),
            locale("hi-IN", summary = "स्तरित agena.json सेटिंग की जाँच करें।"),
            locale("ar-SA", summary = "تحقّق من إعدادات agena.json متعددة الطبقات."),
            locale("pt-BR", summary = "Valide as configurações em camadas do agena.json.")
        ),
        tags(
            ToolTag::Query,
            ToolTag::Filesystem,
            settings_tag(),
            settings_read_tag()
        )
    )]
    async fn validate(&self, input: SettingsValidateToolInput) -> SdkResult<ToolInvokeOutput> {
        let layer = self.read_layer(input.layer)?;
        let meta = self.config_meta().await?;
        self.require_layers(&meta, None).await?;
        let response = crate::blocking::run("settings validation", move || {
            validate_layered_file_settings(meta.global_path, meta.workspace_path, layer)
                .map_err(map_err)
        })
        .await?;
        output_with_layer(
            "Settings valid",
            "Settings file is valid.",
            &response,
            Some(layer),
        )
    }

    async fn run_edit(
        &self,
        layer: Option<SettingsLayer>,
        options: ConfigSettingsEditOptions,
        edit: SettingsEdit,
    ) -> SdkResult<ToolInvokeOutput> {
        let layer = self.edit_layer(layer)?;
        let meta = self.config_meta().await?;
        self.require_layers(&meta, (!options.dry_run).then_some(layer))
            .await?;
        let host = self.host()?;
        let registry = current_plugin_host();
        let copy = edit.copy();
        let response = crate::blocking::run("settings edit", move || {
            apply_edit(meta, layer, options, edit, registry)
        })
        .await?;
        let reload = if !response.dry_run && response.reload_required {
            Some(host.request_config_reload().await)
        } else {
            None
        };
        edit_output(response, copy, layer, reload)
    }
}

fn settings_tag() -> ToolTag {
    ToolTag::custom("settings").expect("settings tag is valid")
}

fn settings_read_tag() -> ToolTag {
    ToolTag::custom("settings_read").expect("settings_read tag is valid")
}

fn settings_write_tag() -> ToolTag {
    ToolTag::custom("settings_write").expect("settings_write tag is valid")
}

fn required_meta_path(meta: &JsonValue, field: &str) -> SdkResult<PathBuf> {
    meta.get(field)
        .and_then(JsonValue::as_str)
        .map(PathBuf::from)
        .ok_or_else(|| PluginError::internal(format!("host config meta is missing {field}")))
}

fn read_document(config_path: PathBuf) -> SdkResult<ConfigSettingsReadResponse> {
    read_file_setting(config_path, Default::default()).map_err(map_err)
}

fn apply_edit(
    meta: SettingsConfigMeta,
    layer: SettingsLayer,
    mut options: ConfigSettingsEditOptions,
    edit: SettingsEdit,
    registry: Option<Arc<PluginHost>>,
) -> SdkResult<ConfigSettingsEditResponse> {
    let config_path = meta.file(layer).0.clone();
    let mut before = read_document(config_path.clone())?;
    // Tie the redaction context to the document the settings transaction edits.
    // A concurrent replacement must never supply a different secret context.
    if options.expected_revision.is_none() {
        options.expected_revision = before.revision;
    }
    let path = edit.path().map(str::to_owned);
    redaction::redact_config(&mut before.value, registry.as_deref());
    let previous = project(&before.value, path.as_deref())?;
    let current = Arc::new(Mutex::new(None));
    let capture = Arc::clone(&current);
    let validate = move |_: &Path, text: &str| {
        validate_layered_config_text(
            &meta.global_path,
            &meta.workspace_path,
            layer,
            text,
            &ProcessEnvironment,
        )
        .map_err(config_error_to_settings_error)?;
        let mut document: JsonValue = serde_json::from_str(text)
            .map_err(|error| RuntimeConfigSettingsError::internal_error(&error))?;
        redaction::redact_config(&mut document, registry.as_deref());
        let projected = agena_runtime_config::get_json_path(&document, path.as_deref())?;
        *capture
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(projected);
        Ok(())
    };
    let result = match edit {
        SettingsEdit::Set { path, value } => set_runtime_file_setting(
            config_path,
            ConfigSettingsSetInput {
                path,
                value,
                options,
            },
            Some(&validate),
        ),
        SettingsEdit::Delete { path } => delete_runtime_file_setting(
            config_path,
            ConfigSettingsDeleteInput { path, options },
            Some(&validate),
        ),
        SettingsEdit::Patch { path, changes } => patch_runtime_file_settings(
            config_path,
            ConfigSettingsPatchInput {
                target: ConfigSettingsPathInput { path },
                changes,
                options,
            },
            Some(&validate),
        ),
    };
    let mut response = result.map_err(|error| map_err(settings_error_to_config_error(error)))?;
    response.previous = previous;
    response.current = current
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take()
        .ok_or_else(|| PluginError::internal("settings validator omitted the proposed value"))?;
    Ok(response)
}

fn project(document: &JsonValue, path: Option<&str>) -> SdkResult<JsonValue> {
    agena_domain::get_json_path(document, path)
        .map_err(|error| PluginError::invalid_params_error(&error))
}

fn read_projected_file(
    config_path: PathBuf,
    path: Option<String>,
    registry: Option<&PluginHost>,
) -> SdkResult<ConfigSettingsReadResponse> {
    let mut file = read_document(config_path)?;
    let override_path = if file.config_found {
        agena_domain::config_setting_override_path(&file.value, path.as_deref())
            .map_err(|error| PluginError::invalid_params_error(&error))?
    } else {
        None
    };
    file.requires_group_reset = Some(
        agena_domain::config_setting_requires_group_reset(
            &file.value,
            path.as_deref(),
            override_path.as_deref(),
        )
        .map_err(|error| PluginError::invalid_params_error(&error))?,
    );
    file.has_override = Some(override_path.is_some());
    file.override_path = override_path;
    redaction::redact_config(&mut file.value, registry);
    file.value = project(&file.value, path.as_deref())?;
    file.path = path;
    Ok(file)
}

fn inspect_file_value(
    config_path: PathBuf,
    layer: SettingsLayer,
    path: Option<String>,
    registry: Option<&PluginHost>,
) -> SdkResult<SettingsInspectFileValue> {
    let mut file = read_document(config_path)?;
    redaction::redact_config(&mut file.value, registry);
    let value = project(&file.value, path.as_deref())?;
    let defined = if path.is_some() {
        !value.is_null()
    } else {
        file.config_found
    };
    Ok(SettingsInspectFileValue {
        layer,
        config_path: file.config_path,
        config_found: file.config_found,
        path,
        defined,
        value,
    })
}

fn effective_host_path(path: Option<&str>) -> Option<String> {
    match path.map(str::trim).filter(|path| !path.is_empty()) {
        None => Some("config".to_string()),
        Some(path) if path == "config" || path == "meta" => Some(path.to_string()),
        Some(path) if path.starts_with("config.") || path.starts_with("meta.") => {
            Some(path.to_string())
        }
        Some(path) => Some(format!("config.{path}")),
    }
}

fn resolve_effective_settings_path(
    scope: Option<SettingsScope>,
    path: Option<&str>,
) -> SdkResult<Option<String>> {
    match scope {
        None => Ok(effective_host_path(path)),
        Some(scope) => {
            let trimmed = path.map(str::trim).filter(|value| !value.is_empty());
            if let Some(path) = trimmed
                && (path == "config"
                    || path == "meta"
                    || path.starts_with("config.")
                    || path.starts_with("meta."))
            {
                return Err(PluginError::invalid_params(
                    "explicit settings scope expects a relative path without `config.` or `meta.` prefix",
                ));
            }
            let root = match scope {
                SettingsScope::Config => "config",
                SettingsScope::Meta => "meta",
            };
            Ok(match trimmed {
                None => Some(root.to_string()),
                Some(path) => Some(format!("{root}.{path}")),
            })
        }
    }
}

fn insert_reload_request(payload: &mut JsonValue, request: HostConfigReloadRequestResponse) {
    if let Some(object) = payload.as_object_mut() {
        object.insert(
            "reload_task".to_string(),
            serde_json::json!({
                "task_id": request.task_id,
                "started": request.started,
            }),
        );
    }
}

fn insert_settings_layer(payload: &mut JsonValue, layer: SettingsLayer) {
    if let Some(object) = payload.as_object_mut()
        && let Ok(layer) = serde_json::to_value(layer)
    {
        object.insert("layer".to_string(), layer);
    }
}

fn edit_output(
    response: ConfigSettingsEditResponse,
    copy: EditCopy,
    layer: SettingsLayer,
    reload: Option<SdkResult<HostConfigReloadRequestResponse>>,
) -> SdkResult<ToolInvokeOutput> {
    let mut payload =
        serde_json::to_value(&response).map_err(|error| PluginError::internal_error(&error))?;
    payload["committed"] = JsonValue::Bool(!response.dry_run);
    insert_settings_layer(&mut payload, layer);

    let (title, summary, revision_label) = if response.dry_run {
        payload["activation_state"] = JsonValue::String("not_committed".into());
        (
            "Settings change preview",
            "Previewed settings change.",
            "Proposed document revision",
        )
    } else {
        payload["activation_state"] = JsonValue::String("not_requested".into());
        (copy.title, copy.text, "Result document revision")
    };
    let mut text = summary.to_owned();
    if !response.dry_run {
        match reload {
            Some(Ok(request)) => {
                insert_reload_request(&mut payload, request);
                payload["activation_state"] = JsonValue::String("queued".into());
                text.push_str(" Configuration saved. Runtime reload queued.");
            }
            Some(Err(error)) => {
                payload["activation_state"] = JsonValue::String("request_failed".into());
                payload["activation_warning"] =
                    JsonValue::String(error.failure.user.fallback.clone());
                text.push_str(&format!(
                    " Configuration saved. Runtime reload request failed: {}. Retry activation separately.",
                    error.failure.user.fallback
                ));
            }
            None => {}
        }
    }
    text.push_str(&format!("\n{revision_label}: {}", response.after_revision));
    Ok(ToolInvokeOutput::from_parts(
        title,
        summary,
        text,
        Some(payload),
        std::collections::BTreeMap::from([("agena.effect".to_string(), "config".to_string())]),
        Vec::new(),
    ))
}

fn output_with_layer<T>(
    title: &str,
    text: impl Into<String>,
    payload: &T,
    layer: Option<SettingsLayer>,
) -> SdkResult<ToolInvokeOutput>
where
    T: Serialize,
{
    let mut text = text.into();
    let mut payload =
        serde_json::to_value(payload).map_err(|err| PluginError::internal_error(&err))?;
    if let Some(layer) = layer {
        insert_settings_layer(&mut payload, layer);
    }
    if let Some(revision) = payload.get("revision").and_then(JsonValue::as_str) {
        text.push_str(&format!("\nPersisted document revision: {revision}"));
    }
    Ok(ToolInvokeOutput::from_parts(
        title,
        text.clone(),
        text,
        Some(payload),
        std::collections::BTreeMap::from([("agena.effect".to_string(), "settings".to_string())]),
        Vec::new(),
    ))
}

fn output<T>(title: &str, text: impl Into<String>, payload: &T) -> SdkResult<ToolInvokeOutput>
where
    T: Serialize,
{
    output_with_layer(title, text, payload, None)
}

fn map_err(error: ConfigError) -> PluginError {
    match error {
        ConfigError::Settings(error)
            if error.kind()
                == agena_runtime_config::RuntimeConfigSettingsErrorKind::InvalidInput =>
        {
            map_err(ConfigError::Validation(error.diagnostic().to_owned()))
        }
        ConfigError::Validation(mut detail) => {
            redaction::scrub_url_userinfo(&mut detail);
            PluginError::invalid_params_with_public_detail(
                format!("config validation failed: {detail}"),
                format!("Invalid settings: {detail}"),
            )
        }
        ConfigError::ParseFile { path, source } => PluginError::invalid_params_with_public_detail(
            format!("failed to parse config file {}: {source}", path.display()),
            format!("Invalid settings JSON: {source}"),
        ),
        other => PluginError::internal(other.to_string()),
    }
}

impl Default for SettingsPlugin {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn dry_run_receipt_uses_preview_copy_and_proposed_revision() {
        let response = ConfigSettingsEditResponse {
            before_revision: "persisted".into(),
            after_revision: "proposed".into(),
            config_path: PathBuf::from("agena.json"),
            config_found: true,
            operation: "set".into(),
            path: Some("proxy".into()),
            dry_run: true,
            changed: true,
            created: false,
            deleted: false,
            validated: true,
            reload_requested: true,
            reload_required: false,
            reload: None,
            previous: json!("https://old-proxy.example"),
            current: json!("https://new-proxy.example"),
        };
        let output = edit_output(
            response,
            SettingsEdit::Set {
                path: "proxy".into(),
                value: JsonValue::Null,
            }
            .copy(),
            SettingsLayer::Global,
            Some(Ok(HostConfigReloadRequestResponse {
                task_id: "unexpected-reload".to_owned(),
                started: true,
            })),
        )
        .unwrap();
        assert_eq!(output.title, "Settings change preview");
        assert_eq!(output.summary, "Previewed settings change.");
        assert_eq!(
            output.output_text,
            "Previewed settings change.\nProposed document revision: proposed"
        );
        let payload = output.payload.unwrap();
        assert_eq!(payload["committed"], false);
        assert_eq!(payload["activation_state"], "not_committed");
        assert!(payload.get("reload_task").is_none());
    }
}
