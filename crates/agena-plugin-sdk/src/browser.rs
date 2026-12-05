//! Operator control of a session's browser.

use std::net::SocketAddr;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::error::Result;

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum BrowserStreamClientMessage {
    Subscribe {
        page_id: String,
        #[serde(default)]
        control_id: Option<String>,
        #[serde(default)]
        max_width: Option<u32>,
        #[serde(default)]
        max_height: Option<u32>,
        #[serde(default)]
        quality: Option<u8>,
        #[serde(default)]
        every_nth_frame: Option<u32>,
    },
    Resize {
        page_id: String,
        width: u32,
        height: u32,
    },
    Input {
        page_id: String,
        control_id: String,
        events: Vec<BrowserInput>,
    },
    Ack {
        seq: u32,
    },
    Ping,
}

#[derive(Debug, Clone)]
pub enum BrowserStreamServerEvent {
    Frame {
        seq: u32,
        width: u32,
        height: u32,
        jpeg_bytes: Vec<u8>,
    },
    Meta {
        page_id: String,
        origin: String,
        width: u32,
        height: u32,
        dialog: Option<BrowserDialog>,
    },
    Error {
        message: String,
    },
    Pong,
}

pub struct BrowserStreamHandle {
    pub tx: tokio::sync::mpsc::Sender<BrowserStreamClientMessage>,
    pub rx: tokio::sync::mpsc::Receiver<BrowserStreamServerEvent>,
}

#[async_trait]
pub trait BrowserController: Send + Sync + 'static {
    async fn browser_control(
        &self,
        session_id: i64,
        command: BrowserControlCommand,
        network: Option<std::sync::Arc<dyn BrowserNetworkAuthority>>,
    ) -> Result<BrowserControlResult>;

    async fn browser_stream(
        &self,
        _session_id: i64,
        _network: Option<std::sync::Arc<dyn BrowserNetworkAuthority>>,
    ) -> Result<BrowserStreamHandle> {
        Err(crate::error::PluginError::not_implemented("browser_stream"))
    }
}

#[async_trait]
pub trait BrowserNetworkAuthority: Send + Sync + 'static {
    async fn require(&self, target: &str, addresses: &[SocketAddr]) -> Result<()>;

    /// Return the active native MXC network policy for isolating Chrome when
    /// launching a managed browser process. Returns `Ok(None)` when MXC
    /// sandboxing is unavailable or disabled.
    async fn sandbox_network_policy(
        &self,
    ) -> Result<Option<agena_domain::NetworkPermissionConfig>> {
        Ok(None)
    }
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum BrowserControlCommand {
    List,
    ListAll,
    Frame {
        page_id: String,
        control_id: Option<String>,
        #[serde(default)]
        thumbnail: bool,
    },
    TakeControl {
        page_id: String,
    },
    Input {
        page_id: String,
        control_id: String,
        events: Vec<BrowserInput>,
    },
    ReturnControl {
        control_id: String,
        page_id: Option<String>,
    },
    Close {
        control_id: String,
    },
    CreateContext {
        name: String,
        #[serde(default = "default_persistent_context")]
        persistent: bool,
        #[serde(default)]
        keep_alive: bool,
    },
    RenameContext {
        context_id: String,
        name: String,
    },
    CloseContext {
        context_id: String,
    },
    OpenTab {
        context_id: String,
        #[serde(default)]
        url: Option<String>,
    },
    CloseTab {
        page_id: String,
    },
    Navigate {
        page_id: String,
        url: String,
        #[serde(default)]
        control_id: Option<String>,
    },
    Back {
        page_id: String,
        #[serde(default)]
        control_id: Option<String>,
    },
    Forward {
        page_id: String,
        #[serde(default)]
        control_id: Option<String>,
    },
    Reload {
        page_id: String,
        #[serde(default)]
        control_id: Option<String>,
    },
    SetTabKeepAlive {
        page_id: String,
        keep_alive: bool,
    },
    SetContextKeepAlive {
        context_id: String,
        keep_alive: bool,
    },
}

fn default_persistent_context() -> bool {
    true
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum BrowserInput {
    Pointer {
        action: PointerAction,
        x: f64,
        y: f64,
        button: PointerButton,
        buttons: u8,
        clicks: u8,
        modifiers: u8,
    },
    Wheel {
        x: f64,
        y: f64,
        delta_x: f64,
        delta_y: f64,
        modifiers: u8,
    },
    Key {
        down: bool,
        key: String,
        code: String,
        key_code: u32,
        modifiers: u8,
        repeat: bool,
    },
    Text {
        text: String,
    },
    Dialog {
        accept: bool,
        text: Option<String>,
    },
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PointerAction {
    Down,
    Up,
    Move,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PointerButton {
    None,
    Left,
    Middle,
    Right,
}

#[derive(Serialize)]
pub struct BrowserTab {
    pub page_id: String,
    pub opener_page_id: Option<String>,
    pub title: String,
}

#[derive(Clone, Serialize)]
pub struct BrowserHelpRequest {
    pub page_id: String,
    pub reason: String,
    pub ready_to_resume: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct BrowserDialog {
    pub kind: String,
    pub message: String,
}

#[derive(Serialize)]
pub struct BrowserContextTab {
    pub page_id: String,
    pub opener_page_id: Option<String>,
    pub title: String,
    pub url: String,
    pub owner_session_id: Option<i64>,
    pub keep_alive: bool,
    pub help: Option<BrowserHelpRequest>,
}

#[derive(Serialize)]
pub struct BrowserContextSummary {
    pub context_id: String,
    pub name: Option<String>,
    pub scope: String,
    pub default: bool,
    pub persistent: bool,
    pub running: bool,
    pub keep_alive: bool,
    pub human_control: bool,
    pub owner_session_id: Option<i64>,
    pub tabs: Vec<BrowserContextTab>,
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BrowserControlResult {
    State {
        tabs: Vec<BrowserTab>,
        human_control: bool,
        help: Option<BrowserHelpRequest>,
    },
    Overview {
        browser_running: bool,
        contexts: Vec<BrowserContextSummary>,
        human_control: bool,
    },
    Frame {
        jpeg: String,
        origin: String,
        width: u32,
        height: u32,
        dialog: Option<BrowserDialog>,
    },
    Control {
        control_id: String,
    },
    TabOpened {
        page_id: String,
        context_id: String,
    },
    Done,
}
