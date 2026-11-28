//! In-process plugin that exposes configured MCP server capabilities as plugin
//! tools.

use std::collections::BTreeMap;
use std::sync::Arc;
mod app_http;
mod apps;
mod connections;
mod scoped;
mod skills;
mod tool_loading;
use connections::*;
pub use connections::{ConnectionNetworkAuthority, network_permission_target};
pub use scoped::prepare_stdio_sandbox;
use skills::{McpResourceDirectoryInput, McpSkillReadInput};

use crate::{
    MCP_PLUGIN_ID,
    config::{McpConfig, McpRuntimeConfig},
};
use agena_domain::mcp_elicitation::{McpElicitation, McpElicitationAction, McpElicitationReply};
use agena_macros::ToolInput;
use agena_mcp_client::apps::{
    APP_METADATA_KEY, APP_RESULT_METADATA_KEY, McpAppBinding, app_resource_uri, tool_visible_to,
};
use agena_mcp_client::protocol::{
    CallToolResult, ContentBlock, GetPromptResult, ListPromptsResult, ListResourceTemplatesResult,
    ListResourcesResult, ReadResourceResult, ResourceContents,
};
use agena_mcp_client::{McpConnectionManager, McpElicitationHandler};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;

use crate::part::{AttachmentItem, AttachmentKind, AttachmentSource};
use agena_plugin_host::PluginError;
use agena_plugin_host::sdk::{
    InitOutcome, Result as SdkResult, ToolDefinitionInput, ToolDefinitionPatch, ToolInvokeContext,
    ToolInvokeOutput,
};
use base64::Engine as _;

pub(crate) struct McpPlugin {
    manager: Arc<McpConnectionManager>,
    host: std::sync::OnceLock<Arc<dyn agena_plugin_host::sdk::HostClient>>,
}

#[async_trait::async_trait]
impl McpElicitationHandler for McpPlugin {
    async fn elicit(
        &self,
        server: &str,
        request: McpElicitation,
        cancellation: CancellationToken,
    ) -> McpElicitationReply {
        if let Some(host) = self.host.get() {
            match host
                .mcp_elicitation(server, request, cancellation.clone())
                .await
            {
                Ok(reply) => return reply,
                Err(error) => {
                    tracing::debug!(%server, kind = ?error.kind, "MCP interaction unavailable")
                }
            }
        }
        McpElicitationReply::new(if cancellation.is_cancelled() {
            McpElicitationAction::Cancel
        } else {
            McpElicitationAction::Decline
        })
    }

    async fn sample(
        &self,
        server: &str,
        request: agena_domain::mcp_sampling::McpSamplingRequest,
        cancellation: CancellationToken,
    ) -> agena_mcp_client::McpResult<agena_domain::mcp_sampling::McpSamplingReply> {
        use agena_mcp_client::McpError;
        let host = self.host.get().ok_or(McpError::SamplingUnsupported)?;
        match host
            .mcp_sampling(server, request, cancellation.clone())
            .await
        {
            Ok(Some(reply)) if !cancellation.is_cancelled() => Ok(reply),
            Ok(_) => Err(McpError::SamplingDeclined),
            Err(error) => {
                tracing::debug!(%server, kind = ?error.kind, "MCP sampling unavailable");
                Err(McpError::SamplingDeclined)
            }
        }
    }
}

fn mcp_settings_metadata() -> &'static [(&'static str, &'static str, &'static str)] {
    &[
        (
            "",
            "MCP Plugin Config",
            "Runtime settings and named server definitions for the agena.mcp bridge.",
        ),
        (
            "/runtime",
            "Runtime",
            "Bridge-level settings that apply to all MCP servers.",
        ),
        (
            "/runtime/token_store",
            "Token Store",
            "Controls whether the default MCP token store is available for bearer-from-store authentication.",
        ),
        (
            "/runtime/token_store/enabled",
            "Enabled",
            "Enables MCP credential lookup for bearer-from-store authentication.",
        ),
        (
            "/servers",
            "Servers",
            "Named MCP server definitions keyed by server identifier.",
        ),
        (
            "/servers/*",
            "Server",
            "A single MCP server transport definition.",
        ),
        (
            "/servers/*/process",
            "Process",
            "Command, arguments, environment, and working directory for the stdio MCP server.",
        ),
        (
            "/servers/*/process/command",
            "Command",
            "Executable used to launch the stdio MCP server.",
        ),
        (
            "/servers/*/process/args",
            "Arguments",
            "Command-line arguments passed to the stdio MCP server.",
        ),
        (
            "/servers/*/process/env",
            "Environment",
            "Environment variables injected into the stdio MCP server process.",
        ),
        (
            "/servers/*/process/cwd",
            "Working Directory",
            "Working directory used when starting the stdio MCP server process.",
        ),
        (
            "/servers/*/endpoint",
            "Endpoint",
            "HTTP endpoint and headers used to connect to the MCP server.",
        ),
        (
            "/servers/*/endpoint/url",
            "URL",
            "Base URL for the HTTP MCP server.",
        ),
        (
            "/servers/*/endpoint/headers",
            "Headers",
            "Static HTTP headers attached to each request to this MCP server.",
        ),
        (
            "/servers/*/auth",
            "Authentication",
            "Optional authentication strategy used for the HTTP MCP server.",
        ),
    ]
}

fn default_mcp_config() -> McpConfig {
    McpConfig {
        runtime: McpRuntimeConfig::default(),
        servers: BTreeMap::new(),
    }
}

#[agena_plugin_host::sdk::agena_plugin(
    namespace = "agena",
    name = "mcp",
    version = env!("CARGO_PKG_VERSION"),
    display_name = "MCP Connections",
    icon = crate::plugin_metadata::icon(include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/assets/plugin-icons/mcp.svg"))),
    authors = ["canxin121"],
    help = "Discover connected MCP servers and bridge their tools, resources and prompts. The shared MCP client manager owns connection lifecycle and operation routing.",
    tags(agena_plugin_host::sdk::ToolTag::Mcp, agena_plugin_host::sdk::ToolTag::Network),
    summary = "MCP discovery and bridge tools.",
    translations(
        locale("zh-CN", summary = "发现并调用 MCP 服务器提供的资源、提示和工具。", help = "发现已连接的 MCP 服务器并使用其工具、资源和提示。共享 MCP 客户端负责连接生命周期和操作路由。"),
        locale("zh-TW", summary = "探索並呼叫 MCP 伺服器提供的資源、提示與工具。"),
        locale("ja-JP", summary = "MCP サーバーが提供するリソース、プロンプト、ツールを検出して利用します。"),
        locale("ko-KR", summary = "MCP 서버가 제공하는 리소스, 프롬프트, 도구를 찾아 호출합니다."),
        locale("fr-FR", summary = "Découvrir et appeler les ressources, prompts et outils fournis par des serveurs MCP."),
        locale("de-DE", summary = "Ressourcen, Prompts und Werkzeuge von MCP-Servern entdecken und aufrufen."),
        locale("es-ES", summary = "Descubre y utiliza los recursos, prompts y herramientas que ofrecen los servidores MCP."),
        locale("hi-IN", summary = "MCP सर्वर के संसाधन, प्रॉम्प्ट और टूल खोजें और उनका उपयोग करें।"),
        locale("ar-SA", summary = "اكتشف الموارد والمطالبات والأدوات التي توفرها خوادم MCP واستخدمها."),
        locale("pt-BR", summary = "Descubra e use recursos, prompts e ferramentas oferecidos por servidores MCP.")
    ),
    settings = McpConfig,
    settings_default = default_mcp_config(),
    settings_metadata = mcp_settings_metadata(),
)]
impl McpPlugin {
    pub(crate) fn new(manager: Arc<McpConnectionManager>) -> Self {
        Self {
            manager,
            host: Default::default(),
        }
    }

    #[hook(
        init,
        summary = "Initialize MCP connections",
        help = "Binds the permission-aware host used to discover and manage MCP connections.",
        translations(
            locale(
                "zh-CN",
                summary = "初始化MCP 连接",
                help = "准备MCP 连接功能并连接所需的 Host 服务。"
            ),
            locale(
                "zh-TW",
                summary = "初始化MCP 連線",
                help = "準備MCP 連線功能並連接所需的 Host 服務。"
            ),
            locale(
                "fr-FR",
                summary = "Initialiser les connexions MCP",
                help = "Prépare les connexions MCP et connecte les services hôtes nécessaires."
            ),
            locale(
                "es-ES",
                summary = "Inicializar las conexiones MCP",
                help = "Prepara las conexiones MCP y conecta los servicios del host necesarios."
            ),
            locale(
                "pt-BR",
                summary = "Inicializar as conexões MCP",
                help = "Prepara as conexões MCP e conecta os serviços necessários do host."
            ),
            locale(
                "de-DE",
                summary = "Die MCP-Verbindungen initialisieren",
                help = "Bereitet die MCP-Verbindungen vor und verbindet die erforderlichen Host-Dienste."
            ),
            locale(
                "ja-JP",
                summary = "MCP 接続を初期化",
                help = "必要なホストサービスに接続し、MCP 接続を利用できるようにします。"
            ),
            locale(
                "ko-KR",
                summary = "MCP 연결 초기화",
                help = "필요한 호스트 서비스에 연결하고 MCP 연결 기능을 준비합니다."
            ),
            locale(
                "hi-IN",
                summary = "MCP कनेक्शन प्रारंभ करें",
                help = "“MCP कनेक्शन” के लिए ज़रूरी होस्ट सेवाओं से जुड़कर संबंधित कार्यक्षमता तैयार करता है।"
            ),
            locale(
                "ar-SA",
                summary = "تهيئة اتصالات MCP",
                help = "يُعِدّ اتصالات MCP ويربط خدمات المضيف اللازمة."
            )
        )
    )]
    async fn init(
        &self,
        _ctx: agena_plugin_host::sdk::InitContext,
        host: Arc<dyn agena_plugin_host::sdk::HostClient>,
    ) -> SdkResult<agena_plugin_host::sdk::InitOutcome> {
        self.host
            .set(host)
            .map_err(|_| PluginError::internal("MCP permission host already initialized"))?;
        Ok(InitOutcome::ack(agena_plugin_host::sdk::Plugin::manifest(
            self,
        )))
    }

    #[tool(
        tags(query, mcp, discovery, read_only),
        name = "resources.list",
        summary = "List MCP resources from one server.",
        translations(
            locale("zh-CN", summary = "列出一个 MCP 服务器提供的资源。"),
            locale("zh-TW", summary = "列出一個 MCP 伺服器提供的資源。"),
            locale(
                "ja-JP",
                summary = "1 台の MCP サーバーが提供するリソースを一覧表示します。"
            ),
            locale("ko-KR", summary = "MCP 서버 하나가 제공하는 리소스를 나열합니다."),
            locale("fr-FR", summary = "Lister les ressources d’un serveur MCP."),
            locale("de-DE", summary = "MCP-Ressourcen eines Servers auflisten."),
            locale("es-ES", summary = "Enumera los recursos de un servidor MCP."),
            locale("hi-IN", summary = "एक MCP सर्वर के संसाधनों की सूची दें।"),
            locale("ar-SA", summary = "اعرض موارد خادم MCP واحد."),
            locale("pt-BR", summary = "Liste os recursos de um servidor MCP.")
        )
    )]
    async fn invoke_resources_list(
        &self,
        context: &ToolInvokeContext<'_>,
        input: &McpServerInput,
    ) -> SdkResult<ToolInvokeOutput> {
        if let Some(connection) = self.app_connection(context, Some(&input.server)).await? {
            return connection.list_resources(input.cursor.clone()).await;
        }
        let manager = self.authorize_server(&input.server).await?;
        let result = manager
            .list_resources(&input.server, input.cursor.clone())
            .await
            .map_err(|err| {
                PluginError::internal(format!("mcp:{}:resources:list failed: {err}", input.server))
            })?;
        list_resources_output(&input.server, result)
    }

    #[tool(
        tags(query, mcp, discovery, read_only),
        name = "resources.templates.list",
        summary = "List MCP resource templates from one server.",
        translations(
            locale("zh-CN", summary = "列出一个 MCP 服务器提供的资源模板。"),
            locale("zh-TW", summary = "列出一個 MCP 伺服器提供的資源範本。"),
            locale(
                "ja-JP",
                summary = "1 台の MCP サーバーが提供するリソーステンプレートを一覧表示します。"
            ),
            locale(
                "ko-KR",
                summary = "MCP 서버 하나가 제공하는 리소스 템플릿을 나열합니다."
            ),
            locale(
                "fr-FR",
                summary = "Lister les modèles de ressources d’un serveur MCP."
            ),
            locale("de-DE", summary = "Ressourcenvorlagen eines MCP-Servers auflisten."),
            locale(
                "es-ES",
                summary = "Enumera las plantillas de recursos de un servidor MCP."
            ),
            locale("hi-IN", summary = "एक MCP सर्वर के संसाधन टेम्पलेट की सूची दें।"),
            locale("ar-SA", summary = "اعرض قوالب الموارد من خادم MCP واحد."),
            locale("pt-BR", summary = "Liste os modelos de recursos de um servidor MCP.")
        )
    )]
    async fn invoke_resource_templates_list(
        &self,
        context: &ToolInvokeContext<'_>,
        input: &McpServerInput,
    ) -> SdkResult<ToolInvokeOutput> {
        if let Some(connection) = self.app_connection(context, Some(&input.server)).await? {
            return connection.list_resource_templates(input.cursor.clone()).await;
        }
        let manager = self.authorize_server(&input.server).await?;
        let result = manager
            .list_resource_templates(&input.server, input.cursor.clone())
            .await
            .map_err(|err| {
                PluginError::internal(format!(
                    "mcp:{}:resources:templates:list failed: {err}",
                    input.server
                ))
            })?;
        list_resource_templates_output(&input.server, result)
    }

    #[tool(
        tags(query, mcp, read_only),
        name = "resources.read",
        summary = "Read one MCP resource by URI.",
        translations(
            locale("zh-CN", summary = "通过 URI 读取一个 MCP 资源。"),
            locale("zh-TW", summary = "透過 URI 讀取一個 MCP 資源。"),
            locale("ja-JP", summary = "URI を指定して MCP リソースを 1 つ読み取ります。"),
            locale("ko-KR", summary = "URI로 MCP 리소스 하나를 읽습니다."),
            locale("fr-FR", summary = "Lire une ressource MCP à partir de son URI."),
            locale("de-DE", summary = "Eine MCP-Ressource über ihre URI lesen."),
            locale("es-ES", summary = "Lee un recurso MCP mediante su URI."),
            locale("hi-IN", summary = "URI के ज़रिए एक MCP संसाधन पढ़ें।"),
            locale("ar-SA", summary = "اقرأ مورد MCP واحدًا باستخدام URI."),
            locale("pt-BR", summary = "Leia um recurso MCP pela URI.")
        )
    )]
    async fn invoke_resources_read(
        &self,
        context: &ToolInvokeContext<'_>,
        input: &ReadResourceInput,
    ) -> SdkResult<ToolInvokeOutput> {
        if let Some(connection) = self.app_connection(context, Some(&input.server)).await? {
            return self.read_app_resource(input, connection).await;
        }
        if agena_mcp_client::apps::is_app_uri(&input.uri) {
            return Err(PluginError::invalid_params(
                "Open this MCP App in its transcript card.",
            ));
        }
        let manager = self.authorize_server(&input.server).await?;
        let mut result = manager
            .read_resource_with_elicitation(&input.server, input.uri.as_str(), Some(self))
            .await
            .map_err(|err| {
                PluginError::internal(format!(
                    "mcp:{}:resources:read '{}' failed: {err}",
                    input.server, input.uri
                ))
            })?;
        result
            .contents
            .retain(|item| !apps::is_app_content(&item.uri, item.mime_type.as_deref()));
        read_resource_output(&input.server, input.uri.as_str(), result)
    }

    #[tool(
        tags(query, mcp, discovery, read_only),
        name = "resources.directory.list",
        summary = "List direct children of a resource directory on an MCP server with Skills directory support.",
        translations(locale(
            "zh-CN",
            summary = "列出支持 MCP Skills 目录协议的服务器上某个资源目录的直接子项。"
        ))
    )]
    async fn invoke_resource_directory_list(
        &self,
        input: &McpResourceDirectoryInput,
    ) -> SdkResult<ToolInvokeOutput> {
        let server = self.resolve_skill_server(&input.server).await?;
        let manager = self.authorize_server(&server).await?;
        let result = manager
            .list_resource_directory(&server, &input.uri, input.cursor.clone())
            .await
            .map_err(|error| PluginError::internal_error(&error))?;
        list_resources_output(&input.server, result)
    }

    #[tool(
        tags(query, mcp, discovery, read_only),
        name = "skills.list",
        summary = "Discover Agent Skills published by one MCP server, without downloading their files.",
        translations(locale(
            "zh-CN",
            summary = "发现一个 MCP 服务器发布的技能，仅读取目录信息。"
        ))
    )]
    async fn invoke_skills_list(&self, input: &McpServerInput) -> SdkResult<ToolInvokeOutput> {
        self.list_remote_skills(input).await
    }

    #[tool(
        tags(query, mcp, read_only),
        name = "skills.read",
        summary = "Read an MCP skill document or supporting file after user approval, verifying metadata and any published digest.",
        translations(locale(
            "zh-CN",
            summary = "经用户同意后，读取 MCP 技能文档或配套文件，并校验元数据与服务端提供的摘要。"
        ))
    )]
    async fn invoke_skills_read(
        &self,
        context: &ToolInvokeContext<'_>,
        input: &McpSkillReadInput,
    ) -> SdkResult<ToolInvokeOutput> {
        self.read_remote_skill(context, input).await
    }

    #[tool(
        tags(query, mcp, discovery, read_only),
        name = "prompts.list",
        summary = "List MCP prompt templates from one server.",
        translations(
            locale("zh-CN", summary = "列出一个 MCP 服务器提供的提示模板。"),
            locale("zh-TW", summary = "列出一個 MCP 伺服器提供的提示範本。"),
            locale(
                "ja-JP",
                summary = "1 台の MCP サーバーが提供するプロンプトテンプレートを一覧表示します。"
            ),
            locale(
                "ko-KR",
                summary = "MCP 서버 하나가 제공하는 프롬프트 템플릿을 나열합니다."
            ),
            locale("fr-FR", summary = "Lister les modèles de prompt d’un serveur MCP."),
            locale("de-DE", summary = "Prompt-Vorlagen eines MCP-Servers auflisten."),
            locale(
                "es-ES",
                summary = "Enumera las plantillas de prompts de un servidor MCP."
            ),
            locale("hi-IN", summary = "एक MCP सर्वर के प्रॉम्प्ट टेम्पलेट की सूची दें।"),
            locale("ar-SA", summary = "اعرض قوالب الطلبات من خادم MCP واحد."),
            locale("pt-BR", summary = "Liste os modelos de prompt de um servidor MCP.")
        )
    )]
    async fn invoke_prompts_list(&self, input: &McpServerInput) -> SdkResult<ToolInvokeOutput> {
        let manager = self.authorize_server(&input.server).await?;
        let result = manager
            .list_prompts(&input.server, input.cursor.clone())
            .await
            .map_err(|err| {
                PluginError::internal(format!("mcp:{}:prompts:list failed: {err}", input.server))
            })?;
        list_prompts_output(&input.server, result)
    }

    #[tool(
        tags(query, mcp, read_only),
        name = "prompts.get",
        summary = "Fetch one MCP prompt template.",
        translations(
            locale("zh-CN", summary = "获取一个 MCP 提示模板。"),
            locale("zh-TW", summary = "取得一個 MCP 提示範本。"),
            locale("ja-JP", summary = "MCP のプロンプトテンプレートを 1 つ取得します。"),
            locale("ko-KR", summary = "MCP 프롬프트 템플릿 하나를 가져옵니다."),
            locale("fr-FR", summary = "Récupérer un modèle de prompt MCP."),
            locale("de-DE", summary = "Eine MCP-Prompt-Vorlage abrufen."),
            locale("es-ES", summary = "Obtiene una plantilla de prompt MCP."),
            locale("hi-IN", summary = "एक MCP प्रॉम्प्ट टेम्पलेट प्राप्त करें।"),
            locale("ar-SA", summary = "اجلب قالب طلب واحدًا من MCP."),
            locale("pt-BR", summary = "Obtenha um modelo de prompt MCP.")
        )
    )]
    async fn invoke_prompts_get(&self, input: &GetPromptInput) -> SdkResult<ToolInvokeOutput> {
        let manager = self.authorize_server(&input.server).await?;
        let result = manager
            .get_prompt_with_elicitation(
                &input.server,
                input.name.as_str(),
                input.arguments.clone(),
                Some(self),
            )
            .await
            .map_err(|err| {
                PluginError::internal(format!(
                    "mcp:{}:prompts:get '{}' failed: {err}",
                    input.server, input.name
                ))
            })?;
        get_prompt_output(&input.server, input.name.as_str(), result)
    }

    #[tool(
        tags(execute, mcp, mutate),
        name = "apps.call",
        summary = "Call a tool published by an open MCP App in this session."
    )]
    async fn invoke_app_view_tool(
        &self,
        context: &ToolInvokeContext<'_>,
        input: &CallAppToolInput,
    ) -> SdkResult<ToolInvokeOutput> {
        let target = input
            .target
            .parse()
            .map_err(|_| PluginError::invalid_params("Invalid MCP App tool identity."))?;
        let host = self
            .host
            .get()
            .ok_or_else(|| PluginError::internal("MCP permission host is not initialized"))?;
        let called = host
            .call_mcp_app_view_tool(target, input.arguments.clone(), context.cancellation.clone())
            .await?;
        let mut result: CallToolResult = serde_json::from_value(called.result)
            .map_err(|_| PluginError::invalid_params("Invalid MCP App tool response."))?;
        result.meta = None;
        invoke_tool_output(&called.app, &called.name, result)
    }

    #[tool(
        tags(execute, mcp, mutate),
        name = "tools.call",
        summary = "Call one discovered MCP tool.",
        stream = invoke_tools_call_stream,
        translations(
            locale("zh-CN", summary = "调用一个已发现的 MCP 工具。"),
            locale("zh-TW", summary = "呼叫一個已探索的 MCP 工具。"),
            locale("ja-JP", summary = "検出済みの MCP ツールを 1 つ呼び出します。"),
            locale("ko-KR", summary = "검색된 MCP 도구 하나를 호출합니다."),
            locale("fr-FR", summary = "Appeler un outil MCP découvert."),
            locale("de-DE", summary = "Ein gefundenes MCP-Werkzeug aufrufen."),
            locale("es-ES", summary = "Llama a una herramienta MCP detectada."),
            locale("hi-IN", summary = "पहचाने गए MCP टूल को कॉल करें।"),
            locale("ar-SA", summary = "استدعِ أداة MCP تم اكتشافها."),
            locale("pt-BR", summary = "Chame uma ferramenta MCP descoberta.")
        )
    )]
    async fn invoke_tools_call(
        &self,
        context: &ToolInvokeContext<'_>,
        input: &CallToolInput,
    ) -> SdkResult<ToolInvokeOutput> {
        self.run_tools_call(context, input, None).await
    }

    async fn invoke_tools_call_stream(
        &self,
        context: &ToolInvokeContext<'_>,
        input: &CallToolInput,
        sink: agena_plugin_host::sdk::ToolStreamSink,
    ) -> SdkResult<ToolInvokeOutput> {
        self.run_tools_call(context, input, Some(&sink)).await
    }

    async fn run_tools_call(
        &self,
        context: &ToolInvokeContext<'_>,
        input: &CallToolInput,
        sink: Option<&agena_plugin_host::sdk::ToolStreamSink>,
    ) -> SdkResult<ToolInvokeOutput> {
        let app_task = agena_plugin_host::sdk::host_api::current_host_callback_context()
            .and_then(|context| context.mcp_app)
            .and_then(|binding| binding.server_task);
        let app = self.app_connection(context, Some(&input.server));
        let connection = if let Some(task) = &app_task {
            tokio::select! {
                biased;
                _ = task.cancellation().cancelled() => return Err(PluginError::from_kind(
                    agena_plugin_host::sdk::PluginErrorKind::Cancelled, "MCP App task cancelled",
                )),
                connection = app => connection?,
            }
        } else {
            app.await?
        };
        if let Some(connection) = connection {
            return self.call_app_tool(input, connection, app_task.as_ref()).await;
        }
        if let Some(output) = self.invoke_on_demand_tool(context, input, sink).await? {
            return Ok(output);
        }
        let name = input.name.trim();
        if name.is_empty() {
            return Err(PluginError::invalid_params(
                "MCP tool name must not be empty",
            ));
        }
        let manager = self.authorize_server(&input.server).await?;
        self.call_remote_tool(context, &manager, input, name, sink)
            .await
    }

    async fn call_remote_tool(
        &self,
        context: &ToolInvokeContext<'_>,
        manager: &McpConnectionManager,
        input: &CallToolInput,
        name: &str,
        sink: Option<&agena_plugin_host::sdk::ToolStreamSink>,
    ) -> SdkResult<ToolInvokeOutput> {
        let descriptor = self
            .model_tool_descriptor(manager, &input.server, name)
            .await?;
        if !tool_visible_to(&descriptor, "model") {
            return Err(PluginError::invalid_params(
                "The MCP tool is unavailable to the model.",
            ));
        }
        let mut setup = None;
        if app_resource_uri(&descriptor).is_some() && context.session_id > 0 && context.call_id > 0
        {
            let spec = manager
                .server_spec(&input.server)
                .await
                .map_err(|error| PluginError::internal_error(&error))?;
            match self.prepare_app_http(context, &input.server, &spec).await {
                Ok(Some(candidate)) => {
                    let offered = candidate
                        .manager
                        .connected_tools(&input.server)
                        .await
                        .map_err(|error| PluginError::internal_error(&error))?;
                    if offered.iter().any(|tool| {
                        tool.name == name
                            && tool_visible_to(tool, "model")
                            && app_resource_uri(tool) == app_resource_uri(&descriptor)
                    }) {
                        setup = Some(candidate);
                    }
                }
                Ok(None) => {}
                Err(error) => {
                    tracing::debug!(server = %input.server, kind = ?error.kind, "MCP App HTTP retention setup unavailable")
                }
            }
        }
        let manager = setup
            .as_ref()
            .map_or(manager, |setup| setup.manager.as_ref());
        let (mut result, peer_id) = if let Some(sink) = sink {
            let (tx, mut rx) =
                tokio::sync::mpsc::unbounded_channel::<Option<agena_domain::DocumentMutation>>();
            let call_fut = async move {
                let tool_label = name.to_owned();
                let task_tx = tx.clone();
                let task_step = std::sync::atomic::AtomicU64::new(0);
                let task_progress = move |task| {
                    let completed =
                        task_step.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                    let info = serde_json::to_value(task).unwrap_or_default();
                    let status = info["status"].as_str().unwrap_or("working");
                    let phase = info["statusMessage"]
                        .as_str()
                        .map(str::trim)
                        .filter(|msg| !msg.is_empty())
                        .map(str::to_owned)
                        .unwrap_or_else(|| format!("MCP task ({tool_label}): {status}"))
                        .chars()
                        .take(256)
                        .collect();
                    let _ = task_tx.send(Some(agena_domain::DocumentMutation::Progress {
                        block_id: "mcp-progress".into(),
                        phase,
                        completed,
                        total: None,
                        unit: Some("updates".into()),
                    }));
                };
                let notify_tx = tx.clone();
                let notify_label = name.to_owned();
                let notify_progress = std::sync::Arc::new(
                    move |update: agena_mcp_client::McpProgressUpdate| {
                        let (completed, total, unit) =
                            normalize_mcp_progress(update.progress, update.total);
                        let phase = update
                            .message
                            .filter(|msg| !msg.trim().is_empty())
                            .unwrap_or_else(|| format!("Running {notify_label}"))
                            .chars()
                            .take(256)
                            .collect();
                        let _ = notify_tx.send(Some(agena_domain::DocumentMutation::Progress {
                            block_id: "mcp-progress".into(),
                            phase,
                            completed,
                            total,
                            unit,
                        }));
                    },
                );
                let observer = agena_mcp_client::manager::McpTaskObserver {
                    legacy_ttl_ms: None,
                    cancellation: &context.cancellation,
                    progress: &task_progress,
                    notification_progress: Some(notify_progress),
                    view: None,
                };
                let outcome = manager
                    .call_tool_observed_with_peer(
                        &input.server,
                        name,
                        empty_object_to_none(input.arguments.clone()),
                        Some(self),
                        Some(&observer),
                    )
                    .await;
                let _ = tx.send(None);
                outcome
            };
            let drain_fut = async {
                while let Some(Some(event)) = rx.recv().await {
                    sink.chunk(agena_plugin_host::sdk::ToolStreamChunk {
                        stream_id: sink.stream_id().to_owned(),
                        payload: agena_domain::ContentInput::Structured { event },
                    })
                    .await;
                }
            };
            let (outcome, ()) = tokio::join!(call_fut, drain_fut);
            outcome.map_err(|err| {
                PluginError::internal(format!(
                    "mcp:{}:tool:{} call failed: {err}",
                    input.server, name
                ))
            })?
        } else {
            manager
                .call_tool_with_peer(
                    &input.server,
                    name,
                    empty_object_to_none(input.arguments.clone()),
                    Some(self),
                )
                .await
                .map_err(|err| {
                    PluginError::internal(format!(
                        "mcp:{}:tool:{} call failed: {err}",
                        input.server, name
                    ))
                })?
        };
        result.content.retain(|block| !apps::is_app_block(block));
        if app_resource_uri(&descriptor).is_none() {
            return invoke_tool_output(&input.server, name, result);
        }
        let result_meta = result.meta.take();
        let mut output = invoke_tool_output(&input.server, name, result)?;
        if context.session_id > 0 && context.call_id > 0 {
            let workspace = std::path::Path::new(context.workspace_root);
            let spec = manager
                .server_spec(&input.server)
                .await
                .map_err(|error| PluginError::internal_error(&error))?;
            let binding = match spec {
                agena_mcp_client::ServerSpec::Stdio { .. } => {
                    let Ok(source) = self
                        .manager
                        .app_stdio_spec(context.session_id, &input.server, workspace, peer_id)
                        .await
                    else {
                        return Ok(output);
                    };
                    McpAppBinding::issue_stdio(
                        context.session_id,
                        context.call_id,
                        &input.server,
                        &descriptor,
                        &source,
                        peer_id,
                    )
                    .await
                }
                agena_mcp_client::ServerSpec::Http { .. } => {
                    let requires_original_peer =
                        manager.app_requires_original_peer(&input.server).await;
                    let binding = McpAppBinding::issue(
                        context.session_id,
                        context.call_id,
                        &input.server,
                        &descriptor,
                        &spec,
                        requires_original_peer,
                    )
                    .await;
                    let retained = if let Some(setup) = &setup
                        && binding.is_some()
                    {
                        self.manager
                            .retain_app_http_connection(
                                context.session_id,
                                context.call_id,
                                &input.server,
                                workspace,
                                setup.manager.clone(),
                            )
                            .await
                            .is_some()
                    } else {
                        false
                    };
                    binding.filter(|_| !requires_original_peer || retained)
                }
            };
            if let Some(binding) = binding {
                output.metadata.insert(
                    APP_METADATA_KEY.into(),
                    serde_json::to_string(&binding)
                        .map_err(|error| PluginError::internal_error(&error))?,
                );
                if let Some(meta) = result_meta
                    .map(|meta| meta.to_string())
                    .filter(|meta| meta.len() <= 64 * 1024)
                {
                    output.metadata.insert(APP_RESULT_METADATA_KEY.into(), meta);
                }
            }
        }
        Ok(output)
    }

    #[tool(
        tags(query, mcp, discovery, read_only),
        name = "tools.search",
        summary = "Search the current MCP tool index without expanding all schemas.",
        translations(
            locale("zh-CN", summary = "搜索当前 MCP 工具索引，无需展开所有工具结构。"),
            locale("zh-TW", summary = "搜尋目前的 MCP 工具索引，不必展開所有工具結構。"),
            locale(
                "ja-JP",
                summary = "すべてのスキーマを展開せずに、現在の MCP ツール索引を検索します。"
            ),
            locale(
                "ko-KR",
                summary = "모든 스키마를 펼치지 않고 현재 MCP 도구 색인을 검색합니다."
            ),
            locale(
                "fr-FR",
                summary = "Rechercher dans l’index MCP actuel sans développer tous les schémas."
            ),
            locale(
                "de-DE",
                summary = "Den aktuellen MCP-Werkzeugindex durchsuchen, ohne alle Schemas zu laden."
            ),
            locale(
                "es-ES",
                summary = "Busca en el índice actual de herramientas MCP sin desplegar todos los esquemas."
            ),
            locale("hi-IN", summary = "सभी स्कीमा खोले बिना मौजूदा MCP टूल इंडेक्स खोजें।"),
            locale(
                "ar-SA",
                summary = "ابحث في فهرس أدوات MCP الحالي دون تحميل جميع المخططات."
            ),
            locale(
                "pt-BR",
                summary = "Pesquise o índice atual de ferramentas MCP sem expandir todos os esquemas."
            )
        )
    )]
    async fn invoke_tools_search(
        &self,
        context: &ToolInvokeContext<'_>,
        input: &McpToolSearchInput,
    ) -> SdkResult<ToolInvokeOutput> {
        if let Some(connection) = self.app_connection(context, None).await? {
            return Self::list_app_tools(input.catalog_offset, connection);
        }
        // Discovery must respect the same exact server/tool boundary as calls.
        // A missing scope lookup fails closed instead of returning the global
        // catalog to a channel member. Normal local sessions have no authority.
        let channel = self.discovery_channel().await?;
        if input.on_demand_catalog {
            return self.on_demand_catalog(input, channel.as_ref()).await;
        }
        let query = input.query.trim().to_ascii_lowercase();
        let mut tools = self
            .scoped_tools(channel.as_ref())
            .await?
            .into_iter()
            .filter_map(|(server, tool)| {
                if !tool_visible_to(&tool, "model") {
                    return None;
                }
                if channel.as_ref().is_some_and(|authority| {
                    !authority.allows_mcp_tool(
                        &server,
                        &tool.name,
                        chrono::Utc::now().timestamp_millis(),
                    )
                }) {
                    return None;
                }
                let haystack = format!(
                    "{} {} {} {}",
                    server,
                    tool.name,
                    tool.aliases.join(" "),
                    tool.description.as_deref().unwrap_or_default()
                )
                .to_ascii_lowercase();
                if !query.is_empty() && !haystack.contains(query.as_str()) {
                    return None;
                }
                let score = usize::from(tool.name.eq_ignore_ascii_case(query.as_str())) * 100
                    + usize::from(tool.name.to_ascii_lowercase().contains(query.as_str())) * 10
                    + usize::from(haystack.contains(query.as_str()));
                Some((score, server, tool))
            })
            .collect::<Vec<_>>();
        tools.sort_by(|left, right| {
            right
                .0
                .cmp(&left.0)
                .then_with(|| left.1.cmp(&right.1))
                .then_with(|| left.2.name.cmp(&right.2.name))
        });
        tools.truncate(input.limit as usize);
        let results = tools
            .into_iter()
            .map(|(_, server, tool)| {
                let mut result = serde_json::json!({
                    "server": server,
                    "name": tool.name,
                    "title": tool.title,
                    "description": tool.description,
                    "input_schema": tool.input_schema,
                    "output_schema": tool.output_schema,
                    "annotations": tool.annotations,
                    "risk_hint": mcp_annotation_risk(tool.annotations.as_ref()),
                });
                if !tool.aliases.is_empty() {
                    result["aliases"] = serde_json::json!(tool.aliases);
                }
                result
            })
            .collect::<Vec<_>>();
        let fingerprint = mcp_tool_index_fingerprint(&results);
        Ok(ToolInvokeOutput::from_parts(
            if input.query.trim().is_empty() {
                "Search MCP tools".to_string()
            } else {
                format!("Search MCP tools · {}", input.query.trim())
            },
            format!("{} tools matched", results.len()),
            if results.is_empty() {
                format!("No MCP tools matched {:?}.", input.query)
            } else {
                results
                    .iter()
                    .map(|result| {
                        format!(
                            "- {}/{}: {}",
                            result["server"].as_str().unwrap_or_default(),
                            result["name"].as_str().unwrap_or_default(),
                            result["description"].as_str().unwrap_or_default(),
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            },
            Some(serde_json::json!({
                "query": input.query,
                "results": results,
                "fingerprint": fingerprint,
            })),
            std::collections::BTreeMap::from([
                ("result_count".to_string(), results.len().to_string()),
                ("fingerprint".to_string(), fingerprint),
            ]),
            Vec::new(),
        ))
    }

    #[tool(
        tags(query, mcp, discovery, read_only),
        name = "servers.status",
        summary = "Inspect configured MCP connection health and discovered tool counts.",
        translations(
            locale("zh-CN", summary = "查看已配置 MCP 连接的健康状态和已发现工具数量。"),
            locale("zh-TW", summary = "檢視已設定 MCP 連線的健康狀態與已探索工具數量。"),
            locale(
                "ja-JP",
                summary = "設定済み MCP 接続の状態と検出済みツール数を確認します。"
            ),
            locale(
                "ko-KR",
                summary = "구성된 MCP 연결 상태와 검색된 도구 수를 확인합니다."
            ),
            locale(
                "fr-FR",
                summary = "Vérifier l’état des connexions MCP et le nombre d’outils détectés."
            ),
            locale(
                "de-DE",
                summary = "Status der MCP-Verbindungen und Anzahl gefundener Werkzeuge prüfen."
            ),
            locale(
                "es-ES",
                summary = "Consulta el estado de las conexiones MCP y el número de herramientas detectadas."
            ),
            locale(
                "hi-IN",
                summary = "कॉन्फ़िगर किए गए MCP कनेक्शन की स्थिति और मिले टूल की संख्या देखें।"
            ),
            locale(
                "ar-SA",
                summary = "افحص حالة اتصالات MCP المُهيأة وعدد الأدوات المكتشفة."
            ),
            locale(
                "pt-BR",
                summary = "Verifique a saúde das conexões MCP e a quantidade de ferramentas descobertas."
            )
        )
    )]
    async fn invoke_servers_status(&self) -> SdkResult<ToolInvokeOutput> {
        let statuses = self.scoped_statuses().await?;
        let text = if statuses.is_empty() {
            "No MCP servers configured.".to_string()
        } else {
            statuses
                .iter()
                .map(|status| {
                    format!(
                        "- {}: {} ({} tools){}{}",
                        status.name,
                        if status.connected {
                            "connected"
                        } else {
                            "disconnected"
                        },
                        status.tool_count,
                        status
                            .last_failure
                            .as_ref()
                            .map(|failure| format!(" — {}", failure.user.fallback))
                            .or_else(|| {
                                status
                                    .last_refresh_failure
                                    .as_ref()
                                    .map(|failure| format!(" — {}", failure.user.fallback))
                            })
                            .unwrap_or_default(),
                        status_summary_suffix(status)
                    )
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
        Ok(ToolInvokeOutput::from_parts(
            "MCP server status",
            format!(
                "{} of {} connected · {} tools",
                statuses.iter().filter(|status| status.connected).count(),
                statuses.len(),
                statuses
                    .iter()
                    .map(|status| status.tool_count)
                    .sum::<usize>()
            ),
            text,
            Some(
                serde_json::json!({ "servers": statuses.iter().map(|status| serde_json::json!({
                "name": status.name,
                "connected": status.connected,
                "tool_count": status.tool_count,
                "network_target": status.network_target,
                "last_failure": status.last_failure.as_ref().map(agena_failure::UserProblem::from),
                "tool_generation": status.tool_generation,
                "resource_generation": status.resource_generation,
                "prompt_generation": status.prompt_generation,
                "last_refresh_failure": status.last_refresh_failure.as_ref().map(agena_failure::UserProblem::from),
                "reconnect_supervisor_running": status.reconnect_supervisor_running,
                "auth_mode": status.auth_mode.as_str(),
                "oauth_health": status.oauth_health.as_ref().map(|health| serde_json::json!({
                    "credential_state": health.credential_state.as_str(),
                    "expiry_state": health.expiry_state.map(|state| state.as_str()),
                    "refresh_available": health.refresh_available,
                    "recommendation": oauth_health_recommendation(health),
                })),
                "credential_conflict": status.credential_conflict.map(|conflict| serde_json::json!({
                    "state": conflict.as_str(),
                    "recommendation": conflict.recommendation(),
                })),
            })).collect::<Vec<_>>() }),
            ),
            std::collections::BTreeMap::new(),
            Vec::new(),
        ))
    }

    #[tool(
        tags(mutate, mcp),
        name = "servers.reconnect",
        summary = "Reconnect one configured MCP server and refresh its tool cache.",
        translations(
            locale("zh-CN", summary = "重新连接一个已配置的 MCP 服务器并刷新工具缓存。"),
            locale("zh-TW", summary = "重新連線至一個已設定的 MCP 伺服器並更新工具快取。"),
            locale(
                "ja-JP",
                summary = "設定済み MCP サーバーに再接続し、ツールキャッシュを更新します。"
            ),
            locale(
                "ko-KR",
                summary = "구성된 MCP 서버 하나에 다시 연결하고 도구 캐시를 새로 고칩니다."
            ),
            locale(
                "fr-FR",
                summary = "Reconnecter un serveur MCP configuré et actualiser son cache d’outils."
            ),
            locale(
                "de-DE",
                summary = "Einen konfigurierten MCP-Server erneut verbinden und den Werkzeugcache aktualisieren."
            ),
            locale(
                "es-ES",
                summary = "Reconecta un servidor MCP configurado y actualiza su caché de herramientas."
            ),
            locale(
                "hi-IN",
                summary = "कॉन्फ़िगर किए गए MCP सर्वर से फिर जुड़ें और टूल कैश ताज़ा करें।"
            ),
            locale(
                "ar-SA",
                summary = "أعد الاتصال بخادم MCP مُهيأ وحدّث ذاكرة أدواته المؤقتة."
            ),
            locale(
                "pt-BR",
                summary = "Reconecte um servidor MCP configurado e atualize o cache de ferramentas."
            )
        )
    )]
    async fn invoke_servers_reconnect(
        &self,
        input: &McpServerNameInput,
    ) -> SdkResult<ToolInvokeOutput> {
        let manager = self.authorize_server(&input.server).await?;
        manager
            .reconnect(input.server.as_str())
            .await
            .map_err(|error| {
                PluginError::internal(format!("mcp:{} reconnect failed: {error}", input.server))
            })?;
        let status = manager
            .statuses()
            .await
            .into_iter()
            .find(|status| status.name == input.server);
        Ok(ToolInvokeOutput::from_parts(
            format!("MCP reconnect {}", input.server),
            status.as_ref().map_or_else(
                || "Reconnected · status unavailable".to_string(),
                |status| {
                    format!(
                        "{} · {} tools",
                        if status.connected {
                            "Connected"
                        } else {
                            "Disconnected"
                        },
                        status.tool_count
                    )
                },
            ),
            format!("Reconnected MCP server '{}'.", input.server),
            Some(serde_json::json!({
                "server": input.server,
                "connected": status.as_ref().is_some_and(|status| status.connected),
                "tool_count": status.as_ref().map_or(0, |status| status.tool_count),
            })),
            std::collections::BTreeMap::new(),
            Vec::new(),
        ))
    }

    #[tool(
        tags(query, mcp, read_only),
        name = "connections.list",
        summary = "List saved global and server-workspace MCP connections with live status."
    )]
    async fn invoke_connection_list(
        &self,
        _input: &ConnectionListInput,
    ) -> SdkResult<ToolInvokeOutput> {
        self.connection_list().await
    }

    #[tool(
        tags(query, mcp, read_only),
        name = "connections.get",
        summary = "Read a connection, its revision and redacted configuration."
    )]
    async fn invoke_connection_get(
        &self,
        input: &ConnectionIdInput,
    ) -> SdkResult<ToolInvokeOutput> {
        self.connection_get(&input.id).await
    }

    #[tool(
        tags(mcp, mutating),
        name = "connections.create",
        summary = "Create a persistent external MCP connection and queue activation."
    )]
    async fn invoke_connection_create(
        &self,
        input: &ConnectionCreateInput,
    ) -> SdkResult<ToolInvokeOutput> {
        self.connection_create(input.request.clone()).await
    }

    #[tool(
        tags(mcp, mutating),
        name = "connections.update",
        summary = "Replace connection configuration using its revision; explicitly preserve returned secret paths."
    )]
    async fn invoke_connection_update(
        &self,
        input: &ConnectionUpdateInput,
    ) -> SdkResult<ToolInvokeOutput> {
        self.connection_update(input.id.clone(), input.request.clone())
            .await
    }

    #[tool(
        tags(mcp, mutating),
        name = "connections.delete",
        summary = "Delete a connection from its scope using its current revision."
    )]
    async fn invoke_connection_delete(
        &self,
        input: &ConnectionDeleteInput,
    ) -> SdkResult<ToolInvokeOutput> {
        self.connection_delete(input.id.clone(), input.expected_revision.clone())
            .await
    }

    #[tool(
        tags(mcp, mutating),
        name = "connections.set_enabled",
        summary = "Enable or disable a saved MCP connection and queue activation."
    )]
    async fn invoke_connection_set_enabled(
        &self,
        input: &ConnectionEnabledInput,
    ) -> SdkResult<ToolInvokeOutput> {
        self.connection_set_enabled(input.id.clone(), input.request.clone())
            .await
    }

    #[tool(
        tags(query, mcp, read_only),
        name = "connections.import_preview",
        summary = "Validate native servers or mcpServers JSON and preview redacted candidates without saving."
    )]
    async fn invoke_connection_import_preview(
        &self,
        input: &ConnectionImportPreviewInput,
    ) -> SdkResult<ToolInvokeOutput> {
        self.connection_import_preview(input.request.clone()).await
    }

    #[tool(
        tags(mcp, mutating),
        name = "connections.import",
        summary = "Atomically import selected connections using the preview revision and original document."
    )]
    async fn invoke_connection_import(
        &self,
        input: &ConnectionImportInput,
    ) -> SdkResult<ToolInvokeOutput> {
        self.connection_import(input.request.clone()).await
    }

    #[tool(
        tags(mcp, mutating),
        name = "connections.test",
        summary = "Test an isolated connection and close it; disabled and shadowed copies can be tested."
    )]
    async fn invoke_connection_test(
        &self,
        input: &ConnectionIdInput,
    ) -> SdkResult<ToolInvokeOutput> {
        self.connection_test(&input.id).await
    }

    #[tool(
        tags(mcp, mutating),
        name = "connections.reconnect",
        summary = "Reconnect the effective enabled connection and refresh capabilities."
    )]
    async fn invoke_connection_reconnect(
        &self,
        input: &ConnectionIdInput,
    ) -> SdkResult<ToolInvokeOutput> {
        self.connection_reconnect(&input.id).await
    }

    #[tool(
        tags(mcp, mutating),
        name = "connections.credential.set",
        summary = "Store an encrypted bearer credential for this connection endpoint."
    )]
    async fn invoke_connection_credential_set(
        &self,
        input: &ConnectionCredentialInput,
    ) -> SdkResult<ToolInvokeOutput> {
        self.connection_credential(&input.id, Some(input.token.clone()))
            .await
    }

    #[tool(
        tags(mcp, mutating),
        name = "connections.credential.delete",
        summary = "Delete the stored bearer credential for this connection endpoint."
    )]
    async fn invoke_connection_credential_delete(
        &self,
        input: &ConnectionIdInput,
    ) -> SdkResult<ToolInvokeOutput> {
        self.connection_credential(&input.id, None).await
    }

    #[tool(
        tags(mcp, mutating),
        name = "connections.auth.start",
        summary = "Start OAuth sign-in and return the authorization URL and pending flow ID."
    )]
    async fn invoke_connection_auth_start(
        &self,
        input: &ConnectionAuthStartInput,
    ) -> SdkResult<ToolInvokeOutput> {
        self.connection_auth_start(input).await
    }

    #[tool(
        tags(mcp, mutating),
        name = "connections.auth.complete",
        summary = "Finish a pending OAuth sign-in using the exact returned callback URL."
    )]
    async fn invoke_connection_auth_complete(
        &self,
        input: &ConnectionAuthCompleteInput,
    ) -> SdkResult<ToolInvokeOutput> {
        self.connection_auth_complete(input).await
    }

    #[tool(
        tags(mcp, mutating),
        name = "connections.auth.cancel",
        summary = "Cancel the pending OAuth flow for this connection."
    )]
    async fn invoke_connection_auth_cancel(
        &self,
        input: &ConnectionAuthCancelInput,
    ) -> SdkResult<ToolInvokeOutput> {
        self.connection_auth_clear(&input.id, Some(&input.flow_id))
            .await
    }

    #[tool(
        tags(mcp, mutating),
        name = "connections.auth.logout",
        summary = "Remove stored OAuth credentials while preserving any bearer credential."
    )]
    async fn invoke_connection_auth_logout(
        &self,
        input: &ConnectionIdInput,
    ) -> SdkResult<ToolInvokeOutput> {
        self.connection_auth_clear(&input.id, None).await
    }

    #[tool(
        tags(mcp, mutating),
        name = "connections.bridge.set_enabled",
        summary = "Enable or disable the built-in external MCP bridge in a configuration scope."
    )]
    async fn invoke_connection_bridge_set_enabled(
        &self,
        input: &ConnectionBridgeInput,
    ) -> SdkResult<ToolInvokeOutput> {
        self.connection_bridge(input.request.clone()).await
    }

    #[hook(tool.definition, summary = "Clarify MCP tool documentation", help = "Overrides connection-management tool descriptions to explain their capabilities.",
    translations(
        locale("zh-CN", summary = "完善 MCP 工具说明", help = "调整 MCP 连接管理工具的描述，使其功能更清晰。"),
        locale("zh-TW", summary = "完善 MCP 工具說明", help = "調整 MCP 連線管理工具的描述，讓功能更清楚。"),
        locale("fr-FR", summary = "Clarifier la documentation des outils MCP", help = "Précise la description des outils de gestion des connexions MCP et de leurs fonctions."),
        locale("es-ES", summary = "Aclarar la documentación de herramientas MCP", help = "Ajusta las descripciones de las herramientas de conexión MCP para explicar mejor sus funciones."),
        locale("pt-BR", summary = "Esclarecer a documentação das ferramentas MCP", help = "Ajusta as descrições das ferramentas de conexão MCP para explicar melhor suas funções."),
        locale("de-DE", summary = "MCP-Werkzeugbeschreibungen präzisieren", help = "Passt die Beschreibungen der MCP-Verbindungswerkzeuge an, damit ihre Funktionen klarer werden."),
        locale("ja-JP", summary = "MCP ツールの説明を明確化", help = "MCP 接続管理ツールの説明を調整し、それぞれの機能を明確にします。"),
        locale("ko-KR", summary = "MCP 도구 설명 명확화", help = "MCP 연결 관리 도구의 설명을 조정하여 각 기능을 명확히 합니다."),
        locale("hi-IN", summary = "MCP टूल विवरण स्पष्ट करें", help = "MCP कनेक्शन प्रबंधन टूल के विवरण को उनके कार्यों के अनुरूप स्पष्ट करता है।"),
        locale("ar-SA", summary = "توضيح وصف أدوات MCP", help = "يعدّل أوصاف أدوات إدارة اتصالات MCP لتوضيح وظائفها.")
    )
)]
    async fn tool_definition_patch(
        &self,
        input: ToolDefinitionInput,
    ) -> SdkResult<Option<ToolDefinitionPatch>> {
        if input.plugin_key().to_string() != MCP_PLUGIN_ID {
            return Ok(None);
        }
        if input.tool_name().starts_with("connections.") {
            return Ok(Some(ToolDefinitionPatch {
                summary: None,
                help: Some("Manage Agena connections to external MCP servers. Use connections.list and connections.get before editing; pass returned opaque IDs and current revisions. Global and server-workspace scopes are distinct; workspace copies override complete same-name global definitions. Native configs use transport=stdio with process={command,args,env,cwd,reads,writes,network}, or transport=http with endpoint={url,headers} and optional auth. Return config secrets are [REDACTED]; preserve only unchanged secret_paths explicitly, or replace/remove them. Import mcpServers or native servers JSON with import_preview, then import selected names using the original document and preview revision. Saved changes queue a runtime reload after the originating call; check status after it completes. Use connections.test for an isolated probe, including disabled copies. Use auth.start then auth.complete for OAuth; never infer sign-in success from opening a URL. These tools manage the running server workspace, independently of the selected chat directory.".into()),
                input_schema: None,
                hidden: None,
            }));
        }
        let servers = self.manager.server_names().await;
        let statuses = self.manager.statuses().await;
        let tools = self.manager.all_tools().await;
        let server_count = servers.len();
        let tool_count = tools.len();
        let mut lines = vec![
            "Use `resources.list` to list resources, `resources.templates.list` to list URI templates, `resources.read` to read a resource URI, `prompts.list` to list prompt templates, `prompts.get` to fetch a prompt template, and `tools.call` with `server`, `name`, and optional `arguments` to call a discovered MCP tool. Pass a returned cursor back to the corresponding list tool to continue pagination.".to_string(),
            format!("Currently configured servers: {server_count}."),
        ];
        if servers.is_empty() {
            lines.push("- none".to_string());
        } else {
            for server in &servers {
                lines.push(format!("- {server}"));
            }
        }
        lines.push(format!("Currently discovered MCP tools: {tool_count}."));
        lines.push("Stdio servers are discovered on demand inside the current authorized execution scope; use `tools.search` to populate that scope's catalog.".to_string());
        lines.push(
            "Use `tools.search` to retrieve matching MCP tool schemas from the fingerprinted dynamic index; the full catalog is intentionally not embedded in this help."
                .to_string(),
        );
        let instructed = statuses
            .iter()
            .filter_map(|status| {
                status.instructions.as_deref().map(|instructions| {
                    let bounded = instructions.chars().take(2_000).collect::<String>();
                    format!("Server instructions for `{}`:\n{}", status.name, bounded)
                })
            })
            .collect::<Vec<_>>();
        if !instructed.is_empty() {
            lines.push("MCP servers supplied these initialization instructions:".to_string());
            lines.extend(instructed);
        }

        let summary = match input.tool_name() {
            "resources.list" => Some(format!(
                "List MCP resources from one server. {server_count} server(s) currently available."
            )),
            "tools.call" => Some(format!(
                "Call one discovered MCP tool from {server_count} configured server(s)."
            )),
            _ => None,
        };

        Ok(Some(ToolDefinitionPatch {
            summary,
            help: Some(lines.join("\n")),
            input_schema: None,
            hidden: None,
        }))
    }
}

/// Render only redacted operational state. Do not add credential values or
/// secret-store errors here: this string is visible to the model and terminal UI.
fn status_summary_suffix(status: &agena_mcp_client::McpServerStatus) -> String {
    let mut parts = vec![format!("; auth={}", status.auth_mode.as_str())];
    if let Some(health) = status.oauth_health.as_ref() {
        parts.push(format!(
            "; oauth={}{}",
            health.credential_state.as_str(),
            health
                .expiry_state
                .map(|state| format!("/{}", state.as_str()))
                .unwrap_or_default()
        ));
    }
    if let Some(conflict) = status.credential_conflict {
        parts.push(format!("; credential_conflict={}", conflict.as_str()));
    }
    parts.concat()
}

fn oauth_health_recommendation(health: &agena_mcp_client::OAuthCredentialHealth) -> &'static str {
    use agena_mcp_client::{OAuthCredentialState, OAuthExpiryState};

    match (health.credential_state, health.expiry_state) {
        (OAuthCredentialState::Missing, _) => "run_mcp_login",
        (OAuthCredentialState::Unreadable, _) => "clear_or_reauthenticate",
        (_, Some(OAuthExpiryState::Expired)) => "reconnect_or_reauthenticate",
        (_, Some(OAuthExpiryState::Expiring)) if health.refresh_available == Some(false) => {
            "reauthenticate_before_expiry"
        }
        (_, Some(OAuthExpiryState::Unknown)) => "reconnect_to_verify",
        _ => "none",
    }
}

/// Normalize advisory MCP tool annotations into a stable, non-authoritative
/// risk projection. These hints are never used to relax the bridge's static
/// `mutating` permission tag: third-party metadata may only inform UI,
/// auditing, and future additional approval checks. In particular, an absent
/// or malformed hint remains `medium`, not `low`.
fn mcp_annotation_risk(annotations: Option<&Value>) -> Value {
    let read_only = annotations
        .and_then(|value| value.get("readOnlyHint"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let destructive = annotations
        .and_then(|value| value.get("destructiveHint"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let idempotent = annotations
        .and_then(|value| value.get("idempotentHint"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let open_world = annotations
        .and_then(|value| value.get("openWorldHint"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let level = if destructive || open_world {
        "high"
    } else if read_only {
        "low"
    } else {
        "medium"
    };
    serde_json::json!({
        "level": level,
        "read_only": read_only,
        "destructive": destructive,
        "idempotent": idempotent,
        "open_world": open_world,
        "advisory_only": true,
    })
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, ToolInput, PartialEq, Eq)]
#[input(trim("server"), non_empty("server"))]
#[serde(deny_unknown_fields)]
struct McpServerInput {
    server: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cursor: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, ToolInput, PartialEq, Eq)]
#[input(trim("server"), non_empty("server"))]
#[serde(deny_unknown_fields)]
struct McpServerNameInput {
    server: String,
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, ToolInput, PartialEq, Eq)]
#[input(trim("query"), minimum("limit", 1), maximum("limit", 100))]
#[serde(deny_unknown_fields)]
struct McpToolSearchInput {
    #[serde(default)]
    query: String,
    #[serde(default = "default_mcp_search_limit")]
    limit: u32,
    /// List raw on-demand tool names with short descriptions for use with the
    /// server's loader.
    #[serde(default)]
    on_demand_catalog: bool,
    /// Offset within the matching on-demand catalog entries.
    #[serde(default)]
    catalog_offset: u32,
}

const fn default_mcp_search_limit() -> u32 {
    20
}

fn mcp_tool_index_fingerprint(results: &[serde_json::Value]) -> String {
    let encoded = match serde_json::to_vec(results) {
        Ok(encoded) => encoded,
        Err(error) => {
            tracing::error!(
                diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                    "serialize MCP tool-search index fingerprint",
                    &error,
                ),
                "MCP tool-search index fingerprint is using a debug fallback"
            );
            format!("{results:?}").into_bytes()
        }
    };
    hex::encode(Sha256::digest(encoded))
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, ToolInput, PartialEq)]
#[input(trim("target"), non_empty("target"))]
#[serde(deny_unknown_fields)]
struct CallAppToolInput {
    target: String,
    #[serde(default)]
    arguments: serde_json::Map<String, Value>,
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, ToolInput, PartialEq)]
#[input(trim("server"), non_empty("server", "name"))]
#[serde(deny_unknown_fields)]
struct CallToolInput {
    server: String,
    name: String,
    #[serde(default)]
    arguments: Option<Value>,
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, ToolInput, PartialEq, Eq)]
#[input(trim("server", "uri"), non_empty("server", "uri"))]
#[serde(deny_unknown_fields)]
pub(super) struct ReadResourceInput {
    server: String,
    uri: String,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema, ToolInput, Clone, PartialEq, Eq)]
#[input(trim("server", "name"), non_empty("server", "name"))]
#[serde(deny_unknown_fields)]
pub(super) struct GetPromptInput {
    server: String,
    name: String,
    #[serde(default)]
    arguments: Option<BTreeMap<String, String>>,
}

fn empty_object_to_none(input: Option<Value>) -> Option<Value> {
    match input {
        Some(Value::Null) | None => None,
        Some(Value::Object(map)) if map.is_empty() => None,
        other => other,
    }
}

fn invoke_tool_output(
    server: &str,
    tool: &str,
    result: CallToolResult,
) -> SdkResult<ToolInvokeOutput> {
    if result.is_error {
        let combined = result
            .content
            .iter()
            .filter_map(|c| match c {
                ContentBlock::Text { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        return Err(PluginError::internal(format!(
            "mcp:{server}:tool:{tool} returned isError=true: {combined}"
        )));
    }

    let mut rendered_blocks: Vec<agena_domain::ViewBlock> = result
        .content
        .iter()
        .filter_map(content_block_to_result_block)
        .collect();
    if let Some(structured) = result.structured_content.clone() {
        rendered_blocks.push(agena_domain::ViewBlock::Json {
            id: None,
            value: structured,
        });
    }
    let output_text = rendered_blocks
        .iter()
        .filter_map(|block| match block {
            agena_domain::ViewBlock::Text { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    let attachments = rendered_blocks
        .iter()
        .filter_map(view_block_to_attachment_item)
        .collect::<Vec<AttachmentItem>>();
    let payload = serde_json::json!({
        "server": server,
        "tool": tool,
        "content": result.content,
        "structured_content": result.structured_content,
        "mcp_meta": result.meta,
    });

    Ok(ToolInvokeOutput::from_parts(
        format!("MCP {server}/{tool}"),
        format!("{} content blocks", result.content.len()),
        if output_text.is_empty() {
            format!(
                "(mcp:{server}:tool:{tool} returned {} content block(s))",
                result.content.len()
            )
        } else {
            output_text
        },
        Some(payload),
        Default::default(),
        attachments,
    ))
}

fn list_resources_output(server: &str, result: ListResourcesResult) -> SdkResult<ToolInvokeOutput> {
    let output_text = if result.resources.is_empty() {
        format!("MCP server '{server}' returned no resources.")
    } else {
        result
            .resources
            .iter()
            .map(|resource| {
                let name = resource.name.as_deref().unwrap_or(resource.uri.as_str());
                let mime = resource.mime_type.as_deref().unwrap_or("unknown mime");
                let description = resource.description.as_deref().unwrap_or_default();
                if description.is_empty() {
                    format!("- {name} ({}) [{mime}]", resource.uri)
                } else {
                    format!("- {name} ({}) [{mime}]: {description}", resource.uri)
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    let payload = serde_json::json!({
        "server": server,
        "resources": result.resources,
        "next_cursor": result.next_cursor,
    });
    Ok(ToolInvokeOutput::from_parts(
        format!("MCP {server}/resources"),
        format!("{} resources", result.resources.len()),
        output_text,
        Some(payload),
        Default::default(),
        Vec::new(),
    ))
}

fn list_resource_templates_output(
    server: &str,
    result: ListResourceTemplatesResult,
) -> SdkResult<ToolInvokeOutput> {
    let output_text = if result.resource_templates.is_empty() {
        format!("MCP server '{server}' returned no resource templates.")
    } else {
        result
            .resource_templates
            .iter()
            .map(|template| {
                let mime = template.mime_type.as_deref().unwrap_or("unknown mime");
                let description = template.description.as_deref().unwrap_or_default();
                if description.is_empty() {
                    format!("- {} ({}) [{mime}]", template.name, template.uri_template)
                } else {
                    format!(
                        "- {} ({}) [{mime}]: {description}",
                        template.name, template.uri_template
                    )
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    Ok(ToolInvokeOutput::from_parts(
        format!("MCP {server}/resource templates"),
        format!("{} templates", result.resource_templates.len()),
        output_text,
        Some(serde_json::json!({
            "server": server,
            "resource_templates": result.resource_templates,
            "next_cursor": result.next_cursor,
        })),
        Default::default(),
        Vec::new(),
    ))
}

fn read_resource_output(
    server: &str,
    uri: &str,
    result: ReadResourceResult,
) -> SdkResult<ToolInvokeOutput> {
    let blocks = result
        .contents
        .iter()
        .map(resource_contents_to_result_block)
        .collect::<Vec<_>>();
    let attachments = blocks
        .iter()
        .filter_map(view_block_to_attachment_item)
        .collect::<Vec<AttachmentItem>>();
    let output_text = result
        .contents
        .iter()
        .map(|content| {
            let mime = content.mime_type.as_deref().unwrap_or("unknown mime");
            if let Some(text) = content.text.as_deref() {
                format!("{} [{mime}]\n{text}", content.uri)
            } else {
                format!("{} [{mime}] (base64 blob)", content.uri)
            }
        })
        .collect::<Vec<_>>()
        .join("\n\n");
    let payload = serde_json::json!({
        "server": server,
        "uri": uri,
        "contents": result.contents,
    });
    Ok(ToolInvokeOutput::from_parts(
        format!("MCP {server}/resource"),
        format!("{} content blocks", result.contents.len()),
        if output_text.is_empty() {
            format!("MCP server '{server}' returned no content for resource '{uri}'.")
        } else {
            output_text
        },
        Some(payload),
        Default::default(),
        attachments,
    ))
}

fn list_prompts_output(server: &str, result: ListPromptsResult) -> SdkResult<ToolInvokeOutput> {
    let output_text = if result.prompts.is_empty() {
        format!("MCP server '{server}' returned no prompts.")
    } else {
        result
            .prompts
            .iter()
            .map(|prompt| {
                let description = prompt.description.as_deref().unwrap_or_default();
                let args = prompt
                    .arguments
                    .iter()
                    .map(|arg| {
                        if arg.required {
                            format!("{}*", arg.name)
                        } else {
                            arg.name.clone()
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                match (description.is_empty(), args.is_empty()) {
                    (true, true) => format!("- {}", prompt.name),
                    (false, true) => format!("- {}: {description}", prompt.name),
                    (true, false) => format!("- {} ({args})", prompt.name),
                    (false, false) => format!("- {} ({args}): {description}", prompt.name),
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    let payload = serde_json::json!({
        "server": server,
        "prompts": result.prompts,
        "next_cursor": result.next_cursor,
    });
    Ok(ToolInvokeOutput::from_parts(
        format!("MCP {server}/prompts"),
        format!("{} prompts", result.prompts.len()),
        output_text,
        Some(payload),
        Default::default(),
        Vec::new(),
    ))
}

fn get_prompt_output(
    server: &str,
    name: &str,
    result: GetPromptResult,
) -> SdkResult<ToolInvokeOutput> {
    let output_text = result
        .messages
        .iter()
        .map(|message| {
            format!(
                "{}: {}",
                message.role,
                content_block_summary(&message.content)
            )
        })
        .collect::<Vec<_>>()
        .join("\n\n");
    let payload = serde_json::json!({
        "server": server,
        "prompt": name,
        "description": result.description,
        "messages": result.messages,
    });
    Ok(ToolInvokeOutput::from_parts(
        format!("MCP {server}/prompt {name}"),
        format!("{} messages", result.messages.len()),
        if output_text.is_empty() {
            format!("MCP server '{server}' returned no messages for prompt '{name}'.")
        } else {
            output_text
        },
        Some(payload),
        Default::default(),
        Vec::new(),
    ))
}

fn normalize_mcp_progress(progress: f64, total: Option<f64>) -> (u64, Option<u64>, Option<String>) {
    let safe_progress = if progress.is_finite() && progress > 0.0 {
        progress
    } else {
        0.0
    };
    let safe_total = total.filter(|value| value.is_finite() && *value > 0.0);
    if let Some(total_value) = safe_total {
        if total_value <= 1.0 && safe_progress <= 1.0 {
            let pct = (safe_progress / total_value * 100.0)
                .round()
                .clamp(0.0, 100.0) as u64;
            return (pct, Some(100), Some("%".into()));
        }
        let completed = safe_progress.round() as u64;
        let total_u64 = (total_value.round() as u64).max(completed);
        return (completed, Some(total_u64), None);
    }
    (safe_progress.round() as u64, None, None)
}

fn view_block_to_attachment_item(block: &agena_domain::ViewBlock) -> Option<AttachmentItem> {
    let agena_domain::ViewBlock::Media { artifact, .. } = block else {
        return None;
    };
    let source = if artifact.uri.starts_with("data:") {
        AttachmentSource::DataUrl {
            url: artifact.uri.clone(),
        }
    } else {
        AttachmentSource::Url {
            url: artifact.uri.clone(),
        }
    };
    Some(AttachmentItem {
        kind: AttachmentKind::detect(artifact.mime.as_str(), Some(artifact.uri.as_str())),
        mime: artifact.mime.clone(),
        source,
        filename: artifact.name.clone(),
        title: artifact.name.clone(),
        size_bytes: artifact.size_bytes,
        sha256: artifact.sha256.clone(),
        width: None,
        height: None,
        duration_ms: None,
        page_count: None,
    })
}

fn content_block_to_result_block(block: &ContentBlock) -> Option<agena_domain::ViewBlock> {
    match block {
        ContentBlock::Text { text, .. } => Some(agena_domain::ViewBlock::Text {
            id: None,
            text: text.clone(),
        }),
        ContentBlock::Image {
            data, mime_type, ..
        } => Some(agena_domain::ViewBlock::Media {
            id: None,
            artifact: agena_domain::ArtifactRef {
                uri: format!("data:{};base64,{}", mime_type, data),
                mime: mime_type.clone(),
                name: None,
                size_bytes: None,
                sha256: None,
            },
        }),
        ContentBlock::Audio {
            data, mime_type, ..
        } => Some(agena_domain::ViewBlock::Media {
            id: None,
            artifact: agena_domain::ArtifactRef {
                uri: format!("data:{};base64,{}", mime_type, data),
                mime: mime_type.clone(),
                name: None,
                size_bytes: None,
                sha256: None,
            },
        }),
        ContentBlock::Resource { resource, .. } => {
            Some(resource_contents_to_result_block(resource))
        }
        ContentBlock::ResourceLink { resource } => Some(agena_domain::ViewBlock::Media {
            id: None,
            artifact: agena_domain::ArtifactRef {
                uri: resource.uri.clone(),
                mime: resource.mime_type.clone().unwrap_or_default(),
                name: resource.title.clone().or_else(|| resource.name.clone()),
                size_bytes: None,
                sha256: None,
            },
        }),
        ContentBlock::Unknown { raw } => Some(agena_domain::ViewBlock::Json {
            id: None,
            value: raw.clone(),
        }),
    }
}

fn resource_contents_to_result_block(resource: &ResourceContents) -> agena_domain::ViewBlock {
    let uri = if let Some(text) = resource.text.as_deref().filter(|value| !value.is_empty()) {
        format!(
            "data:{};base64,{}",
            resource.mime_type.as_deref().unwrap_or("text/plain"),
            base64::engine::general_purpose::STANDARD.encode(text)
        )
    } else if let Some(blob) = resource.blob.as_deref().filter(|value| !value.is_empty()) {
        format!(
            "data:{};base64,{}",
            resource
                .mime_type
                .as_deref()
                .unwrap_or("application/octet-stream"),
            blob
        )
    } else {
        resource.uri.clone()
    };
    agena_domain::ViewBlock::Media {
        id: None,
        artifact: agena_domain::ArtifactRef {
            uri,
            mime: resource.mime_type.clone().unwrap_or_default(),
            name: None,
            size_bytes: None,
            sha256: None,
        },
    }
}

fn content_block_summary(block: &ContentBlock) -> String {
    match block {
        ContentBlock::Text { text, .. } => text.clone(),
        ContentBlock::Image { mime_type, .. } => format!("[image: {mime_type}]"),
        ContentBlock::Audio { mime_type, .. } => format!("[audio: {mime_type}]"),
        ContentBlock::Resource { resource, .. } => format!("[resource: {}]", resource.uri),
        ContentBlock::ResourceLink { resource } => format!("[resource link: {}]", resource.uri),
        ContentBlock::Unknown { raw } => format!("[unknown MCP content: {raw}]"),
    }
}
