use agena_domain::{ViewBlock, WebSearchResult};
use serde_json::{Map, Value};

use super::BuiltinHumanRenderer;

impl BuiltinHumanRenderer {
    pub(super) fn body_range_fields(
        object: &serde_json::Map<String, Value>,
    ) -> [(&'static str, String); 4] {
        let range = object
            .get("body_range")
            .and_then(Value::as_object)
            .unwrap_or(object);
        [
            ("Page offset", Self::object_text(range, "offset")),
            (
                "Characters in this page",
                Self::object_text(range, "returned_chars"),
            ),
            (
                "Available characters",
                Self::object_text(range, "total_chars"),
            ),
            ("Next page offset", Self::object_text(range, "next_offset")),
        ]
    }

    pub(super) fn specific_web_blocks(
        key: &str,
        object: &serde_json::Map<String, Value>,
    ) -> Vec<ViewBlock> {
        let mut blocks = Vec::new();
        match key {
            "web.search" => {
                if let Some(block) = Self::details_block_if_nonempty(
                    "web-search-meta",
                    "Web search",
                    &[
                        ("Query", Self::object_text(object, "query")),
                        (
                            "Engine",
                            Self::object_string(object, "engine")
                                .or_else(|| Self::object_string(object, "backend"))
                                .unwrap_or_default(),
                        ),
                        ("Tried", Self::object_text(object, "attempted_engines")),
                        ("Partial", Self::object_text(object, "partial")),
                        ("Truncated", Self::object_text(object, "truncated")),
                        (
                            "Effective limit",
                            Self::object_text(object, "effective_limit"),
                        ),
                        ("Warnings", Self::object_text(object, "warnings")),
                        ("Engine errors", Self::object_text(object, "engine_errors")),
                        ("Usage", Self::object_text(object, "usage")),
                    ],
                ) {
                    blocks.push(block);
                }
                let results = Self::object_array(object, "results").map_or(&[][..], Vec::as_slice);
                let items = results
                    .iter()
                    .take(Self::GENERIC_MAX_ROWS)
                    .filter_map(|item| {
                        let item = item.as_object()?;
                        let url = Self::object_string(item, "url")?;
                        let title =
                            Self::object_string(item, "title").unwrap_or_else(|| url.clone());
                        let snippet = Self::object_string(item, "snippet")
                            .or_else(|| Self::object_string(item, "description"));
                        Some(WebSearchResult {
                            title: Self::bounded_generic_text(&title),
                            url,
                            snippet: snippet.as_deref().map(Self::bounded_generic_text),
                        })
                    })
                    .collect::<Vec<_>>();
                if items.is_empty() {
                    blocks.push(Self::markdown_block("search", "No web search results."));
                } else {
                    let shown = items.len();
                    blocks.push(ViewBlock::SearchResults {
                        id: Some("search".into()),
                        total: Some(results.len() as u64),
                        items,
                    });
                    blocks.extend(Self::omitted_rows("search", results.len(), shown));
                }
            }
            "web.fetch" | "web.read" => {
                let mut fields = vec![
                    ("Title", Self::object_text(object, "title")),
                    ("HTTP status", Self::object_text(object, "status")),
                    ("Content", Self::object_text(object, "content_status")),
                    ("Page ID", Self::object_text(object, "page_id")),
                    ("Content type", Self::object_text(object, "content_type")),
                    ("Rendered", Self::object_text(object, "rendered")),
                    ("Cached", Self::object_text(object, "cached")),
                    ("Source truncated", Self::object_text(object, "truncated")),
                ];
                let mut seen_urls = Vec::new();
                let mut link = None;
                for (key, label) in [
                    ("url", "URL"),
                    ("final_url", "Final URL"),
                    ("canonical_url", "Canonical URL"),
                ] {
                    let Some(url) = object
                        .get(key)
                        .and_then(Value::as_str)
                        .filter(|url| !url.trim().is_empty())
                    else {
                        continue;
                    };
                    if seen_urls.contains(&url) {
                        continue;
                    }
                    seen_urls.push(url);
                    if link.is_none()
                        && let Some(destination) = markdown_link_destination(url)
                    {
                        link = Some(format!("- [Open page]({destination})"));
                    } else {
                        fields.push((label, Self::bounded_generic_text(url)));
                    }
                }
                fields.extend(Self::body_range_fields(object));
                if let Some(link) = link {
                    let mut block = Self::details_block("web-fetch-meta", "Fetched page", &fields);
                    if let ViewBlock::Markdown { text, .. } = &mut block {
                        text.push('\n');
                        text.push_str(&link);
                    }
                    blocks.push(block);
                } else {
                    blocks.extend(Self::details_block_if_nonempty(
                        "web-fetch-meta",
                        "Fetched page",
                        &fields,
                    ));
                }
                if let Some(summary) =
                    object
                        .get("summary")
                        .and_then(Value::as_str)
                        .filter(|summary| {
                            !summary.trim().is_empty()
                                && !object
                                    .get("markdown")
                                    .and_then(Value::as_str)
                                    .is_some_and(|body| body.contains(summary.trim()))
                        })
                {
                    blocks.push(Self::markdown_block(
                        "web-fetch-summary",
                        Self::bounded_markdown(summary),
                    ));
                }
                if let Some(markdown) = object.get("markdown").and_then(Value::as_str)
                    && !markdown.trim().is_empty()
                {
                    blocks.push(Self::markdown_block(
                        "web-fetch-content",
                        Self::bounded_markdown(markdown),
                    ));
                }
                if let Some(links) = object.get("links").and_then(Value::as_array) {
                    let links = links
                        .iter()
                        .take(Self::GENERIC_MAX_ROWS)
                        .filter_map(Value::as_str)
                        .map(Self::inline_code)
                        .collect::<Vec<_>>();
                    blocks.push(
                        Self::list_block("web-fetch-links", "Links", &links).unwrap_or_else(|| {
                            Self::markdown_block("web-fetch-links", "### Links\nNo links found.")
                        }),
                    );
                }
                if let Some(warnings) = object.get("warnings").and_then(Value::as_array) {
                    blocks.push(Self::string_list_block(
                        "web-fetch-warnings",
                        "Page notes",
                        Some(warnings),
                        "No page notes.",
                    ));
                }
                if let Some(excerpts) = object.get("focus_excerpts").and_then(Value::as_array) {
                    let excerpts = excerpts
                        .iter()
                        .filter_map(Value::as_str)
                        .map(Self::bounded_human_text)
                        .collect::<Vec<_>>();
                    if let Some(block) =
                        Self::list_block("web-fetch-excerpts", "Focused excerpts", &excerpts)
                    {
                        blocks.push(block);
                    }
                }
            }
            "web.fetch_many" => {
                if let Some(block) = Self::details_block_if_nonempty(
                    "web-batch-summary",
                    "Read pages",
                    &[
                        ("Pages", Self::object_text(object, "unique_url_count")),
                        ("Readable", Self::object_text(object, "usable_count")),
                        ("Partial", Self::object_text(object, "partial")),
                    ],
                ) {
                    blocks.push(block);
                }
                let results = Self::object_array(object, "results").map_or(&[][..], Vec::as_slice);
                blocks.extend(Self::table_block(
                    "web-batch-pages",
                    vec![
                        "Title",
                        "URL",
                        "HTTP",
                        "Content",
                        "Readable",
                        "Page ID",
                        "Next page offset",
                        "Source truncated",
                        "Error",
                    ],
                    Self::limited_rows(results, |result| {
                        let result = result.as_object()?;
                        let empty = Map::new();
                        let page = result
                            .get("page")
                            .and_then(Value::as_object)
                            .unwrap_or(&empty);
                        let range = page
                            .get("body_range")
                            .and_then(Value::as_object)
                            .unwrap_or(page);
                        Some(vec![
                            Self::object_cell(page, "title"),
                            Self::object_cell(result, "url"),
                            Self::object_cell(page, "status"),
                            Self::object_cell(page, "content_status"),
                            Self::object_cell(result, "usable"),
                            Self::object_cell(page, "page_id"),
                            Self::object_cell(range, "next_offset"),
                            Self::object_cell(page, "truncated"),
                            Self::object_cell(result, "error"),
                        ])
                    }),
                ));
                for (index, result) in results
                    .iter()
                    .take(Self::MAX_DOCUMENT_BLOCKS / 2)
                    .enumerate()
                {
                    if let Some(markdown) = result["page"]["markdown"].as_str()
                        && !markdown.trim().is_empty()
                    {
                        blocks.push(Self::markdown_block(
                            format!("web-batch-content-{index}"),
                            Self::bounded_markdown(markdown),
                        ));
                    }
                }
                if blocks.is_empty() {
                    blocks.push(Self::markdown_block(
                        "web-batch-pages",
                        "No pages returned.",
                    ));
                }
            }
            "web.query" => {
                let results = Self::object_array(object, "results").map_or(&[][..], Vec::as_slice);
                blocks.extend(Self::table_block(
                    "web-query-results",
                    vec!["Title", "URL", "Passage", "Fetched"],
                    Self::limited_rows(results, |result| {
                        let result = result.as_object()?;
                        let hit = result
                            .get("hit")
                            .and_then(Value::as_object)
                            .unwrap_or(result);
                        Some(vec![
                            Self::object_cell(hit, "title"),
                            Self::object_cell(hit, "url"),
                            Self::object_cell(hit, "preview"),
                            Self::object_cell(result, "fetched_at"),
                        ])
                    }),
                ));
                if blocks.is_empty() {
                    blocks.push(Self::markdown_block(
                        "web-query-results",
                        "No matching stored pages.",
                    ));
                }
                let omitted = Self::object_count(object, "omitted_count");
                if omitted > 0 {
                    blocks.push(Self::markdown_block(
                        "web-query-summary",
                        format!("{omitted} matches omitted."),
                    ));
                }
            }
            "web.crawl" => {
                if let Some(block) = Self::details_block_if_nonempty(
                    "web-crawl-summary",
                    "Crawl run",
                    &[
                        ("Start URL", Self::object_text(object, "start_url")),
                        ("Engine", Self::object_text(object, "engine")),
                        ("Rendered", Self::object_text(object, "rendered")),
                        ("Indexed", Self::object_text(object, "stored_count")),
                        ("Cached", Self::object_text(object, "cached_count")),
                        ("Concurrency", Self::object_text(object, "concurrency")),
                        (
                            "Exact duplicates",
                            Self::object_text(object, "duplicate_count"),
                        ),
                        (
                            "Near duplicates",
                            Self::object_text(object, "near_duplicate_count"),
                        ),
                        ("Failures", Self::object_text(object, "failure_count")),
                        (
                            "Total cached documents",
                            Self::object_text(object, "total_documents"),
                        ),
                    ],
                ) {
                    blocks.push(block);
                }
                if let Some(documents) = Self::object_array(object, "documents") {
                    if let Some(table) = Self::scalar_table(
                        "web-crawl-documents",
                        "Indexed pages",
                        documents,
                        &[
                            ("title", "Title"),
                            ("url", "URL"),
                            ("depth", "Depth"),
                            ("chunk_count", "Chunks"),
                            ("fetched_at", "Fetched"),
                        ],
                    ) {
                        blocks.push(table);
                    } else if documents.is_empty() {
                        blocks.push(Self::markdown_block(
                            "web-crawl-documents",
                            "### Indexed pages\nNo pages indexed.",
                        ));
                    }
                }
                if let Some(failures) = Self::object_array(object, "failures")
                    && !failures.is_empty()
                {
                    blocks.push(Self::markdown_block(
                        "web-crawl-failures",
                        format!(
                            "### Crawl failures\n{}",
                            failures
                                .iter()
                                .map(Self::readable_problem)
                                .map(|value| format!("- {value}"))
                                .collect::<Vec<_>>()
                                .join("\n")
                        ),
                    ));
                }
                if let Some(errors) = Self::object_array(object, "page_errors")
                    && let Some(table) = Self::scalar_table(
                        "web-crawl-page-errors",
                        "Pages needing attention",
                        errors,
                        &[
                            ("url", "URL"),
                            ("reason", "Reason"),
                            ("status", "HTTP"),
                            ("content_status", "Content"),
                        ],
                    )
                {
                    blocks.push(table);
                }
            }
            _ => {}
        }
        blocks
    }

    pub(super) fn browser_snapshot_object(
        object: &serde_json::Map<String, Value>,
    ) -> Option<&serde_json::Map<String, Value>> {
        object
            .get("snapshot")
            .and_then(Value::as_object)
            .or_else(|| {
                object
                    .get("result")
                    .and_then(Value::as_object)
                    .and_then(|result| result.get("snapshot"))
                    .and_then(Value::as_object)
            })
    }

    fn browser_action_summary(key: &str, object: &serde_json::Map<String, Value>) -> String {
        let result = object.get("result").and_then(Value::as_object);
        let action = object
            .get("action")
            .or_else(|| result.and_then(|result| result.get("action")));
        let label = match key {
            "browser.open" => "opened",
            "browser.snapshot" => "inspected",
            "browser.click" => "clicked",
            "browser.type" => "typed",
            "browser.wait" => "ready",
            "browser.upload" => "files selected",
            _ => "completed",
        };
        let Some(action) = action else {
            return label.to_owned();
        };
        if let Some(action) = action.as_object() {
            if action.get("status").and_then(Value::as_str) == Some("outcome_unknown") {
                return "outcome unknown".to_owned();
            }
            if action.get("ok").and_then(Value::as_bool) == Some(false) {
                return "failed".to_owned();
            }
            if action
                .get("status")
                .and_then(Value::as_str)
                .is_some_and(|status| matches!(status, "failed" | "error"))
            {
                return "failed".to_owned();
            }
            if let Some(method) = action.get("method").and_then(Value::as_str) {
                return format!("{label} via {method}");
            }
            if key == "browser.action"
                && let Some(kind) = action.get("kind").and_then(Value::as_str)
            {
                return kind.replace('_', " ");
            }
        }
        label.to_owned()
    }

    pub(super) fn specific_browser_blocks(
        key: &str,
        object: &serde_json::Map<String, Value>,
    ) -> Vec<ViewBlock> {
        let mut blocks = Vec::new();
        match key {
            "browser.list" => {
                if let Some(sessions) = Self::object_array(object, "sessions") {
                    if !sessions.is_empty()
                        && let Some(table) = Self::scalar_table(
                            "browser-sessions",
                            "Browser pages",
                            sessions,
                            &[
                                ("session_id", "Session"),
                                ("context_id", "Context"),
                                ("opener_session_id", "Opened from"),
                                ("title", "Title"),
                                ("url", "URL"),
                                ("attached", "Attached"),
                            ],
                        )
                    {
                        blocks.push(table);
                    } else if sessions.is_empty() {
                        blocks.push(Self::markdown_block(
                            "browser-sessions",
                            "### Browser pages\nNo browser pages found.",
                        ));
                    }
                }
                let fields = [(
                    "Browser running",
                    Self::object_text(object, "browser_running"),
                )];
                if let Some(block) =
                    Self::details_block_if_nonempty("browser-status", "Browser", &fields)
                {
                    blocks.push(block);
                }
            }
            "browser.open" | "browser.snapshot" | "browser.click" | "browser.type"
            | "browser.wait" | "browser.action" | "browser.upload" => {
                let snapshot = Self::browser_snapshot_object(object);
                let fields = [
                    ("Session", Self::object_text(object, "session_id")),
                    ("Context", Self::object_text(object, "context_id")),
                    ("Frame", Self::object_text(object, "frame_id")),
                    ("Next step", Self::object_text(object, "next_step")),
                    ("Action", Self::browser_action_summary(key, object)),
                    (
                        "Observation",
                        object
                            .get("observation")
                            .and_then(Value::as_object)
                            .map(|observation| Self::object_text(observation, "message"))
                            .unwrap_or_default(),
                    ),
                    (
                        "Title",
                        snapshot
                            .map(|value| Self::object_text(value, "title"))
                            .unwrap_or_default(),
                    ),
                    (
                        "URL",
                        snapshot
                            .map(|value| Self::object_text(value, "url"))
                            .unwrap_or_default(),
                    ),
                    ("Condition", Self::object_text(object, "condition")),
                    ("Elapsed", Self::object_text(object, "elapsed_ms")),
                    (
                        "Document Requests Intercepted",
                        Self::object_text(object, "document_requests_intercepted"),
                    ),
                ];
                if let Some(block) = Self::details_block_if_nonempty(
                    "browser-page",
                    if key == "browser.upload" {
                        "File selection"
                    } else {
                        "Page result"
                    },
                    &fields,
                ) {
                    blocks.push(block);
                }
                let action = object
                    .get("action")
                    .and_then(|action| action.get("result"))
                    .or_else(|| object.get("result").and_then(|result| result.get("action")));
                if let Some(action) = action {
                    blocks.extend(Self::generic_value_blocks(
                        "browser-action",
                        if key == "browser.upload" {
                            "Selected files"
                        } else {
                            "Action"
                        },
                        action,
                    ));
                }
                if let Some(snapshot) = snapshot {
                    let truncated =
                        snapshot.get("truncated").and_then(Value::as_bool) == Some(true);
                    if let Some(elements) = Self::object_array(snapshot, "elements")
                        && let Some(table) = Self::scalar_table(
                            "browser-elements",
                            "Interactive elements",
                            elements,
                            &[
                                ("ref", "Ref"),
                                ("role", "Role"),
                                ("name", "Name"),
                                ("selector", "Selector"),
                            ],
                        )
                    {
                        blocks.push(table);
                    }
                    if let Some(tree) = Self::object_string(snapshot, "tree") {
                        let heading = if truncated {
                            "Accessibility tree (snapshot truncated)"
                        } else {
                            "Accessibility tree"
                        };
                        blocks.push(Self::markdown_code_block(
                            "browser-tree",
                            heading,
                            &tree,
                            Some("text"),
                        ));
                    } else if let Some(text) = snapshot.get("text").and_then(Value::as_str)
                        && !text.trim().is_empty()
                    {
                        let heading = if truncated {
                            "Page text (snapshot truncated)"
                        } else {
                            "Page text"
                        };
                        blocks.push(Self::markdown_block(
                            "browser-text",
                            format!("### {heading}\n{}", Self::bounded_markdown(text)),
                        ));
                    }
                }
            }
            "browser.content" => return Self::browser_content_blocks(object),
            "browser.evaluate" => return Self::browser_evaluation_blocks(object),
            "browser.frames" => return Self::browser_frame_blocks(object),
            "browser.inspect" => return Self::browser_inspection_blocks(object),
            "browser.diagnostics" => return Self::browser_diagnostic_blocks(object),
            "browser.close" => {
                let title = match object.get("closed").and_then(Value::as_bool) {
                    Some(true) => "Page closed",
                    Some(false) => "Page not closed",
                    None => "Page closure",
                };
                blocks.push(Self::details_block(
                    "browser-close",
                    title,
                    &[
                        ("Session", Self::object_text(object, "session_id")),
                        ("Reason", Self::object_text(object, "reason")),
                    ],
                ));
            }
            "browser.shutdown" => {
                let closed_pages = Self::object_array(object, "closed_sessions")
                    .map(|pages| pages.len().to_string())
                    .unwrap_or_else(|| Self::object_text(object, "closed"));
                let fields = [("Closed", closed_pages)];
                if let Some(block) =
                    Self::details_block_if_nonempty("browser-shutdown", "Browser shutdown", &fields)
                {
                    blocks.push(block);
                }
            }
            "browser.screenshot" => {
                let fields = [
                    ("Session", Self::object_text(object, "session_id")),
                    ("Path", Self::object_text(object, "path")),
                    ("Size", Self::object_text(object, "size_bytes")),
                ];
                if let Some(block) =
                    Self::details_block_if_nonempty("browser-screenshot", "Screenshot", &fields)
                {
                    blocks.push(block);
                }
            }
            "browser.download" => {
                let fields = [
                    ("Session", Self::object_text(object, "session_id")),
                    ("URL", Self::object_text(object, "url")),
                    ("Filename", Self::object_text(object, "filename")),
                    ("Path", Self::object_text(object, "path")),
                    ("Size", Self::object_text(object, "size_bytes")),
                ];
                if let Some(block) =
                    Self::details_block_if_nonempty("browser-download", "Download", &fields)
                {
                    blocks.push(block);
                }
                if let Some(redirects) = object.get("preflight_redirects") {
                    blocks.extend(Self::generic_value_blocks(
                        "browser-redirects",
                        "Preflight redirects",
                        redirects,
                    ));
                }
            }
            _ => {}
        }
        blocks
    }

    fn browser_content_blocks(object: &Map<String, Value>) -> Vec<ViewBlock> {
        let mut fields = vec![
            ("Capture", Self::object_text(object, "content_id")),
            ("Format", Self::object_text(object, "format")),
            ("URL", Self::object_text(object, "url")),
            ("Frame", Self::object_text(object, "frame_id")),
            ("Status", Self::object_text(object, "status")),
            ("Source truncated", Self::object_text(object, "truncated")),
        ];
        fields.extend(Self::body_range_fields(object));
        let mut blocks =
            Self::details_block_if_nonempty("browser-content-meta", "Page capture", &fields)
                .into_iter()
                .collect::<Vec<_>>();
        if let Some(body) = object
            .get("content")
            .or_else(|| object.get("text"))
            .and_then(Value::as_str)
            .filter(|body| !body.trim().is_empty())
        {
            let language = match object.get("format").and_then(Value::as_str) {
                Some("dom_html" | "response_html" | "html") => "html",
                _ => "text",
            };
            blocks.push(Self::markdown_code_block(
                "browser-content",
                "Captured content",
                body,
                Some(language),
            ));
        } else if object.get("status").and_then(Value::as_str) == Some("captured") {
            blocks.push(Self::markdown_block(
                "browser-content",
                "No content in this capture.",
            ));
        }
        blocks
    }

    fn browser_evaluation_blocks(object: &Map<String, Value>) -> Vec<ViewBlock> {
        let mut blocks = Self::details_block_if_nonempty(
            "browser-evaluate",
            "JavaScript evaluation",
            &[
                ("Status", Self::object_text(object, "status")),
                ("Return type", Self::object_text(object, "type")),
                ("Frame", Self::object_text(object, "frame_id")),
                ("Page closed", Self::object_text(object, "page_closed")),
                ("Result bytes", Self::object_text(object, "result_bytes")),
                ("URL", Self::object_text(object, "url")),
            ],
        )
        .into_iter()
        .collect::<Vec<_>>();
        if let Some(exception) = object.get("exception").and_then(Value::as_object) {
            blocks.push(Self::details_block(
                "browser-exception",
                "JavaScript exception",
                &[
                    ("Message", Self::object_text(exception, "message")),
                    ("Line", Self::object_text(exception, "line")),
                    ("Column", Self::object_text(exception, "column")),
                ],
            ));
        }
        if let Some(value) = object
            .get("value")
            .or_else(|| object.get("result"))
            .or_else(|| object.get("unserializable"))
        {
            if value.is_array() || value.is_object() {
                blocks.extend(Self::generic_value_blocks(
                    "browser-evaluate-value",
                    "Return value",
                    value,
                ));
            } else {
                let text = value
                    .as_str()
                    .map_or_else(|| value.to_string().into(), Self::redacted_display_text);
                blocks.push(Self::markdown_code_block(
                    "browser-evaluate-value",
                    "Return value",
                    &text,
                    Some("text"),
                ));
            }
        }
        if let Some(sessions) = object.get("opened_sessions") {
            blocks.extend(Self::generic_value_blocks(
                "browser-evaluate-sessions",
                "Opened pages",
                sessions,
            ));
        }
        blocks
    }

    fn browser_frame_blocks(object: &Map<String, Value>) -> Vec<ViewBlock> {
        let frames = Self::object_array(object, "frames").map_or(&[][..], Vec::as_slice);
        let mut blocks = vec![
            Self::scalar_table(
                "browser-frames",
                "Frames",
                frames,
                &[
                    ("frame_id", "Frame"),
                    ("parent_frame_id", "Parent"),
                    ("name", "Name"),
                    ("url", "URL"),
                    ("main", "Main"),
                    ("context_ready", "Context ready"),
                ],
            )
            .unwrap_or_else(|| Self::markdown_block("browser-frames", "No frames returned.")),
        ];
        let detached = Self::object_count(object, "detached");
        let incomplete = object.get("truncated") == Some(&Value::Bool(true));
        if detached > 0 || incomplete {
            blocks.push(Self::details_block(
                "browser-frames-status",
                "Frame list",
                &[
                    (
                        "Detached",
                        if detached > 0 {
                            detached.to_string()
                        } else {
                            String::new()
                        },
                    ),
                    (
                        "Preview",
                        if incomplete {
                            "truncated".into()
                        } else {
                            String::new()
                        },
                    ),
                ],
            ));
        }
        blocks
    }

    fn browser_inspection_blocks(object: &Map<String, Value>) -> Vec<ViewBlock> {
        let mut blocks = Self::details_block_if_nonempty(
            "browser-inspect",
            "Element inspection",
            &[
                ("Selector", Self::object_text(object, "selector")),
                ("Frame", Self::object_text(object, "frame_id")),
                ("Matches", Self::object_text(object, "match_count")),
            ],
        )
        .into_iter()
        .collect::<Vec<_>>();
        if let Some(element) = object.get("element").filter(|element| !element.is_null()) {
            blocks.extend(Self::generic_value_blocks(
                "browser-element",
                "Matched element",
                element,
            ));
        }
        blocks
    }

    fn browser_diagnostic_blocks(object: &Map<String, Value>) -> Vec<ViewBlock> {
        let mut blocks = Vec::new();
        for (key, title, columns) in [
            (
                "requests",
                "Network requests",
                &[
                    ("request_id", "Request"),
                    ("method", "Method"),
                    ("url", "URL"),
                    ("status", "HTTP"),
                    ("state", "State"),
                    ("failure", "Failure"),
                    ("duration_ms", "Duration (ms)"),
                ][..],
            ),
            (
                "logs",
                "Console and exceptions",
                &[
                    ("seq", "Sequence"),
                    ("kind", "Kind"),
                    ("level", "Level"),
                    ("message", "Message"),
                    ("url", "URL"),
                    ("line", "Line"),
                    ("column", "Column"),
                ][..],
            ),
        ] {
            if let Some(values) = Self::object_array(object, key) {
                let id = format!("browser-{key}");
                blocks.push(
                    Self::scalar_table(&id, title, values, columns).unwrap_or_else(|| {
                        Self::markdown_block(&id, format!("### {title}\nNo entries returned."))
                    }),
                );
            }
        }
        if let Some(request) = object.get("request").and_then(Value::as_object) {
            blocks.extend(Self::generic_object_view(
                "browser-request",
                "Network request",
                request,
                &[],
            ));
        } else if object.contains_key("request_id") {
            blocks.push(Self::details_block(
                "browser-request",
                "Network request",
                &[
                    ("Request", Self::object_text(object, "request_id")),
                    ("Status", Self::object_text(object, "status")),
                ],
            ));
        }
        if let Some(body) = object.get("body").and_then(Value::as_object) {
            blocks.extend(Self::details_block_if_nonempty(
                "browser-body-status",
                "Response body",
                &[
                    ("Status", Self::object_text(body, "status")),
                    ("Truncated", Self::object_text(body, "truncated")),
                ],
            ));
            if let Some(text) = body
                .get("text")
                .and_then(Value::as_str)
                .filter(|text| !text.is_empty())
            {
                blocks.push(Self::markdown_code_block(
                    "browser-response-body",
                    "Body preview",
                    text,
                    Some("text"),
                ));
            }
        }
        blocks.extend(Self::details_block_if_nonempty(
            "browser-diagnostics",
            "Diagnostics cursor",
            &[
                ("Next sequence", Self::object_text(object, "next_seq")),
                (
                    "Oldest retained",
                    Self::object_text(object, "oldest_retained_seq"),
                ),
                ("More available", Self::object_text(object, "has_more")),
            ],
        ));
        blocks
    }
}

fn markdown_link_destination(address: &str) -> Option<String> {
    let url = url::Url::parse(address).ok()?;
    matches!(url.scheme(), "http" | "https").then(|| {
        url.as_str()
            .replace('(', "%28")
            .replace(')', "%29")
            .replace('\\', "%5C")
    })
}
