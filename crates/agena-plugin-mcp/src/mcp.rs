//! In-process plugin that exposes configured MCP server capabilities as plugin
//! tools.

use std::collections::BTreeMap;
use std::sync::Arc;
mod app_http;
mod apps;
mod catalog;
mod connections;
mod output;
mod progress;
mod projection;
mod scoped;
mod skills;
use catalog::{AppCatalog, CatalogCache, DiscoveryScope, DiscoverySnapshot};
use connections::*;
pub use connections::{ConnectionNetworkAuthority, network_permission_target};
use projection::{
    ListPage, get_prompt_output, instructions_output, invoke_tool_output, list_prompts_output,
    list_resource_templates_output, list_resources_output, read_resource_output,
    resource_artifacts, search_output,
};
use scoped::AuthorizedServer;
pub use scoped::prepare_stdio_sandbox;
use skills::{McpResourceDirectoryInput, McpSkillReadInput};

use agena_domain::mcp_elicitation::{McpElicitation, McpElicitationAction, McpElicitationReply};
use agena_macros::ToolInput;
use agena_mcp_client::apps::{
    APP_METADATA_KEY, APP_RESULT_METADATA_KEY, McpAppBinding, app_resource_uri, tool_visible_to,
};
use agena_mcp_client::protocol::{
    CallToolResult, ContentBlock, ReadResourceResult, ResourceContents, Task, TaskStatus,
};
use agena_mcp_client::{McpConnectionManager, McpElicitationHandler};
use agena_runtime_config::{MCP_PLUGIN_ID, McpConfig, McpRuntimeConfig};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;

use agena_plugin_host::PluginError;
use agena_plugin_host::sdk::{
    InitOutcome, Result as SdkResult, ToolDefinitionInput, ToolDefinitionPatch, ToolInvokeContext,
    ToolInvokeOutput,
};

pub struct McpPlugin {
    manager: Arc<McpConnectionManager>,
    host: std::sync::OnceLock<Arc<dyn agena_plugin_host::sdk::HostClient>>,
    discovery_catalogs: CatalogCache<DiscoveryScope, DiscoverySnapshot>,
    app_catalogs: CatalogCache<(i64, i64), Arc<AppCatalog>>,
    app_validators:
        CatalogCache<[u8; 32], Option<Arc<agena_plugin_sdk::schema_validation::CompiledSchema>>>,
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
    icon = agena_plugin_support::icons::mcp(),
    authors = ["canxin121"],
    help = "Use when working with external Model Context Protocol (MCP) servers configured in Agena: inspect connected servers, discover and invoke bridged MCP tools, read MCP resources/prompts, or interact with open MCP App views. Prefer native agena.* plugins when a built-in workspace, shell, browser, or web tool already covers the task.",
    tags(agena_plugin_host::sdk::ToolTag::Mcp, agena_plugin_host::sdk::ToolTag::Network),
    summary = "Discover connected external MCP servers and bridge their tools, resources, prompts, and MCP Apps into this session.",
    translations(
        locale("zh-CN", summary = "发现已连接的外部 MCP 服务器，并将其工具、资源、提示词和 MCP App 桥接到当前会话。", help = "用于发现和管理已接入 Agena 的外部 MCP 服务器，调用其提供的工具、读取资源/提示词或操作已打开的 MCP App 视图。常规文件、终端、浏览器或网页任务优先使用内置 agena.* 插件。"),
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
    pub fn new(manager: Arc<McpConnectionManager>) -> Self {
        Self {
            manager,
            host: Default::default(),
            discovery_catalogs: Default::default(),
            app_catalogs: Default::default(),
            app_validators: Default::default(),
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
        summary = "List readable resources exposed by a connected external MCP server.",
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
        let server = self.authorize_server(&input.server).await?;
        let page = ListPage::parse(&input.server, "resources", None, input.cursor.as_deref())?;
        let result = server
            .request_until_cancelled(
                &context.cancellation,
                server
                    .manager
                    .list_resources(&input.server, page.upstream.clone()),
            )
            .await?;
        list_resources_output(&input.server, page, result)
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
            return connection
                .list_resource_templates(input.cursor.clone())
                .await;
        }
        let server = self.authorize_server(&input.server).await?;
        let page = ListPage::parse(
            &input.server,
            "resource_templates",
            None,
            input.cursor.as_deref(),
        )?;
        let result = server
            .request_until_cancelled(
                &context.cancellation,
                server
                    .manager
                    .list_resource_templates(&input.server, page.upstream.clone()),
            )
            .await?;
        list_resource_templates_output(&input.server, page, result)
    }

    #[tool(
        tags(query, mcp, read_only),
        name = "resources.read",
        summary = "Read the content of one external MCP resource identified by its server and URI.",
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
        let server = self.authorize_server(&input.server).await?;
        let mut result = server
            .request_until_cancelled(
                &context.cancellation,
                server.manager.read_resource_with_elicitation(
                    &input.server,
                    input.uri.as_str(),
                    Some(self),
                ),
            )
            .await?;
        result
            .contents
            .retain(|item| !apps::is_app_content(&item.uri, item.mime_type.as_deref()));
        read_resource_output(
            &input.server,
            input.uri.as_str(),
            result,
            &resource_artifacts(context),
        )
        .await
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
        let connection = self.authorize_server(&server).await?;
        let page = ListPage::parse(
            &server,
            "resource_directory",
            Some(&input.uri),
            input.cursor.as_deref(),
        )?;
        let result = connection
            .request(connection.manager.list_resource_directory(
                &server,
                &input.uri,
                page.upstream.clone(),
            ))
            .await?;
        list_resources_output(&input.server, page, result)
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
        applies_to(project),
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
    async fn invoke_prompts_list(
        &self,
        context: &ToolInvokeContext<'_>,
        input: &McpServerInput,
    ) -> SdkResult<ToolInvokeOutput> {
        let server = self.authorize_server(&input.server).await?;
        let page = ListPage::parse(&input.server, "prompts", None, input.cursor.as_deref())?;
        let result = server
            .request_until_cancelled(
                &context.cancellation,
                server
                    .manager
                    .list_prompts(&input.server, page.upstream.clone()),
            )
            .await?;
        list_prompts_output(&input.server, page, result)
    }

    #[tool(
        tags(query, mcp, read_only),
        name = "prompts.get",
        summary = "Fetch and render a named prompt template exposed by a connected external MCP server.",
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
    async fn invoke_prompts_get(
        &self,
        context: &ToolInvokeContext<'_>,
        input: &GetPromptInput,
    ) -> SdkResult<ToolInvokeOutput> {
        let server = self.authorize_server(&input.server).await?;
        let result = server
            .request_until_cancelled(
                &context.cancellation,
                server.manager.get_prompt_with_elicitation(
                    &input.server,
                    input.name.as_str(),
                    input.arguments.clone(),
                    Some(self),
                ),
            )
            .await?;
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
            .call_mcp_app_view_tool(
                target,
                input.arguments.clone(),
                context.cancellation.clone(),
            )
            .await?;
        let mut result: CallToolResult = serde_json::from_value(called.result)
            .map_err(|_| PluginError::invalid_params("Invalid MCP App tool response."))?;
        result.meta = None;
        invoke_tool_output(&called.app, &called.name, result)
    }

    #[tool(
        tags(execute, mcp, mutate),
        name = "tools.call",
        summary = "Invoke a specific tool exposed by a connected external MCP server (discover first via mcp.tools.list).",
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
            return self
                .call_app_tool(input, connection, app_task.as_ref(), &context.cancellation)
                .await;
        }
        let name = input.name.trim();
        if name.is_empty() {
            return Err(PluginError::invalid_params(
                "MCP tool name must not be empty",
            ));
        }
        let connection = self.authorize_server(&input.server).await?;
        self.call_remote_tool(context, &connection, input, name, sink)
            .await
    }

    async fn call_remote_tool(
        &self,
        context: &ToolInvokeContext<'_>,
        connection: &AuthorizedServer,
        input: &CallToolInput,
        name: &str,
        sink: Option<&agena_plugin_host::sdk::ToolStreamSink>,
    ) -> SdkResult<ToolInvokeOutput> {
        let descriptor = self
            .model_tool_descriptor(connection, &input.server, name)
            .await?;
        if !tool_visible_to(&descriptor, "model") {
            return Err(PluginError::invalid_params(
                "The MCP tool is unavailable to the model.",
            ));
        }
        let mut setup = None;
        if app_resource_uri(&descriptor).is_some() && context.session_id > 0 && context.call_id > 0
        {
            let spec = connection
                .request(connection.manager.server_spec(&input.server))
                .await?;
            match self.prepare_app_http(context, &input.server, &spec).await {
                Ok(Some(candidate)) => {
                    let offered =
                        candidate.finish(candidate.manager.connected_tools(&input.server).await)?;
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
            .map_or(connection.manager.as_ref(), |setup| setup.manager.as_ref());
        let (updates, receiver) = sink.map_or((None, None), |_| {
            let (updates, receiver) = progress::channel();
            (Some(updates), Some(receiver))
        });
        let remote_cancelled = std::sync::atomic::AtomicBool::new(false);
        let step = std::sync::atomic::AtomicU64::new(0);
        let task_progress = |task: Task| {
            use std::sync::atomic::Ordering::Relaxed;
            if task.status == TaskStatus::Cancelled {
                remote_cancelled.store(true, Relaxed);
            }
            if let Some(updates) = &updates {
                progress::task_progress(updates, step.fetch_add(1, Relaxed) + 1, &task);
            }
        };
        let observer = agena_mcp_client::manager::McpTaskObserver {
            legacy_ttl_ms: None,
            cancellation: &context.cancellation,
            progress: &task_progress,
            notification_progress: updates.as_ref().cloned().map(progress::notifications),
            view: None,
        };
        let call = manager.call_tool_observed_with_peer(
            &input.server,
            name,
            empty_object_to_none(input.arguments.clone()),
            Some(self),
            Some(&observer),
        );
        let outcome = match (sink, receiver) {
            (Some(sink), Some(receiver)) => progress::stream(sink, receiver, call).await,
            _ => call.await,
        };
        if outcome.is_err()
            && (context.cancellation.is_cancelled()
                || remote_cancelled.load(std::sync::atomic::Ordering::Relaxed))
        {
            return Err(cancelled());
        }
        let (mut result, peer_id) = if let Some(setup) = &setup {
            setup.finish(outcome)?
        } else {
            connection.finish(outcome)?
        };
        result.content.retain(|block| !apps::is_app_block(block));
        if app_resource_uri(&descriptor).is_none() {
            return invoke_tool_output(&input.server, name, result);
        }
        let result_meta = result.meta.take();
        let mut output = invoke_tool_output(&input.server, name, result)?;
        if context.session_id > 0 && context.call_id > 0 {
            let workspace = std::path::Path::new(context.workspace_root);
            let result = manager.server_spec(&input.server).await;
            let spec = if let Some(setup) = &setup {
                setup.finish(result)?
            } else {
                connection.finish(result)?
            };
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
                    .filter(|meta| {
                        output::json_size(meta, 64 * 1024).is_ok_and(|size| size.is_some())
                    })
                    .map(|meta| meta.to_string())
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
        help = "Search the current session's MCP catalog. Use the returned server and name with `mcp.tools.call`. When a server reports truncated or available instructions, call `mcp.instructions.get` to read its guidance before calling its tools. Set `include_schemas` to request bounded schemas, and pass `next_offset` as `catalog_offset` to continue.",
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
        let catalogs = self.scoped_catalogs(channel.as_ref()).await?;
        search_output(input, &catalogs, channel.as_ref())
    }

    #[tool(
        tags(query, mcp, discovery, read_only),
        name = "instructions.get",
        summary = "Read initialization instructions from connected MCP servers.",
        help = "Omit `server` to list connected MCP servers available in this session and see which ones provide instructions. Pass `server` to read that server's full initialization instructions before using its tools.",
        translations(
            locale("zh-CN", summary = "读取已连接 MCP 服务器的初始化指令。"),
            locale("zh-TW", summary = "讀取已連線 MCP 伺服器的初始化指令。"),
            locale("ja-JP", summary = "接続済み MCP サーバーの初期化指示を読み取ります。"),
            locale("ko-KR", summary = "연결된 MCP 서버의 초기화 지침을 읽습니다。"),
            locale("fr-FR", summary = "Lire les instructions d’initialisation des serveurs MCP connectés."),
            locale("de-DE", summary = "Initialisierungsanweisungen verbundener MCP-Server lesen."),
            locale("es-ES", summary = "Lee las instrucciones de inicialización de los servidores MCP conectados."),
            locale("hi-IN", summary = "कनेक्टेड MCP सर्वरों के इनिशियलाइज़ेशन निर्देश पढ़ें।"),
            locale("ar-SA", summary = "اقرأ تعليمات التهيئة من خوادم MCP المتصلة."),
            locale("pt-BR", summary = "Leia as instruções de inicialização dos servidores MCP conectados.")
        )
    )]
    async fn invoke_instructions_get(
        &self,
        input: &McpInstructionsGetInput,
    ) -> SdkResult<ToolInvokeOutput> {
        let channel = self.discovery_channel().await?;
        let catalogs = self.scoped_catalogs(channel.as_ref()).await?;
        instructions_output(input, &catalogs)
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
        summary = "Reconnect the effective enabled connection and return its live details for the current execution scope. Use the connection ID from connections.list."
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
            }));
        }
        Ok(None)
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, ToolInput, PartialEq, Eq)]
#[input(trim("server"), non_empty("server"))]
#[serde(deny_unknown_fields)]
struct McpServerInput {
    /// MCP server identifier in the current session's connection catalog.
    server: String,
    /// Opaque next cursor returned by the same server and list operation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cursor: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, ToolInput, PartialEq, Eq)]
#[input(trim("query"), minimum("limit", 1), maximum("limit", 100))]
#[serde(deny_unknown_fields)]
struct McpToolSearchInput {
    /// Case-insensitive text matched against server IDs, tool names, and descriptions. An empty query lists the first results.
    #[serde(default)]
    query: String,
    /// Maximum number of results to return.
    #[serde(default = "default_mcp_search_limit")]
    limit: u32,
    /// Offset within the matching catalog entries.
    #[serde(default, alias = "offset")]
    catalog_offset: u32,
    /// Include advertised input and output schemas when they fit the size limit.
    #[serde(default)]
    include_schemas: bool,
}

const fn default_mcp_search_limit() -> u32 {
    20
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, ToolInput, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct McpInstructionsGetInput {
    /// Optional MCP server identifier. Omit to list authorized servers and whether they provide instructions; pass a server name to read its full instructions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) server: Option<String>,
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
    /// Server identifier returned by mcp.tools.search.
    server: String,
    /// Exact tool name returned by the selected MCP server.
    name: String,
    /// Input object matching the remote tool's advertised schema.
    #[serde(default)]
    arguments: Option<Value>,
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, ToolInput, PartialEq, Eq)]
#[input(trim("server", "uri"), non_empty("server", "uri"))]
#[serde(deny_unknown_fields)]
pub(super) struct ReadResourceInput {
    /// MCP server that published the resource.
    server: String,
    /// Exact resource URI, or an expanded resource template URI.
    uri: String,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema, ToolInput, Clone, PartialEq, Eq)]
#[input(trim("server", "name"), non_empty("server", "name"))]
#[serde(deny_unknown_fields)]
pub(super) struct GetPromptInput {
    /// MCP server that published the prompt.
    server: String,
    /// Exact template name returned by mcp.prompts.list.
    name: String,
    /// String arguments accepted by the named prompt template.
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

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn tool_definition_help_does_not_depend_on_the_base_catalog() {
        let manager = Arc::new(McpConnectionManager::new("scope-test", "test"));
        let plugin = McpPlugin::new(manager.clone());
        manager
            .add_server(
                "private-workspace-server",
                agena_mcp_client::ServerSpec::Stdio {
                    command: "deferred-fixture".into(),
                    args: Vec::new(),
                    env: Default::default(),
                    cwd: None,
                    tool_policy: Default::default(),
                    resources: Default::default(),
                    sandbox: None,
                },
            )
            .await
            .unwrap();
        assert_eq!(manager.server_names().await, ["private-workspace-server"]);
        for tool in [
            "tools.call",
            "tools.search",
            "resources.list",
            "prompts.get",
        ] {
            let input = ToolDefinitionInput {
                tool: format!("agena.mcp.{tool}").parse().unwrap(),
                summary: "Static MCP documentation".into(),
                help: None,
                input_schema: serde_json::json!({}),
            };
            assert!(plugin.tool_definition_patch(input).await.unwrap().is_none());
        }
    }
}
