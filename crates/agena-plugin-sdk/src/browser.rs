//! Operator control of a session's browser.

use std::net::SocketAddr;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::error::Result;

/// Client-to-server control message sent over an interactive browser stream.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum BrowserStreamClientMessage {
    /// Subscribe to frames and metadata for `page_id`.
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
    /// Request a viewport resize for `page_id`.
    Resize {
        page_id: String,
        width: u32,
        height: u32,
    },
    /// Forward pointer, keyboard, text, or dialog input events under an active `control_id`.
    Input {
        page_id: String,
        control_id: String,
        events: Vec<BrowserInput>,
    },
    /// Acknowledge receipt of frame sequence number `seq` for flow control.
    Ack {
        seq: u32,
    },
    /// Keep-alive ping expecting [`BrowserStreamServerEvent::Pong`].
    Ping,
}

/// Server-to-client event emitted by an interactive browser stream.
#[derive(Debug, Clone)]
pub enum BrowserStreamServerEvent {
    /// Encoded JPEG viewport frame with monotonic sequence number.
    Frame {
        seq: u32,
        width: u32,
        height: u32,
        jpeg_bytes: Vec<u8>,
    },
    /// Page metadata update (origin, dimensions, and any active JS dialog).
    Meta {
        page_id: String,
        origin: String,
        width: u32,
        height: u32,
        dialog: Option<BrowserDialog>,
    },
    /// A new tab (for example from `target="_blank"` or `window.open`) was opened from an existing tab.
    TabOpened {
        page_id: String,
        opener_page_id: String,
        context_id: String,
    },
    /// Stream-level error message.
    Error {
        message: String,
    },
    /// Response to [`BrowserStreamClientMessage::Ping`].
    Pong,
}

/// Bidirectional channel pair for a live browser screencast and input stream.
pub struct BrowserStreamHandle {
    /// Sender for client control and input messages.
    pub tx: tokio::sync::mpsc::Sender<BrowserStreamClientMessage>,
    /// Receiver for server frames and metadata events.
    pub rx: tokio::sync::mpsc::Receiver<BrowserStreamServerEvent>,
}

/// Host-facing interface implemented by browser plugins to support operator takeover and streaming.
#[async_trait]
pub trait BrowserController: Send + Sync + 'static {
    /// Execute one discrete operator browser control command for `session_id`.
    async fn browser_control(
        &self,
        session_id: i64,
        command: BrowserControlCommand,
        network: Option<std::sync::Arc<dyn BrowserNetworkAuthority>>,
    ) -> Result<BrowserControlResult>;

    /// Open a bidirectional screencast/input stream for `session_id`.
    async fn browser_stream(
        &self,
        _session_id: i64,
        _network: Option<std::sync::Arc<dyn BrowserNetworkAuthority>>,
    ) -> Result<BrowserStreamHandle> {
        Err(crate::error::PluginError::not_implemented("browser_stream"))
    }
}

/// Host network permission gate passed to a [`BrowserController`] for navigation and launch checks.
#[async_trait]
pub trait BrowserNetworkAuthority: Send + Sync + 'static {
    /// Require host network approval for `target` resolved to `addresses`.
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

/// Discrete operator command for inspecting or controlling a managed browser session.
#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum BrowserControlCommand {
    /// List tabs belonging to the current session.
    List,
    /// List all browser contexts and tabs across sessions.
    ListAll,
    /// Capture a single JPEG frame (or thumbnail) from `page_id`.
    Frame {
        page_id: String,
        control_id: Option<String>,
        #[serde(default)]
        thumbnail: bool,
    },
    /// Acquire exclusive human control of the browser (all contexts globally, or one session's context).
    TakeControl {
        #[serde(default)]
        page_id: Option<String>,
    },
    /// Inject input events into `page_id` using an acquired `control_id`.
    Input {
        page_id: String,
        control_id: String,
        events: Vec<BrowserInput>,
    },
    /// Release human control and optionally focus `page_id`.
    ReturnControl {
        control_id: String,
        #[serde(default)]
        page_id: Option<String>,
    },
    /// Close the active control session identified by `control_id`.
    Close {
        control_id: String,
    },
    /// Create a new named browser context (persistent by default).
    CreateContext {
        name: String,
        #[serde(default = "default_persistent_context")]
        persistent: bool,
        #[serde(default)]
        keep_alive: bool,
    },
    /// Rename an existing browser context.
    RenameContext {
        context_id: String,
        name: String,
    },
    /// Close a browser context and all of its tabs.
    CloseContext {
        context_id: String,
    },
    /// Open a new tab in `context_id`, optionally navigating to `url`.
    OpenTab {
        context_id: String,
        #[serde(default)]
        url: Option<String>,
    },
    /// Close the tab identified by `page_id`.
    CloseTab {
        page_id: String,
    },
    /// Navigate `page_id` to `url`.
    Navigate {
        page_id: String,
        url: String,
        #[serde(default)]
        control_id: Option<String>,
    },
    /// Navigate `page_id` back in session history.
    Back {
        page_id: String,
        #[serde(default)]
        control_id: Option<String>,
    },
    /// Navigate `page_id` forward in session history.
    Forward {
        page_id: String,
        #[serde(default)]
        control_id: Option<String>,
    },
    /// Reload `page_id`.
    Reload {
        page_id: String,
        #[serde(default)]
        control_id: Option<String>,
    },
    /// Toggle idle auto-close protection for one tab.
    SetTabKeepAlive {
        page_id: String,
        keep_alive: bool,
    },
    /// Toggle idle auto-close protection for an entire browser context.
    SetContextKeepAlive {
        context_id: String,
        keep_alive: bool,
    },
}

fn default_persistent_context() -> bool {
    true
}

/// Single user input event forwarded to a controlled browser page.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum BrowserInput {
    /// Mouse/pointer press, release, or movement event.
    Pointer {
        action: PointerAction,
        x: f64,
        y: f64,
        button: PointerButton,
        buttons: u8,
        clicks: u8,
        modifiers: u8,
    },
    /// Scroll wheel delta event.
    Wheel {
        x: f64,
        y: f64,
        delta_x: f64,
        delta_y: f64,
        modifiers: u8,
    },
    /// Keyboard key-down or key-up event.
    Key {
        down: bool,
        key: String,
        code: String,
        key_code: u32,
        modifiers: u8,
        repeat: bool,
    },
    /// Committed text input event.
    Text {
        text: String,
    },
    /// Response to an active JavaScript `alert`/`confirm`/`prompt` dialog.
    Dialog {
        accept: bool,
        text: Option<String>,
    },
}

/// Pointer event action kind.
#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PointerAction {
    /// Pointer button pressed.
    Down,
    /// Pointer button released.
    Up,
    /// Pointer moved.
    Move,
}

/// Mouse button identifier for [`BrowserInput::Pointer`].
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PointerButton {
    /// No button pressed (e.g. hover movement).
    None,
    /// Primary/left mouse button.
    Left,
    /// Middle/wheel mouse button.
    Middle,
    /// Secondary/right mouse button.
    Right,
}

/// Summary of one open browser tab within a session.
#[derive(Serialize)]
pub struct BrowserTab {
    pub page_id: String,
    pub opener_page_id: Option<String>,
    pub title: String,
}

/// Request from the agent asking a human operator to intervene on `page_id`.
#[derive(Clone, Serialize)]
pub struct BrowserHelpRequest {
    pub page_id: String,
    pub reason: String,
    pub ready_to_resume: bool,
}

/// Active JavaScript modal dialog displayed on a browser page.
#[derive(Debug, Clone, Serialize)]
pub struct BrowserDialog {
    pub kind: String,
    pub message: String,
}

/// Detailed tab metadata included in [`BrowserContextSummary`].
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

/// Summary of one managed browser context and its open tabs.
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

/// Response returned by [`BrowserController::browser_control`].
#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BrowserControlResult {
    /// Current session tab list and human-control status.
    State {
        tabs: Vec<BrowserTab>,
        human_control: bool,
        help: Option<BrowserHelpRequest>,
    },
    /// Global overview of all browser contexts and running state.
    Overview {
        browser_running: bool,
        contexts: Vec<BrowserContextSummary>,
        human_control: bool,
    },
    /// Base64-encoded JPEG frame snapshot and viewport metadata.
    Frame {
        jpeg: String,
        origin: String,
        width: u32,
        height: u32,
        dialog: Option<BrowserDialog>,
    },
    /// Lease identifier granted by [`BrowserControlCommand::TakeControl`].
    Control {
        control_id: String,
    },
    /// Identifier of a newly opened tab and its owning context.
    TabOpened {
        page_id: String,
        context_id: String,
    },
    /// Acknowledgement for commands that return no payload.
    Done,
}
