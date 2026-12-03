use super::*;
use agena_domain::text::{truncate_utf8_prefix, truncate_utf8_prefix_line_boundary};
use tokio::sync::Semaphore;

static SNAPSHOTS: Semaphore = Semaphore::const_new(4);

// PageEngine resolves references from a full CDP AX tree. Check the DOM in
// Chrome first so an oversized document never reaches that collection path.
const AX_PREFLIGHT: &str = r#"(() => {
    const roots = [document];
    let nodes = 0, length = 0;
    for (const root of roots) {
        const walker = document.createTreeWalker(root, NodeFilter.SHOW_ELEMENT | NodeFilter.SHOW_TEXT);
        let node;
        while ((node = walker.nextNode())) {
            if (++nodes > 12000) return false;
            if (node.nodeType === Node.TEXT_NODE) length += node.length;
            else {
                if (node.shadowRoot) roots.push(node.shadowRoot);
                if (node.localName === 'input' || node.localName === 'textarea') length += node.value.length;
                if (node.attributes.length > 512) return false;
                for (const attr of node.attributes) {
                    length += attr.name.length + attr.value.length;
                    if (length > 600000) return false;
                }
            }
            if (length > 600000) return false;
        }
    }
    return true;
})()"#;

impl BrowserPage {
    pub(super) async fn publish(
        &self,
        status: BackgroundActivityStatus,
        message: Option<&str>,
        host: &dyn HostClient,
    ) {
        let _publication = self.publish_gate.lock().await;
        let mut meta = self.activity.lock().await;
        if meta.status.is_some_and(|status| status.is_terminal()) {
            return;
        }
        let (title, url) = if self.driver.is_private() {
            ("Browser tab".into(), String::new())
        } else {
            (meta.title.clone(), meta.url.clone())
        };
        let mut activity = browser_activity(
            format!("browser_{}", self.id),
            title,
            url,
            status,
            Some(meta.started_at_ms),
            status
                .is_terminal()
                .then(|| chrono::Utc::now().timestamp_millis()),
            message.map(str::to_owned),
        );
        activity.session_id = self.owner.session_id;
        meta.status = Some(status);
        drop(meta);
        match tokio::time::timeout(Duration::from_secs(3), host.publish_activity(activity)).await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => log_secondary_plugin_failure("publish browser activity", &error),
            Err(_) => tracing::warn!("Browser activity publication timed out"),
        }
    }

    pub(super) async fn make_private(&self) -> SdkResult<()> {
        let _publication = self.publish_gate.lock().await;
        self.driver.make_private()?;
        let mut meta = self.activity.lock().await;
        meta.title = "Browser tab".into();
        meta.url.clear();
        drop(meta);
        Ok(())
    }

    pub(super) async fn snapshot(&self, options: &SnapshotOptions) -> SdkResult<BrowserSnapshot> {
        let _slot = SNAPSHOTS
            .acquire()
            .await
            .map_err(|error| PluginError::internal_error(&error))?;
        let document = self.driver.document(options.frame_id.as_deref()).await?;
        let eligible = self
            .driver
            .evaluate_in_frame_world(&document, AX_PREFLIGHT)
            .await?;
        match eligible
            .pointer("/result/value")
            .and_then(serde_json::Value::as_bool)
        {
            Some(true) => {}
            Some(false) => {
                self.verify_url(&document.url).await?;
                self.driver.invalidate_refs()?;
                return Ok(BrowserSnapshot {
                    title: String::new(),
                    url: document.url,
                    tree: String::new(),
                    truncated: true,
                });
            }
            None => {
                return Err(PluginError::internal(
                    "Chrome could not preflight the accessibility tree",
                ));
            }
        }
        if self.driver.document(options.frame_id.as_deref()).await? != document {
            return Err(document_changed());
        }
        let snapshot = self.driver.action(serde_json::json!({
            "action": "snapshot", "compact": true, "omitValues": true,
            "interactive": options.interactive, "selector": options.selector, "maxDepth": options.max_depth,
            "frameId": options.frame_id,
        }), Duration::from_secs(30)).await?;
        let url = snapshot["url"]
            .as_str()
            .ok_or_else(|| PluginError::internal("Chrome did not report a snapshot URL"))?;
        self.verify_url(url).await?;
        let tree = snapshot["snapshot"]
            .as_str()
            .ok_or_else(|| PluginError::internal("Chrome did not return an accessibility tree"))?;
        let prefix = truncate_utf8_prefix_line_boundary(tree, 30_000, false);
        let tree = if prefix.truncated {
            prefix.text.strip_suffix('\n').unwrap_or(prefix.text)
        } else {
            prefix.text
        };
        Ok(BrowserSnapshot {
            title: snapshot["title"].as_str().unwrap_or_default().to_owned(),
            url: url.to_owned(),
            tree: tree.to_owned(),
            truncated: prefix.truncated,
        })
    }

    pub(super) async fn publish_snapshot(&self, snapshot: &BrowserSnapshot, host: &dyn HostClient) {
        let mut meta = self.activity.lock().await;
        let title = if snapshot.title.trim().is_empty() {
            meta.title.clone()
        } else {
            format!(
                "Browser · {}",
                truncate_utf8_prefix(&snapshot.title, 512).text
            )
        };
        if self.driver.is_private() {
            return;
        }
        if meta.status.is_some() && meta.title == title && meta.url == snapshot.url {
            return;
        }
        meta.url.clone_from(&snapshot.url);
        meta.title = title;
        drop(meta);
        self.publish(BackgroundActivityStatus::Running, None, host)
            .await;
    }
}

impl BrowserPage {
    pub(super) async fn record_navigation(&self, event: CdpEvent, host: &dyn HostClient) {
        let Some(url) = event
            .params
            .pointer("/frame/url")
            .and_then(serde_json::Value::as_str)
            .and_then(|raw| url::Url::parse(raw).ok())
            .filter(|url| matches!(url.scheme(), "http" | "https"))
        else {
            return;
        };
        let mut meta = self.activity.lock().await;
        if self.driver.is_private() || meta.url == url.as_str() {
            return;
        }
        meta.url = url.to_string();
        meta.title = format!("Browser · {}", browser_title_target(&url));
        drop(meta);
        self.publish(BackgroundActivityStatus::Running, None, host)
            .await;
    }
}

#[derive(Default)]
pub(super) struct SnapshotOptions {
    pub(super) selector: Option<String>,
    pub(super) frame_id: Option<String>,
    pub(super) interactive: bool,
    pub(super) max_depth: Option<u8>,
}

#[derive(Serialize)]
pub(super) struct BrowserSnapshot {
    title: String,
    url: String,
    tree: String,
    truncated: bool,
}

impl BrowserSnapshot {
    pub(super) fn output(&self, title: &str, payload: serde_json::Value) -> ToolInvokeOutput {
        let page_title = self.title.trim();
        let url = truncate_utf8_prefix(&self.url, 1024).text;
        let heading = if page_title.is_empty() || page_title == self.url {
            url.to_owned()
        } else {
            format!("{}\n{url}", truncate_utf8_prefix(page_title, 512).text)
        };
        let summary = if page_title.is_empty() {
            url
        } else {
            page_title
        };
        let truncation = if self.truncated {
            "\n[Accessibility tree clipped. Use a smaller region or browser.content for page text.]"
        } else {
            ""
        };
        ToolInvokeOutput::from_parts(
            title,
            truncate_utf8_prefix(summary, 512).text,
            format!(
                "{heading}\n\n{}{truncation}{}",
                self.tree,
                opened_pages_text(&payload)
            ),
            Some(payload),
            Default::default(),
            Vec::new(),
        )
    }
}

pub(in crate::plugin) fn browser_output(
    title: &str,
    summary: String,
    payload: serde_json::Value,
) -> ToolInvokeOutput {
    let output = format!("{summary}{}", opened_pages_text(&payload));
    ToolInvokeOutput::from_parts(
        title,
        &summary,
        output,
        Some(payload),
        Default::default(),
        Vec::new(),
    )
}

fn opened_pages_text(payload: &serde_json::Value) -> String {
    let Some(opened) = payload["opened_sessions"].as_array() else {
        return String::new();
    };
    let ids: Vec<_> = opened
        .iter()
        .filter_map(serde_json::Value::as_str)
        .collect();
    format!(
        "\n\nNew browser pages: {}. Use browser.list for their URLs.",
        ids.join(", ")
    )
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, agena_plugin_sdk::ToolInput)]
#[input(
    trim("session_id", "selector", "frame_id"),
    non_empty("session_id"),
    non_empty_if_present("selector", "frame_id")
)]
#[serde(deny_unknown_fields)]
pub(in crate::plugin) struct BrowserSnapshotInput {
    pub(super) session_id: String,
    /// Scope the accessibility tree to a CSS selector in the page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[arg(max_chars = 4096)]
    selector: Option<String>,
    /// Frame ID from browser.frames. Defaults to the main document.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[arg(max_chars = 128)]
    frame_id: Option<String>,
    /// Return interactive controls and omit static page content.
    #[serde(default)]
    interactive: bool,
    /// Limit how deep the accessibility tree descends.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 30))]
    max_depth: Option<u8>,
}

impl BrowserSnapshotInput {
    pub(super) fn options(&self) -> SnapshotOptions {
        SnapshotOptions {
            selector: self.selector.clone(),
            frame_id: self.frame_id.clone(),
            interactive: self.interactive,
            max_depth: self.max_depth,
        }
    }
}

pub(super) fn browser_activity(
    id: String,
    title: String,
    description: String,
    status: BackgroundActivityStatus,
    started_at_ms: Option<i64>,
    finished_at_ms: Option<i64>,
    message: Option<String>,
) -> BackgroundActivity {
    let now = chrono::Utc::now().timestamp_millis();
    BackgroundActivity {
        id,
        kind: BackgroundActivityKind::Browser,
        status,
        title,
        description,
        command: None,
        workdir: None,
        session_id: None,
        parent_session_id: None,
        operation_id: None,
        source_part_id: None,
        created_at_ms: started_at_ms.unwrap_or(now),
        started_at_ms: started_at_ms.unwrap_or(now),
        finished_at_ms,
        next_event_at_ms: None,
        exit_code: None,
        message,
        failure: None,
        last_seq: 0,
        has_more: false,
        dropped_lines: 0,
        cancellable: status.is_active(),
        dismissible: status.is_terminal(),
    }
}

/// Human-facing title segment for a URL: host plus the non-root path.
pub(super) fn browser_title_target(url: &url::Url) -> String {
    let mut title = url.host_str().unwrap_or(url.as_str()).to_owned();
    let path = url.path().trim_end_matches('/');
    if !path.is_empty() {
        title.push_str(path);
    }
    title
}

pub(in crate::plugin) const fn default_return_snapshot() -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn clipped_snapshot_marks_truncation_and_uses_the_untitled_url_once() {
        let snapshot = BrowserSnapshot {
            title: String::new(),
            url: "https://example.test/".into(),
            tree: "button [ref=e1]".into(),
            truncated: true,
        };
        let output = snapshot.output("Browser snapshot", json!({"snapshot":snapshot}));
        assert_eq!(
            output.output_text.matches("https://example.test/").count(),
            1
        );
        assert!(output.output_text.contains("Accessibility tree clipped"));
        assert!(output.payload.unwrap().get("takeover_hint").is_none());
    }

    #[test]
    fn browser_snapshot_accepts_default_and_scoped_inputs() {
        let default = BrowserSnapshotInput::parse_input(json!({"session_id": "page"})).unwrap();
        assert!(default.options().selector.is_none());
        let scoped = BrowserSnapshotInput::parse_input(json!({
            "session_id": "page", "selector": " main form ", "interactive": true, "max_depth": 4,
        }))
        .unwrap();
        assert_eq!(scoped.options().selector.as_deref(), Some("main form"));
        assert!(
            BrowserSnapshotInput::parse_input(json!({"session_id": "page", "selector": " "}))
                .is_err()
        );
    }
}
