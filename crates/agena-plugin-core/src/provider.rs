//! Unified, provider-wide model discovery exposed to the calling AI.

use std::sync::{Arc, OnceLock};

use agena_macros::ToolInput;
use agena_plugin_host::PluginError;
use agena_plugin_host::sdk::host_api::HostClient;
use agena_plugin_host::sdk::{InitContext, InitOutcome, Result as SdkResult, ToolInvokeOutput};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

/// Canonical plugin ID for the bundled model-catalog plugin (`agena.provider`).
pub const PROVIDER_PLUGIN_ID: &str = "agena.provider";

/// Built-in plugin exposing unified model discovery across all enabled
/// adapters of the active provider.
pub struct ProviderPlugin {
    host: OnceLock<Arc<dyn HostClient>>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum ModelsAction {
    #[default]
    List,
    Get,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, ToolInput)]
#[input(
    trim("query", "id", "adapter_id", "cursor"),
    max_chars("query", 256),
    max_chars("id", 512),
    max_chars("cursor", 256)
)]
#[serde(deny_unknown_fields)]
struct ModelsInput {
    /// list returns compact model routes; get returns full metadata for id.
    #[serde(default)]
    action: ModelsAction,
    /// Optional case-insensitive text search over IDs and existing metadata.
    /// This is a text filter, not a model-type classifier. list only.
    #[serde(default)]
    query: Option<String>,
    /// Exact model ID for get. Use adapter_id when the ID has multiple routes.
    #[serde(default)]
    id: Option<String>,
    /// Optional adapter within the current provider. Omit to query all enabled adapters.
    #[serde(default)]
    adapter_id: Option<String>,
    /// Maximum list entries per page, 1–200. Defaults to 100.
    #[serde(default = "default_limit")]
    #[schemars(range(min = 1, max = 200))]
    limit: usize,
    /// Opaque next_cursor from list; keep the same query and adapter_id.
    /// If the provider's model list changes, restart without a cursor.
    #[serde(default)]
    cursor: Option<String>,
}

fn default_limit() -> usize {
    100
}

#[agena_plugin_host::sdk::agena_plugin(
    namespace = "agena", name = "provider", version = env!("CARGO_PKG_VERSION"),
    display_name = "Model Catalog",
    icon = agena_plugin_support::icons::provider(),
    authors = ["canxin121"],
    help = "Use when you need to discover which models and routes are available across enabled provider adapters, check capabilities/discovery failures, or pick a valid model ID before calling provider-specific tools (agena.chatgpt, agena.claude, agena.gemini) or switching session models. Does not run inference itself.",
    tags(agena_plugin_host::sdk::ToolTag::Discovery, agena_plugin_host::sdk::ToolTag::Custom("models".to_owned())),
    summary = "List and inspect available model routes, capabilities, and discovery status across enabled provider adapters.",
    translations(
        locale("zh-CN", summary = "列出并检查当前所有已启用 provider 适配器的可用模型路由、能力与发现状态。", help = "用于查询当前可用模型列表、查看单个模型路由详情与发现失败原因，或在调用 agena.chatgpt / agena.claude / agena.gemini 或切换会话模型前确认有效模型 ID。本插件本身不执行推理。"),
        locale("zh-TW", summary = "查詢目前 provider 全部已啟用 adapter 的模型與來源。")
    )
)]
impl ProviderPlugin {
    /// Creates a new `ProviderPlugin` instance.
    pub fn new() -> Self {
        Self {
            host: OnceLock::new(),
        }
    }

    #[hook(
        init,
        summary = "Initialize provider management",
        help = "Binds the host APIs used to discover and manage model providers.",
        translations(
            locale(
                "zh-CN",
                summary = "初始化模型提供方管理",
                help = "准备模型提供方管理功能并连接所需的 Host 服务。"
            ),
            locale(
                "zh-TW",
                summary = "初始化模型供應商管理",
                help = "準備模型供應商管理功能並連接所需的 Host 服務。"
            ),
            locale(
                "fr-FR",
                summary = "Initialiser la gestion des fournisseurs de modèles",
                help = "Prépare la gestion des fournisseurs de modèles et connecte les services hôtes nécessaires."
            ),
            locale(
                "es-ES",
                summary = "Inicializar la gestión de proveedores de modelos",
                help = "Prepara la gestión de proveedores de modelos y conecta los servicios del host necesarios."
            ),
            locale(
                "pt-BR",
                summary = "Inicializar a gestão de provedores de modelos",
                help = "Prepara a gestão de provedores de modelos e conecta os serviços necessários do host."
            ),
            locale(
                "de-DE",
                summary = "Die Modellanbieterverwaltung initialisieren",
                help = "Bereitet die Modellanbieterverwaltung vor und verbindet die erforderlichen Host-Dienste."
            ),
            locale(
                "ja-JP",
                summary = "モデルプロバイダー管理を初期化",
                help = "必要なホストサービスに接続し、モデルプロバイダー管理を利用できるようにします。"
            ),
            locale(
                "ko-KR",
                summary = "모델 제공업체 관리 초기화",
                help = "필요한 호스트 서비스에 연결하고 모델 제공업체 관리 기능을 준비합니다."
            ),
            locale(
                "hi-IN",
                summary = "मॉडल प्रदाता प्रबंधन प्रारंभ करें",
                help = "“मॉडल प्रदाता प्रबंधन” के लिए ज़रूरी होस्ट सेवाओं से जुड़कर संबंधित कार्यक्षमता तैयार करता है।"
            ),
            locale(
                "ar-SA",
                summary = "تهيئة إدارة مزوّدي النماذج",
                help = "يُعِدّ إدارة مزوّدي النماذج ويربط خدمات المضيف اللازمة."
            )
        )
    )]
    async fn init(&self, _ctx: InitContext, host: Arc<dyn HostClient>) -> SdkResult<InitOutcome> {
        self.host
            .set(host)
            .map_err(|_| PluginError::internal("provider plugin initialized more than once"))?;
        Ok(InitOutcome::ack(agena_plugin_host::sdk::Plugin::manifest(
            self,
        )))
    }

    #[tool(
        name = "models",
        tags(query, discovery, network),
        summary = "List or inspect model routes across all enabled adapters of the current provider, including discovery sources and failures.",
        help = "Use this to choose a model before calling chatgpt, claude, gemini or other provider tools. The current session identifies the provider; its selected chat model does not restrict the results. action=list returns compact routes across all enabled adapters, with optional query text search, adapter_id, limit (1–200, default 100), and cursor pagination. Continue with next_cursor and the same filters; restart if the list changes. action=get requires an exact id and returns its full metadata; specify adapter_id if the ID occurs on multiple adapters. Provider API pagination is followed automatically. Models include source=provider_discovery or configured; adapters reports discovery status and safe warnings. complete=false means some remote discoveries failed; has_more refers only to this tool's output pages. Configured-only adapters retain that policy. Catalog data enriches returned routes without adding catalog-only models. No model type is inferred for filtering. Reuses the current provider's connection and checks network permission; no model, API key or endpoint input is required. A listed model does not guarantee support for a specific API or account operation.",
        translations(
            locale(
                "zh-CN",
                summary = "列出或查看当前 provider 全部已启用 adapter 的模型，包含来源及查询失败信息。",
                help = "调用厂商工具选择模型前先使用本工具。当前会话仅用于确定 provider，当前选中的聊天模型不会限制返回列表。action=list 返回精简模型路由，可用 query 文本搜索、adapter_id 缩小范围，limit 为 1–200（默认 100）。用 next_cursor 和相同筛选条件继续；列表变化时从第一页重新查询。action=get 需要精确的 id，返回完整元数据；同一 ID 有多个路由时传 adapter_id。工具自动读取远程模型接口的分页。每个模型标明 source（provider_discovery 或 configured）；adapters 提供各 adapter 的查询状态及提示，complete=false 表示部分远程查询失败，has_more 仅表示本工具还有输出页。遵守仅查询配置模型的 adapter 设置。catalog 用于补充已有路由的说明，不追加仅在 catalog 中出现的模型，也不推断模型类型来筛选。复用当前 provider 的连接并检查网络权限，无需传 model、密钥或地址。模型出现在列表中不保证账号支持某项具体 API。"
            ),
            locale(
                "zh-TW",
                summary = "列出或查看目前 provider 全部已啟用 adapter 的模型，包含來源與查詢失敗資訊。",
                help = "呼叫廠商工具選擇模型前先使用本工具。工作階段僅用於確定 provider，選中的聊天模型不限制結果。action=list 回傳精簡路由，支援 query 文字搜尋、adapter_id、limit（1–200，預設 100）及 cursor；使用 next_cursor 與相同條件續查，列表變更時重新開始。action=get 需要 id 並回傳完整資料，同一 ID 有多個路由時指定 adapter_id。自動讀取遠端分頁。source 區分 provider_discovery 與 configured；adapters 提供各 adapter 狀態，complete=false 表示部分遠端查詢失敗，has_more 表示仍有輸出頁。遵守僅使用設定模型的 adapter 政策。catalog 僅補充已有路由的資訊，不追加 catalog 專有模型，也不推斷類型來篩選。沿用目前 provider 連線並檢查網路權限，無需提供 model、金鑰或位址。列表不保證特定 API 或帳號權限。"
            )
        )
    )]
    async fn models(&self, input: ModelsInput) -> SdkResult<ToolInvokeOutput> {
        if !(1..=200).contains(&input.limit) {
            return Err(PluginError::invalid_params("limit must be 1–200"));
        }
        match input.action {
            ModelsAction::List if input.id.is_some() => {
                return Err(PluginError::invalid_params(
                    "id applies only to get; use query for list",
                ));
            }
            ModelsAction::Get if input.id.as_deref().is_none_or(str::is_empty) => {
                return Err(PluginError::invalid_params("id is required for get"));
            }
            ModelsAction::Get if input.query.is_some() || input.cursor.is_some() => {
                return Err(PluginError::invalid_params(
                    "query and cursor apply only to list",
                ));
            }
            _ => {}
        }
        let cursor = input.cursor.as_deref().map(parse_cursor).transpose()?;
        let host = self
            .host
            .get()
            .ok_or_else(|| PluginError::internal("provider host is not initialized"))?;
        let catalog = project_models(host.builtin_provider_models().await?, &input, cursor)?;
        let summary = match input.action {
            ModelsAction::Get => format!(
                "Model {} via adapter {}.",
                catalog["model"]["id"].as_str().unwrap_or_default(),
                catalog["model"]["adapter_id"].as_str().unwrap_or_default(),
            ),
            ModelsAction::List => format!(
                "Showing {} of {} model routes.",
                catalog["count"], catalog["total"]
            ),
        };
        let mut text = summary.clone();
        if catalog["has_more"] == true {
            text.push_str(" Use next_cursor to continue.");
        }
        if catalog["complete"] == false {
            text.push_str(" Some adapter discoveries failed.");
        }
        Ok(ToolInvokeOutput::from_parts(
            "Provider models",
            summary,
            text,
            Some(catalog),
            Default::default(),
            Vec::new(),
        ))
    }
}

fn parse_cursor(cursor: &str) -> SdkResult<(&str, usize)> {
    let (fingerprint, offset) = cursor
        .split_once(':')
        .filter(|(fingerprint, _)| {
            fingerprint.len() == 64
                && fingerprint
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        })
        .ok_or_else(|| PluginError::invalid_params("invalid model cursor"))?;
    let offset = offset
        .parse()
        .map_err(|_| PluginError::invalid_params("invalid model cursor offset"))?;
    Ok((fingerprint, offset))
}

fn update_identity(hasher: &mut Sha256, value: Option<&str>) {
    if let Some(value) = value {
        hasher.update((value.len() as u64).to_le_bytes());
        hasher.update(value);
    } else {
        hasher.update(u64::MAX.to_le_bytes());
    }
}

fn list_fingerprint(
    provider: &Value,
    adapter: Option<&str>,
    query: &str,
    models: &[Value],
) -> String {
    let mut hasher = Sha256::new();
    for field in [provider.as_str(), adapter, Some(query)] {
        update_identity(&mut hasher, field);
    }
    for model in models {
        for field in [
            &model["id"],
            &model["adapter_id"],
            &model["display_name"],
            &model["source"],
            &model["metadata"]["description"],
        ] {
            update_identity(&mut hasher, field.as_str());
        }
    }
    hex::encode(hasher.finalize())
}

fn project_models(
    mut catalog: Value,
    input: &ModelsInput,
    cursor: Option<(&str, usize)>,
) -> SdkResult<Value> {
    if let Some(adapter_id) = &input.adapter_id {
        let known = catalog["adapters"].as_array().is_some_and(|adapters| {
            adapters
                .iter()
                .any(|adapter| adapter["adapter_id"].as_str() == Some(adapter_id.as_str()))
        });
        if !known {
            return Err(PluginError::invalid_params(
                "adapter_id is not an enabled adapter of the current provider",
            ));
        }
    }
    let mut models = catalog
        .as_object_mut()
        .and_then(|catalog| catalog.remove("models"))
        .and_then(|value| match value {
            Value::Array(models) => Some(models),
            _ => None,
        })
        .ok_or_else(|| PluginError::internal("provider discovery returned no model list"))?;
    let adapter_matches = |model: &Value| {
        input
            .adapter_id
            .as_deref()
            .is_none_or(|id| model["adapter_id"].as_str() == Some(id))
    };
    if input.action == ModelsAction::Get {
        let mut matches = models
            .into_iter()
            .filter(|model| adapter_matches(model) && model["id"].as_str() == input.id.as_deref());
        let model = matches.next().ok_or_else(|| {
            PluginError::invalid_params(
                "model ID was not found in this provider's discovered or configured routes",
            )
        })?;
        if matches.next().is_some() {
            return Err(PluginError::invalid_params(
                "model ID has multiple routes; specify adapter_id",
            ));
        }
        catalog["model"] = model;
        return Ok(catalog);
    }

    let query = input.query.as_deref().unwrap_or_default().to_lowercase();
    models.retain(|model| {
        adapter_matches(model)
            && (query.is_empty() || model.to_string().to_lowercase().contains(&query))
    });
    models.sort_by(|a, b| {
        (a["adapter_id"].as_str(), a["id"].as_str())
            .cmp(&(b["adapter_id"].as_str(), b["id"].as_str()))
    });
    let fingerprint = list_fingerprint(
        &catalog["provider_id"],
        input.adapter_id.as_deref(),
        &query,
        &models,
    );
    let offset = match cursor {
        Some((snapshot, offset)) if snapshot == fingerprint => offset,
        Some(_) => {
            return Err(PluginError::invalid_params(
                "model list or filters changed; restart without cursor",
            ));
        }
        None => 0,
    };
    if offset > models.len() {
        return Err(PluginError::invalid_params(
            "model cursor is beyond the result list",
        ));
    }
    let end = offset.saturating_add(input.limit).min(models.len());
    catalog["total"] = json!(models.len());
    catalog["count"] = json!(end - offset);
    catalog["has_more"] = json!(end < models.len());
    catalog["next_cursor"] = if end < models.len() {
        json!(format!("{fingerprint}:{end}"))
    } else {
        Value::Null
    };
    catalog["models"] = json!(
        models[offset..end]
            .iter()
            .map(|model| json!({
                "id":model["id"], "adapter_id":model["adapter_id"],
                "display_name":model["display_name"], "source":model["source"],
                "description":model["metadata"]["description"],
            }))
            .collect::<Vec<_>>()
    );
    Ok(catalog)
}

impl Default for ProviderPlugin {
    fn default() -> Self {
        Self::new()
    }
}
