mod api;
mod config;
mod inbox;
mod webhooks;

use std::{
    collections::BTreeSet,
    sync::{Arc, OnceLock},
};

use agena_assistant::{ChannelWebhookRequest, ChannelWebhookResponse};
use agena_plugin_sdk::{
    InitContext, InitOutcome, Plugin, PluginError, PluginManifest, PluginManifestTranslation,
    PluginServiceInvokeInput, Result, ToolTag, TransportKind,
    host_api::HostClient,
    integration::{
        AdapterBatch, AdapterDescription, AdapterKind, AdapterPollRequest, ChannelDelivery,
        ChannelIdentity, ChannelReceipt, INTEGRATION_API_VERSION, INTEGRATION_SERVICE,
        SendDisposition, integration_export,
    },
    macro_support::service_method_for,
};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};

use self::{api::PlatformApi, config::Connection};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ChatPlatform {
    Slack,
    Feishu,
    Discord,
    WhatsApp,
}

pub const CHAT_PLATFORM_PLUGINS: [ChatPlatform; 4] = [
    ChatPlatform::Slack,
    ChatPlatform::Feishu,
    ChatPlatform::Discord,
    ChatPlatform::WhatsApp,
];

impl ChatPlatform {
    pub fn plugin_id(self) -> &'static str {
        match self {
            Self::Slack => "agena.slack",
            Self::Feishu => "agena.feishu",
            Self::Discord => "agena.discord",
            Self::WhatsApp => "agena.whatsapp",
        }
    }

    fn name(self) -> &'static str {
        self.plugin_id()
            .strip_prefix("agena.")
            .expect("bundled plugin")
    }

    fn title(self) -> &'static str {
        match self {
            Self::Slack => "Slack",
            Self::Feishu => "Feishu / Lark",
            Self::Discord => "Discord",
            Self::WhatsApp => "WhatsApp Cloud",
        }
    }

    fn summary(self) -> &'static str {
        match self {
            Self::Slack => {
                "Slack channel adapter: receive signed Slack events and reply via Slack Bot API (channel integration; no execution tools)."
            }
            Self::Feishu => {
                "Feishu / Lark channel adapter: receive signed events and reply via bot API (channel integration; no execution tools)."
            }
            Self::Discord => {
                "Discord channel adapter: poll configured Discord channels and reply via Bot API (channel integration; no execution tools)."
            }
            Self::WhatsApp => {
                "WhatsApp Cloud channel adapter: receive signed text messages and reply via Meta Graph API (channel integration; no execution tools)."
            }
        }
    }

    fn describe(self) -> AdapterDescription {
        AdapterDescription {
            kind: AdapterKind::Channel,
            title: self.title().into(),
            description: format!(
                "{} Select the configured tenant and bot account in the channel policy.",
                self.summary()
            ),
            config_schema: json!({"type": "object", "additionalProperties": false, "properties": {}}),
            minimum_poll_seconds: if self == Self::Discord { 5 } else { 1 },
            idempotent_send: false,
            channel_context_version: Some(1),
        }
    }
}

pub struct ChatChannel {
    platform: ChatPlatform,
    state: OnceLock<ChannelState>,
}

struct ChannelState {
    host: Arc<dyn HostClient>,
    connections: Vec<Connection>,
    api: PlatformApi,
}

impl ChatChannel {
    pub fn new(platform: ChatPlatform) -> Self {
        Self {
            platform,
            state: OnceLock::new(),
        }
    }

    fn state(&self) -> Result<&ChannelState> {
        self.state
            .get()
            .ok_or_else(|| PluginError::internal("chat adapter is not initialized"))
    }

    async fn poll(&self, request: AdapterPollRequest) -> Result<AdapterBatch> {
        let state = self.state()?;
        let account = state.connection(request.channel_identity.as_ref(), &request.config)?;
        if let Connection::Discord(config) = account {
            return state.api.poll_discord(account, config, &request).await;
        }
        let batch = inbox::poll(state.host.clone(), self.platform, account, &request).await?;
        if !batch.events.is_empty() {
            state.api.authenticate(account).await?;
        }
        Ok(batch)
    }

    async fn send(&self, request: ChannelDelivery) -> Result<ChannelReceipt> {
        let state = self.state()?;
        let Ok(account) = state.connection(request.channel.as_ref(), &request.config) else {
            return Ok(receipt(SendDisposition::Rejected, None, None));
        };
        if !account.valid_delivery(&request) || request.text.trim().is_empty() {
            return Ok(receipt(SendDisposition::Rejected, None, None));
        }
        state.api.deliver(account, &request).await
    }

    async fn webhook(&self, request: ChannelWebhookRequest) -> Result<ChannelWebhookResponse> {
        let state = self.state()?;
        let Some(account) = state
            .connections
            .iter()
            .find(|account| account.name() == request.connection)
        else {
            return Ok(ChannelWebhookResponse::NotFound);
        };
        match webhooks::decode(
            account,
            &state.connections,
            request.envelope,
            chrono::Utc::now().timestamp_millis(),
        )? {
            webhooks::Decoded::Reply(reply) => Ok(reply),
            webhooks::Decoded::Messages(messages) => {
                if !messages.is_empty() {
                    inbox::append(state.host.clone(), self.platform, messages).await?;
                }
                Ok(ChannelWebhookResponse::Accepted)
            }
        }
    }
}

impl ChannelState {
    fn connection(
        &self,
        identity: Option<&ChannelIdentity>,
        config: &Value,
    ) -> Result<&Connection> {
        if config.as_object().is_none_or(|value| !value.is_empty()) {
            return Err(PluginError::invalid_params(
                "this adapter selects its account from the channel policy",
            ));
        }
        let identity = identity
            .ok_or_else(|| PluginError::invalid_params("a channel account identity is required"))?;
        self.connections
            .iter()
            .find(|account| &account.identity() == identity)
            .ok_or_else(|| {
                PluginError::invalid_params(
                    "the channel policy does not match a configured tenant and bot account",
                )
            })
    }
}

#[async_trait::async_trait]
impl Plugin for ChatChannel {
    fn manifest(&self) -> PluginManifest {
        let mut manifest =
            PluginManifest::new("agena", self.platform.name(), env!("CARGO_PKG_VERSION"));
        let (icon, summary_zh_cn) = match self.platform {
            ChatPlatform::Slack => (
                agena_plugin_support::icons::SLACK_SVG,
                "Slack 渠道适配器：接收签名消息事件并通过 Slack Bot API 回复（渠道集成，无执行工具）。",
            ),
            ChatPlatform::Feishu => (
                agena_plugin_support::icons::FEISHU_SVG,
                "飞书 / Lark 渠道适配器：接收签名消息事件并通过机器人 API 回复（渠道集成，无执行工具）。",
            ),
            ChatPlatform::Discord => (
                agena_plugin_support::icons::DISCORD_SVG,
                "Discord 渠道适配器：轮询已配置频道并通过 Discord Bot API 回复（渠道集成，无执行工具）。",
            ),
            ChatPlatform::WhatsApp => (
                agena_plugin_support::icons::WHATSAPP_SVG,
                "WhatsApp Cloud 渠道适配器：接收签名文字消息并通过 Meta Graph API 回复（渠道集成，无执行工具）。",
            ),
        };
        manifest.display_name = Some(self.platform.title().into());
        manifest.icon = Some(agena_plugin_support::plugin_metadata::icon(icon));
        manifest.authors = vec!["canxin121".into()];
        manifest.tags = vec![ToolTag::Network, ToolTag::Interactive];
        manifest.summary = Some(self.platform.summary().into());
        manifest.help = Some(
            "External chat-channel integration adapter (exposes no model-callable execution tools). Configure connections in `accounts` using server environment variable names for credentials, bind an Agena Bot session in Trusted Integrations, and select the tenant, bot account, and room in the channel policy.".into(),
        );
        manifest.translations.insert(
            "zh-CN".into(),
            PluginManifestTranslation {
                summary: Some(summary_zh_cn.into()),
                help: Some(
                    "外部聊天渠道集成适配器（不提供模型可调用的执行工具）。在 `accounts` 中配置连接并在凭据字段填写服务器环境变量名，在受信集成中绑定 Agena Bot 会话，并在渠道策略中指定租户、机器人账号和房间。".into(),
                ),
                ..Default::default()
            },
        );
        manifest.transports = vec![TransportKind::Static];
        manifest.settings = Some(self.platform.settings_contract());
        let mut export = integration_export(true);
        if self.platform != ChatPlatform::Discord {
            export = export.with_method(service_method_for::<
                ChannelWebhookRequest,
                ChannelWebhookResponse,
            >("webhook"));
        }
        manifest.services.exports.push(export);
        manifest
    }

    async fn init(&self, ctx: InitContext, host: Arc<dyn HostClient>) -> Result<InitOutcome> {
        let connections = self.platform.parse_settings(ctx.settings)?;
        let mut names = BTreeSet::new();
        let mut identities = BTreeSet::new();
        for account in &connections {
            let identity = account.identity();
            if !names.insert(account.name())
                || !identities.insert((identity.tenant, identity.account))
            {
                return Err(PluginError::invalid_params(
                    "chat connection names and platform identities must be unique",
                ));
            }
        }
        self.state
            .set(ChannelState {
                host,
                connections,
                api: PlatformApi::new()?,
            })
            .map_err(|_| PluginError::internal("chat adapter already initialized"))?;
        Ok(InitOutcome::ack(self.manifest()))
    }

    async fn service_invoke(&self, input: PluginServiceInvokeInput) -> Result<Value> {
        if input.service != INTEGRATION_SERVICE || input.api_version != INTEGRATION_API_VERSION {
            return Err(PluginError::not_implemented(&input.service));
        }
        match input.method.as_str() {
            "describe" => encode(self.platform.describe()),
            "poll" => encode(self.poll(decode(input.input)?).await?),
            "send" => encode(self.send(decode(input.input)?).await?),
            "webhook" if self.platform != ChatPlatform::Discord => {
                encode(self.webhook(decode(input.input)?).await?)
            }
            _ => Err(PluginError::not_implemented(&input.method)),
        }
    }
}

fn encode<T: Serialize>(result: T) -> Result<Value> {
    serde_json::to_value(result).map_err(|error| PluginError::internal_error(&error))
}

fn decode<T: DeserializeOwned>(input: Value) -> Result<T> {
    serde_json::from_value(input)
        .map_err(|_| PluginError::invalid_params("invalid chat adapter input"))
}

fn receipt(
    disposition: SendDisposition,
    remote_id: Option<String>,
    retry_after_seconds: Option<u32>,
) -> ChannelReceipt {
    ChannelReceipt {
        disposition,
        remote_id,
        retry_after_seconds,
    }
}

#[cfg(test)]
mod tests;
