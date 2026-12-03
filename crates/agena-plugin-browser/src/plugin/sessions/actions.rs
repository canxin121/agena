use super::*;

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, agena_plugin_sdk::ToolInput)]
#[input(
    trim("session_id", "frame_id"),
    non_empty("session_id"),
    non_empty_if_present("frame_id")
)]
#[serde(deny_unknown_fields)]
pub(in crate::plugin) struct BrowserActionInput {
    session_id: String,
    action: BrowserAction,
    /// Frame ID from browser.frames for an element action.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[arg(max_chars = 128)]
    frame_id: Option<String>,
    #[serde(default = "default_browser_action_timeout_ms")]
    #[schemars(range(min = 1, max = 120000))]
    timeout_ms: u64,
    /// Return a fresh accessibility snapshot after the action.
    #[serde(default = "default_return_snapshot")]
    return_snapshot: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum BrowserAction {
    Navigate {
        /// Absolute HTTP(S) URL. For a managed preview, use its own origin.
        url: String,
    },
    Back,
    Forward,
    Reload,
    Press {
        /// A key or chord in the focused control, such as Enter or Control+a.
        #[schemars(length(min = 1, max = 64))]
        key: String,
    },
    Scroll {
        direction: ScrollDirection,
        /// Pixel distance. Chrome scrolls by 300 pixels when omitted.
        #[schemars(range(min = 1, max = 100000))]
        amount: Option<u32>,
        /// Optional @eN ref or CSS selector for a scrollable element.
        #[schemars(length(min = 1, max = 4096))]
        selector: Option<String>,
    },
    Select {
        /// The select element, identified by @eN or a CSS selector.
        #[schemars(length(min = 1, max = 4096))]
        selector: String,
        /// The option values or visible labels to select.
        #[schemars(length(min = 1, max = 32))]
        values: Vec<String>,
    },
    SetChecked {
        /// The checkbox or radio control, identified by @eN or a CSS selector.
        #[schemars(length(min = 1, max = 4096))]
        selector: String,
        checked: bool,
    },
    Hover {
        #[schemars(length(min = 1, max = 4096))]
        selector: String,
    },
    DoubleClick {
        #[schemars(length(min = 1, max = 4096))]
        selector: String,
    },
    Focus {
        #[schemars(length(min = 1, max = 4096))]
        selector: String,
    },
    ScrollIntoView {
        #[schemars(length(min = 1, max = 4096))]
        selector: String,
    },
    Drag {
        /// Source element, as a selector or snapshot ref.
        #[schemars(length(min = 1, max = 4096))]
        source: String,
        /// Destination element, as a selector or snapshot ref.
        #[schemars(length(min = 1, max = 4096))]
        target: String,
    },
    Dialog {
        /// Accept the open JavaScript dialog when true, dismiss it when false.
        accept: bool,
        /// Value to submit to a JavaScript prompt.
        #[schemars(length(max = 4096))]
        prompt_text: Option<String>,
    },
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum ScrollDirection {
    Up,
    Down,
    Left,
    Right,
}

impl BrowserPlugin {
    pub(in crate::plugin) async fn control_browser(
        &self,
        context: &ToolInvokeContext<'_>,
        input: &BrowserActionInput,
    ) -> SdkResult<ToolInvokeOutput> {
        use serde_json::json;

        if input.frame_id.is_some()
            && matches!(
                input.action,
                BrowserAction::Navigate { .. }
                    | BrowserAction::Back
                    | BrowserAction::Forward
                    | BrowserAction::Reload
                    | BrowserAction::Dialog { .. }
            )
        {
            return Err(PluginError::invalid_params(
                "This action applies to the whole page. Omit frame_id.",
            ));
        }
        let deadline = Deadline::new(Duration::from_millis(input.timeout_ms));
        let access = self
            .browser_access_until(context, &input.session_id, false, &deadline)
            .await?;
        let (kind, mut command) = match &input.action {
            BrowserAction::Navigate { url } => {
                let url = prepare_fetch_url(url.trim()).map_err(PluginError::invalid_params)?;
                deadline
                    .run(self.validate_browser_destination(access.page.preview.as_ref(), &url))
                    .await
                    .map_err(|_| action_timeout())??;
                ("navigate", navigation_command(&url, input.timeout_ms))
            }
            BrowserAction::Back => ("back", json!({"action": "back"})),
            BrowserAction::Forward => ("forward", json!({"action": "forward"})),
            BrowserAction::Reload => ("reload", json!({"action": "reload"})),
            BrowserAction::Press { key } => {
                ("press", json!({"action": "press", "key": key.trim()}))
            }
            BrowserAction::Scroll {
                direction,
                amount,
                selector,
            } => (
                "scroll",
                json!({
                    "action": "scroll", "direction": direction, "amount": amount,
                    "selector": selector.as_deref().map(str::trim).or(input.frame_id.as_ref().map(|_| ":root")),
                }),
            ),
            BrowserAction::Select { selector, values } => (
                "select",
                json!({
                    "action": "select", "selector": selector.trim(), "values": values,
                }),
            ),
            BrowserAction::SetChecked { selector, checked } => (
                "set_checked",
                json!({
                    "action": if *checked { "check" } else { "uncheck" }, "selector": selector.trim(),
                }),
            ),
            BrowserAction::Dialog {
                accept,
                prompt_text,
            } => (
                "dialog",
                json!({
                    "action": "dialog", "accept": accept, "promptText": prompt_text,
                }),
            ),
            BrowserAction::Hover { selector } => (
                "hover",
                json!({"action": "hover", "selector": selector.trim()}),
            ),
            BrowserAction::DoubleClick { selector } => (
                "double_click",
                json!({"action": "double_click", "selector": selector.trim()}),
            ),
            BrowserAction::Focus { selector } => (
                "focus",
                json!({"action": "focus", "selector": selector.trim()}),
            ),
            BrowserAction::ScrollIntoView { selector } => (
                "scroll_into_view",
                json!({"action": "scroll_into_view", "selector": selector.trim()}),
            ),
            BrowserAction::Drag { source, target } => (
                "drag",
                json!({"action": "drag", "source": source.trim(), "target": target.trim()}),
            ),
        };
        command["frameId"] = json!(input.frame_id);
        self.run_browser_command(&access, kind, command, &deadline, input.return_snapshot)
            .await
    }
}
