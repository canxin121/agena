use agena_domain::{AttachmentSource, RawOutput, ViewBlock};
use agena_tool::{RenderContext, ToolHumanRenderer};
use serde_json::{Value, json};

use super::BuiltinHumanRenderer;

#[cfg(test)]
mod projection_regression_tests {
    use super::*;

    fn render(tool: &str, payload: Value) -> Vec<ViewBlock> {
        let raw = RawOutput {
            payload: Some(payload.clone()),
            ..Default::default()
        };
        let blocks = BuiltinHumanRenderer::new(tool)
            .render_human(&RenderContext::default(), &raw)
            .unwrap();
        assert_eq!(raw.payload, Some(payload));
        blocks
    }

    fn text_for<'a>(blocks: &'a [ViewBlock], id: &str) -> &'a str {
        blocks
            .iter()
            .find(|block| block.block_id() == Some(id))
            .and_then(ViewBlock::text_value)
            .unwrap()
    }

    #[test]
    fn generic_views_redact_depth_cutoffs_mixed_lists_and_table_cells() {
        let payload = json!({
            "details": {"outer": {"inner": {"authorization": "depth-canary", "label": "depth visible"}}},
            "rows": [
                {"details": "scalar row"},
                {"details": {"x-api-key": "table-canary", "label": "cell visible"}},
            ],
            "mixed": ["text", {"result": {"accessToken": "list-canary", "label": "list visible"}}],
            "settings": [{"path": null, "key": "providers.example.api_key", "value": "path-canary"}],
        });
        for payload in [payload.clone(), json!({"text": payload.to_string()})] {
            let encoded = serde_json::to_string(&render("plugin.operation", payload)).unwrap();
            for canary in ["depth-canary", "table-canary", "list-canary", "path-canary"] {
                assert!(!encoded.contains(canary), "{encoded}");
            }
            for label in [
                "depth visible",
                "cell visible",
                "list visible",
                "scalar row",
                "[redacted]",
            ] {
                assert!(encoded.contains(label), "{encoded}");
            }
        }

        let blocks = render(
            "web.fetch_many",
            json!({
                "results": [{"url": "https://example.test/", "error": {
                    "message": "fetch failed", "context": {"password": "typed-table-canary"}
                }}]
            }),
        );
        let encoded = serde_json::to_string(&blocks).unwrap();
        assert!(encoded.contains("fetch failed") && encoded.contains("[redacted]"));
        assert!(!encoded.contains("typed-table-canary"));
    }

    #[test]
    fn readable_web_and_browser_bodies_use_the_document_budget() {
        let body = format!("# Start\n{}\n## Last heading", "界".repeat(5_000));
        let page = json!({"markdown": body, "page_id": "page-1", "next_offset": 5024});
        let cases = [
            ("web.fetch", page.clone(), "web-fetch-content"),
            ("web.read", page.clone(), "web-fetch-content"),
            (
                "web.fetch_many",
                json!({"results": [{"page": page}]}),
                "web-batch-content-0",
            ),
            (
                "browser.snapshot",
                json!({"snapshot": {"text": body}}),
                "browser-text",
            ),
        ];
        for (tool, payload, id) in cases {
            let blocks = render(tool, payload);
            assert!(text_for(&blocks, id).ends_with(&body), "{tool}");
        }
    }

    #[test]
    fn page_view_truncation_keeps_the_producers_continuation_offset() {
        let body = format!("# First\n{}\n## Last", "界".repeat(16_000));
        let link = format!("https://example.test/{}", "x".repeat(1800));
        let blocks = render(
            "web.read",
            json!({
                "page_id": "page-1", "returned_chars": body.chars().count(), "next_offset": 17000,
                "truncated": false, "markdown": body, "links": [link],
                "text": format!("Page ID: page-1\n{body}"),
            }),
        );
        let preview = text_for(&blocks, "web-fetch-content");
        assert!(preview.starts_with("# First") && preview.ends_with("## Last"));
        assert!(preview.contains("middle truncated in this view"));
        assert!(text_for(&blocks, "web-fetch-meta").contains("**Next page offset**: 17000"));
        assert!(text_for(&blocks, "web-fetch-links").contains(&link));
        assert!(
            !blocks
                .iter()
                .any(|block| block.block_id() == Some("output-text"))
        );

        let blocks = render(
            "memory.get",
            json!({
                "name": "memory-1", "body": body,
                "body_range": {"returned_chars": 16018, "next_offset": 17000},
            }),
        );
        assert!(text_for(&blocks, "memory-meta").contains("**Next page offset**: 17000"));
        assert!(text_for(&blocks, "memory-body").contains("middle truncated in this view"));
    }

    #[test]
    fn typed_lsp_views_report_hover_and_location_truncation() {
        let blocks = render(
            "lsp.hover",
            json!({"contents":"hover result","truncated":true}),
        );
        assert_eq!(text_for(&blocks, "hover"), "hover result");
        assert_eq!(
            text_for(&blocks, "lsp-hover-status"),
            "Hover information truncated."
        );
        for (tool, id, label) in [
            ("lsp.definition", "definitions-status", "Definitions"),
            (
                "lsp.implementation",
                "implementations-status",
                "Implementations",
            ),
            ("lsp.references", "references-status", "References"),
        ] {
            let blocks = render(
                tool,
                json!({
                    "locations":["sample.rs:7:1"],"total_locations":3,"truncated":true,
                }),
            );
            assert_eq!(
                text_for(&blocks, id),
                format!("{label} truncated. Showing 1 of 3.")
            );
        }
    }

    #[test]
    fn structured_realtime_transcripts_render_as_a_body() {
        for tool in ["chatgpt.realtime", "gemini.realtime"] {
            let blocks = render(
                tool,
                json!({"transcript":"Voice transcript","completed":true}),
            );
            assert_eq!(text_for(&blocks, "provider-transcript"), "Voice transcript");
        }
    }
}

#[cfg(test)]
mod attachment_output_tests {
    use super::*;

    #[test]
    fn generated_images_render_media_without_redundant_attachment_metadata() {
        let raw: RawOutput = serde_json::from_value(json!({
            "payload": {"text": "Generated image"},
            "attachments": [{
                "kind": "image", "mime": "image/png", "filename": "image.png",
                "source": {"source": "local_path", "path": "/generated/image.png"},
                "size_bytes": 2401099,
            }],
        }))
        .unwrap();
        let blocks = BuiltinHumanRenderer::new("image_generation")
            .render_human(&RenderContext::default(), &raw)
            .unwrap();
        assert_eq!(
            blocks
                .iter()
                .filter(|block| matches!(block, ViewBlock::Media { .. }))
                .count(),
            1,
        );
        assert!(
            !blocks
                .iter()
                .any(|block| block.block_id() == Some("attachments"))
        );
        assert!(blocks.iter().any(|block| matches!(block,
            ViewBlock::Markdown { text, .. } if text.contains("Generated image")
        )));
        assert_eq!(
            blocks
                .iter()
                .filter_map(ViewBlock::text_value)
                .map(|text| text.matches("Generated image").count())
                .sum::<usize>(),
            1,
            "the text payload must not also appear in a Details/Text block",
        );
    }

    #[test]
    fn fallback_keeps_distinct_details_but_displays_its_text_only_once() {
        for payload in [
            json!("A rose in a vase"),
            json!({"text": "A rose in a vase"}),
        ] {
            let raw = RawOutput {
                payload: Some(payload),
                ..Default::default()
            };
            let blocks = BuiltinHumanRenderer::new("image_generation")
                .render_human(&RenderContext::default(), &raw)
                .unwrap();
            assert_eq!(blocks.len(), 1);
            assert_eq!(blocks[0].text_value(), Some("A rose in a vase"));
        }

        let raw = RawOutput {
            payload: Some(json!({
                "text": "A rose in a vase",
                "description": "The provider revised the lighting",
                "warning": "The requested dimensions were adjusted",
                "width": 1024,
                "revision": {"text": "A different, earlier description"},
            })),
            ..Default::default()
        };
        let original = raw.clone();
        let blocks = BuiltinHumanRenderer::new("image_generation")
            .render_human(&RenderContext::default(), &raw)
            .unwrap();
        let text = blocks
            .iter()
            .filter_map(ViewBlock::text_value)
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(text.matches("A rose in a vase").count(), 1);
        assert!(text.contains("The provider revised the lighting"));
        assert!(text.contains("The requested dimensions were adjusted"));
        assert!(text.contains("1024"));
        assert!(text.contains("A different, earlier description"));
        assert_eq!(raw, original, "deduplication is presentation-only");
    }

    #[test]
    fn unavailable_attachments_keep_their_explanation() {
        let raw: RawOutput = serde_json::from_value(json!({
            "attachments": [{
                "kind": "image", "mime": "image/png", "filename": "missing.png",
                "source": {"source": "unavailable", "reason": "Original bytes expired"},
            }],
        }))
        .unwrap();
        let blocks = BuiltinHumanRenderer::new("image_generation")
            .render_human(&RenderContext::default(), &raw)
            .unwrap();
        assert!(
            blocks
                .iter()
                .any(|block| block.block_id() == Some("attachments"))
        );
        assert!(blocks.iter().any(|block| matches!(block,
            ViewBlock::Markdown { text, .. } if text.contains("Original bytes expired")
        )));
    }
}

#[cfg(test)]
mod read_attachment_output_tests {
    use super::*;

    const PATH: &str = "ai-drawings/watercolor-cat.png";
    const HASH: &str = "732d6bec7729d4b2ca21b1c8e0cf68b4037177199c80ceb8232263555070ff28";

    fn read_media_result() -> RawOutput {
        serde_json::from_value(json!({
            "payload": {
                "read_info": {"path": PATH, "sha256": HASH, "delivery": "model_input"},
                "loaded_paths": [PATH],
                "attachment": {
                    "path": PATH, "kind": "image", "mime": "image/png",
                    "filename": "watercolor-cat.png", "size_bytes": 1690348,
                    "width": 1254, "height": 1254,
                },
            },
            "attachments": [{
                "kind": "image", "mime": "image/png", "filename": "watercolor-cat.png",
                "size_bytes": 1690348, "sha256": HASH, "width": 1254, "height": 1254,
                "source": {"source": "url", "url": "agena:media:v1:7b7d"},
            }],
        }))
        .unwrap()
    }

    fn render(raw: &RawOutput) -> Vec<ViewBlock> {
        BuiltinHumanRenderer::new("fs.read_media")
            .render_human(&RenderContext::default(), raw)
            .unwrap()
    }

    fn has_read_metadata(blocks: &[ViewBlock]) -> bool {
        blocks
            .iter()
            .any(|block| block.block_id() == Some("attachment"))
    }

    #[test]
    fn matching_immutable_read_media_keeps_path_and_preview_without_metadata_list() {
        let mut raw = read_media_result();
        assert_eq!(
            render(&raw)
                .iter()
                .filter_map(ViewBlock::block_id)
                .collect::<Vec<_>>(),
            ["loaded-paths", "media"],
            "a normal immutable media read is one path and one preview",
        );
        // Other Read output remains useful even when its attachment facts are
        // represented by a media card instead of the old metadata list.
        let payload = raw.payload.as_mut().unwrap();
        payload["preview"] = json!("A separate readable note");
        payload["truncated"] = json!(true);
        let original = raw.clone();
        let blocks = render(&raw);
        assert!(!has_read_metadata(&blocks), "{blocks:?}");
        assert!(
            !blocks
                .iter()
                .any(|block| block.block_id() == Some("attachments"))
        );
        assert_eq!(
            blocks
                .iter()
                .filter(|block| matches!(block, ViewBlock::Media { .. }))
                .count(),
            1
        );
        let paths = blocks
            .iter()
            .find(|block| block.block_id() == Some("loaded-paths"))
            .and_then(ViewBlock::text_value)
            .unwrap();
        assert!(paths.contains(PATH));
        let text = blocks
            .iter()
            .filter_map(ViewBlock::text_value)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("A separate readable note"));
        assert!(text.contains("Preview truncated"));
        assert!(
            !text.contains("**MIME**") && !text.contains("**Size**") && !text.contains("**Width**")
        );
        assert_eq!(
            raw, original,
            "presentation never rewrites the stored result"
        );
    }

    #[test]
    fn read_metadata_keeps_distinct_or_unidentified_attachment_facts() {
        let mut cases = Vec::new();
        let mut raw = read_media_result();
        raw.attachments[0].sha256 = Some("a".repeat(64));
        cases.push(("different content", raw));
        let mut raw = read_media_result();
        raw.attachments[0].filename = Some("different.png".into());
        cases.push(("different filename", raw));
        let mut raw = read_media_result();
        raw.attachments[0].width = Some(1024);
        cases.push(("different dimensions", raw));
        let mut raw = read_media_result();
        raw.attachments[0].size_bytes = Some(42);
        cases.push(("different size", raw));
        let mut raw = read_media_result();
        raw.payload.as_mut().unwrap()["loaded_paths"] = json!([]);
        cases.push(("path is not shown elsewhere", raw));
        let mut raw = read_media_result();
        raw.payload.as_mut().unwrap()["read_info"]["path"] = json!("another/image.png");
        cases.push(("hash belongs to another read", raw));
        let mut raw = read_media_result();
        raw.payload.as_mut().unwrap()["read_info"]["sha256"] = Value::Null;
        cases.push(("no immutable identity", raw));
        for (reason, raw) in cases {
            let blocks = render(&raw);
            assert!(has_read_metadata(&blocks), "{reason}: {blocks:?}");
            assert!(
                blocks
                    .iter()
                    .any(|block| matches!(block, ViewBlock::Media { .. }))
            );
        }
    }

    #[test]
    fn unavailable_provider_only_and_descriptor_only_reads_keep_metadata() {
        for source in [
            AttachmentSource::Unavailable {
                reason: "Original bytes expired".into(),
            },
            AttachmentSource::FileId {
                file_id: "provider-file-123".into(),
            },
            AttachmentSource::ProviderData {
                route: "provider-only".into(),
                data: "AA==".into(),
            },
            AttachmentSource::Url {
                url: "unknown:provider-file-123".into(),
            },
            AttachmentSource::Base64 {
                data: String::new(),
            },
        ] {
            let mut raw = read_media_result();
            raw.attachments[0].source = source;
            let original = raw.clone();
            assert!(
                has_read_metadata(&render(&raw)),
                "{:?}",
                raw.attachments[0].source
            );
            assert_eq!(raw, original);
        }
        let mut raw = read_media_result();
        raw.attachments.clear();
        let blocks = render(&raw);
        assert!(has_read_metadata(&blocks));
        assert!(
            !blocks
                .iter()
                .any(|block| matches!(block, ViewBlock::Media { .. }))
        );
    }

    #[test]
    fn local_read_media_card_requires_the_exact_visible_path() {
        let mut raw = read_media_result();
        raw.payload.as_mut().unwrap()["read_info"] = Value::Null;
        raw.attachments[0].sha256 = None;
        raw.attachments[0].source = AttachmentSource::LocalPath { path: PATH.into() };
        assert!(!has_read_metadata(&render(&raw)));
        raw.attachments[0].source = AttachmentSource::LocalPath {
            path: "another-directory/watercolor-cat.png".into(),
        };
        assert!(
            has_read_metadata(&render(&raw)),
            "a shared filename is not a shared path"
        );
    }
}

#[cfg(test)]
mod provider_metadata_tests {
    use super::*;

    #[test]
    fn provider_metadata_does_not_repeat_the_image_operation_title_without_facts() {
        let raw: RawOutput = serde_json::from_value(json!({
            "payload": {
                "provider": "chatgpt",
                "pending": false,
                "continuation_required": false,
                "response": {"response": {"data": [{"b64_json": "[saved as attachment]"}]}},
            },
            "attachments": [{
                "kind": "image", "mime": "image/png", "filename": "image.png",
                "source": {"source": "local_path", "path": "/generated/image.png"},
                "size_bytes": 2401099,
            }],
        }))
        .unwrap();
        let original = raw.clone();
        let blocks = BuiltinHumanRenderer::new("chatgpt.image_generate")
            .render_human(&RenderContext::default(), &raw)
            .unwrap();
        assert!(
            matches!(blocks.as_slice(), [ViewBlock::Media { .. }]),
            "the image must remain without a repeated title or generic payload fallback: {blocks:?}",
        );
        assert_eq!(raw, original, "the durable output is unchanged");

        // This rule belongs only to the generated provider metadata block;
        // a plugin's intentional standalone heading must retain its content.
        let custom =
            BuiltinHumanRenderer::compact_blocks(vec![BuiltinHumanRenderer::markdown_block(
                "custom-heading",
                "### A useful section",
            )]);
        assert_eq!(custom.len(), 1);
        assert_eq!(custom[0].text_value(), Some("### A useful section"));
    }

    #[test]
    fn provider_metadata_keeps_status_model_and_continuation_facts() {
        let raw = RawOutput {
            payload: Some(json!({
                "provider": "chatgpt",
                "model": "image-model-test",
                "status": "failed",
                "continuation_required": true,
            })),
            ..Default::default()
        };
        let original = raw.clone();
        let blocks = BuiltinHumanRenderer::new("chatgpt.image_generate")
            .render_human(&RenderContext::default(), &raw)
            .unwrap();
        let metadata = blocks
            .iter()
            .find(|block| block.block_id() == Some("provider-meta"))
            .and_then(ViewBlock::text_value)
            .expect("provider metadata with useful fields remains visible");
        assert!(metadata.contains("**Status**: failed"));
        assert!(metadata.contains("**Model**: ` image-model-test `"));
        assert!(metadata.contains("**Continuation required**: true"));
        assert_eq!(raw, original, "the durable output is unchanged");
    }
}

#[cfg(test)]
mod terminal_output_tests {
    use super::*;

    fn result(resource: Option<agena_domain::ContentRef>) -> RawOutput {
        RawOutput {
            payload: Some(json!({
                "action": "open", "output_resource": resource,
                "output": "1\r\n2\r\n", "terminal": {
                    "rows": 24, "cols": 80, "cursor_row": 2, "cursor_col": 0,
                    "cursor_visible": true, "alternate_screen": false,
                    "bracketed_paste": false, "application_cursor": false,
                    "text": "1\n2", "truncated": false
                }
            })),
            ..Default::default()
        }
    }

    #[test]
    fn native_terminal_resource_replaces_inline_screen_and_raw_output() {
        let resource = agena_domain::ContentRef {
            resource_id: agena_domain::ContentId::new(),
            kind: agena_domain::ContentKind::Terminal,
        };
        let blocks = BuiltinHumanRenderer::new("shell.open")
            .render_human(&RenderContext::default(), &result(Some(resource.clone())))
            .unwrap();
        assert_eq!(blocks.iter().filter(|block| matches!(block, ViewBlock::Content { resource: value, .. } if value == &resource)).count(), 1);
        assert!(
            !blocks
                .iter()
                .any(|block| matches!(block, ViewBlock::Log { .. } | ViewBlock::Command { .. }))
        );
    }

    #[test]
    fn inline_terminal_screen_does_not_repeat_escaped_crlf_output() {
        let blocks = BuiltinHumanRenderer::new("shell.open")
            .render_human(&RenderContext::default(), &result(None))
            .unwrap();
        let logs = blocks
            .iter()
            .filter_map(|block| match block {
                ViewBlock::Log { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(logs, vec!["1\n2"]);
    }
}

#[cfg(test)]
mod inline_ui_tests {
    use super::*;
    #[test]
    fn inline_ui_prepare_returns_a_body_reference_without_auto_displaying_ui() {
        let reference = "ui_123_0123456789abcdef0123456789abcdef";
        let document: Value =
            serde_json::from_str(include_str!("../../../../../examples/inline-ui/reply.json"))
                .unwrap();
        let raw = RawOutput {
            payload: Some(
                json!({"inline_ui_prepared":{"reference":reference,"document":document}}),
            ),
            ..Default::default()
        };
        let model = BuiltinHumanRenderer::inline_reply_model("inline_ui.prepare", &raw).unwrap();
        let response: Value = serde_json::from_str(&model).unwrap();
        assert_eq!(response["embed"], format!("```inline-ui\n{reference}\n```"));
        assert!(!model.contains("[[inline-ui:"));
        assert!(!model.contains("\"document\""));
        assert!(!model.contains("\"published\""));
        let blocks = BuiltinHumanRenderer::new("inline_ui.prepare")
            .render_human(&RenderContext::default(), &raw)
            .unwrap();
        assert!(matches!(blocks.as_slice(), [ViewBlock::Text { .. }]));
        assert!(BuiltinHumanRenderer::inline_reply_model("inline_ui.present", &raw).is_none());
    }

    #[test]
    fn prepared_human_status_reads_the_reference_without_validating_the_document() {
        let raw = RawOutput {
            payload: Some(json!({"inline_ui_prepared":{
                "reference":"ui_123_0123456789abcdef0123456789abcdef",
                "document":{"unused":"x".repeat(60_000)}
            }})),
            ..Default::default()
        };
        assert!(BuiltinHumanRenderer::inline_reply_model("inline_ui.prepare", &raw).is_none());
        let blocks = BuiltinHumanRenderer::new("inline_ui.prepare")
            .render_human(&RenderContext::default(), &raw)
            .unwrap();
        assert!(
            matches!(blocks.as_slice(), [ViewBlock::Text { id: Some(id), .. }] if id == "inline-ui-prepared")
        );
    }
}

#[cfg(test)]
mod file_search_projection_tests {
    use super::*;

    fn render(tool_name: &str, payload: Value) -> (RawOutput, Vec<ViewBlock>) {
        let raw = RawOutput {
            payload: Some(payload),
            ..Default::default()
        };
        let blocks = BuiltinHumanRenderer::new(tool_name)
            .render_human(&RenderContext::default(), &raw)
            .unwrap();
        (raw, blocks)
    }

    #[test]
    fn grep_files_and_partial_counts_keep_records_and_shared_summary() {
        for (mode, records, expected) in [
            (
                "files",
                json!([{"kind":"file", "path":"C:/one:two.rs"}]),
                "1 matching file · truncated",
            ),
            (
                "count",
                json!([{"kind":"count", "path":"C:/one:two.rs", "count":90, "complete":false}]),
                "1 matching file · truncated",
            ),
        ] {
            let payload = json!({"mode":mode, "records":records, "scan_complete":false,
                "truncated":true, "note":"Search budget reached"});
            let original = payload.clone();
            let (raw, blocks) = render("fs.grep", payload);
            assert_eq!(
                BuiltinHumanRenderer::human_summary_for_tool("fs.grep", &raw),
                expected
            );
            let rows = blocks
                .iter()
                .find_map(|block| match block {
                    ViewBlock::Table { rows, .. } => Some(rows),
                    _ => None,
                })
                .expect("structured records remain a table");
            assert_eq!(rows[0][0], json!("C:/one:two.rs"));
            if mode == "count" {
                assert!(rows[0].iter().any(|cell| cell == &json!("90+ (partial)")));
            }
            let status = blocks
                .iter()
                .find(|block| block.block_id() == Some("matches-status"))
                .and_then(ViewBlock::text_value)
                .unwrap();
            assert!(status.contains("Results truncated"));
            assert!(status.contains("Search budget reached"));
            assert_eq!(raw.payload, Some(original));
        }
    }

    #[test]
    fn incomplete_empty_search_and_context_lines_keep_distinct_meanings() {
        let (raw, blocks) = render("fs.grep", json!({"mode":"files", "scan_complete":false}));
        assert_eq!(
            BuiltinHumanRenderer::human_summary_for_tool("fs.grep", &raw),
            "0 matching files · incomplete"
        );
        assert!(
            blocks
                .iter()
                .filter_map(ViewBlock::text_value)
                .any(|text| text.contains("0 matching files")
                    && text.contains("search is incomplete"))
        );

        let (raw, blocks) = render(
            "fs.grep",
            json!({"records":[
                {"kind":"line", "path":"a.rs", "line":1, "text":"context", "matched":false},
                {"kind":"line", "path":"a.rs", "line":2, "text":"match", "matched":true}
            ]}),
        );
        assert_eq!(
            BuiltinHumanRenderer::human_summary_for_tool("fs.grep", &raw),
            "1 match"
        );
        let rows = blocks
            .iter()
            .find_map(|block| match block {
                ViewBlock::Table { rows, .. } => Some(rows),
                _ => None,
            })
            .unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0][2], json!("context"));
        assert_eq!(rows[1][2], json!("match"));
    }

    #[test]
    fn legacy_search_pagination_and_glob_limits_remain_visible() {
        let (_, blocks) = render(
            "fs.grep",
            json!({"matches":12,
            "results":["a.rs:1: result"], "truncated":true}),
        );
        assert!(
            blocks
                .iter()
                .filter_map(ViewBlock::text_value)
                .any(|text| text.contains("Showing 1 of 12 matches")
                    && text.contains("Results truncated"))
        );
        let (raw, blocks) = render(
            "fs.glob",
            json!({"count":12, "paths":["a.rs"], "truncated":true}),
        );
        assert_eq!(
            BuiltinHumanRenderer::human_summary_for_tool("fs.glob", &raw),
            "12 matches · truncated"
        );
        // The headline owns the match count. The detail keeps the displayed
        // subset and warns when the producer's results were truncated.
        assert!(blocks.iter().filter_map(ViewBlock::text_value).any(|text| {
            !text.contains("12 matches")
                && text.contains("Showing 1 of 12 paths")
                && text.contains("a.rs")
                && text.contains("Results truncated")
        }));
    }

    #[test]
    fn glob_renders_scan_boundaries_and_empty_later_pages() {
        let (_, incomplete) = render(
            "fs.glob",
            json!({
                "count": 0, "truncated": true,
                "metadata": {"offset":"0", "scan_complete":"false", "stop_reason":"entry_budget"},
            }),
        );
        let text = incomplete.iter().find_map(ViewBlock::text_value).unwrap();
        assert!(
            text.contains("Scan incomplete") && text.contains("entry_budget"),
            "{text}"
        );
        assert!(!text.contains("No paths matched"));

        let (_, next) = render(
            "fs.glob",
            json!({
                "paths":["file.rs"], "scan_complete": false, "next_offset": 21
            }),
        );
        let text = next.iter().find_map(ViewBlock::text_value).unwrap();
        assert!(text.contains("file.rs"));
        assert!(text.contains("offset=21"));

        for (offset, expected) in [(0, "No paths matched."), (21, "No paths on this page.")] {
            let (_, complete) = render(
                "fs.glob",
                json!({
                    "count":0, "scan_complete":true, "offset":offset,
                }),
            );
            let text = complete.iter().find_map(ViewBlock::text_value).unwrap();
            assert!(text.contains(expected), "{text}");
        }
    }
}

#[cfg(test)]
mod memory_contract_tests {
    use super::*;

    fn project(tool: &str, value: Value) -> Vec<ViewBlock> {
        BuiltinHumanRenderer::specific_memory_blocks(tool, value.as_object().unwrap())
    }

    #[test]
    fn memory_record_view_uses_lifecycle_metadata_and_omits_technical_revisions() {
        let sha256 = "ab".repeat(32);
        for tool in ["memory.get", "memory.write"] {
            let blocks = project(
                tool,
                json!({
                    "name": "report-style",
                    "body": "Lead with the conclusion.",
                    "metadata": {
                        "kind": "preference",
                        "scope": {"kind": "workspace"},
                        "status": "active"
                    },
                    "sha256": sha256,
                    "memory_type": "obsolete-type",
                    "content_hash": "obsolete-sha"
                }),
            );
            let display = serde_json::to_string(&blocks).unwrap();
            assert!(display.contains("preference"));
            assert!(display.contains("workspace"));
            assert!(display.contains("active"));
            assert!(!display.contains(&sha256));
            assert!(!display.contains("SHA-256"));
            assert!(!display.contains("obsolete-type"));
            assert!(!display.contains("obsolete-sha"));
        }
    }

    #[test]
    fn memory_tables_read_nested_metadata_and_search_excerpts() {
        let record = json!({
            "name": "report-style",
            "description": "Report preference",
            "metadata": {
                "kind": "preference",
                "scope": {"kind": "workspace"},
                "status": "active"
            },
            "excerpt": {
                "text": "Lead with the conclusion.",
                "start_line": 7,
                "end_line": 7
            },
            "read": {"name": "report-style"},
            "sha256": "current-sha"
        });
        for (tool, records) in [("memory.search", "results"), ("memory.list", "memories")] {
            let mut payload = json!({});
            payload[records] = json!([record.clone()]);
            let blocks = project(tool, payload);
            let (columns, rows) = blocks
                .iter()
                .find_map(|block| match block {
                    ViewBlock::Table { columns, rows, .. } => Some((columns, rows)),
                    _ => None,
                })
                .unwrap();
            let kind = columns.iter().position(|column| column == "Kind").unwrap();
            assert_eq!(rows[0][kind], json!("preference"));
            if tool == "memory.search" {
                let excerpt = columns
                    .iter()
                    .position(|column| column == "Excerpt")
                    .unwrap();
                assert_eq!(rows[0][excerpt], json!("Lead with the conclusion."));
            }
            assert!(!columns.iter().any(|column| column == "SHA-256"));
        }
    }

    #[test]
    fn memory_delete_view_uses_the_current_deleted_field() {
        let blocks = project(
            "memory.delete",
            json!({
                "name": "report-style",
                "deleted": true,
                "sha256": "deleted-sha",
                "removed": "obsolete-deletion-field"
            }),
        );
        let display = serde_json::to_string(&blocks).unwrap();
        assert!(display.contains("report-style"));
        assert!(display.contains("Deleted"));
        assert!(display.contains("true"));
        assert!(!display.contains("deleted-sha"));
        assert!(!display.contains("obsolete-deletion-field"));
    }
}

mod overhaul_contract_tests {
    use std::collections::HashSet;

    use agena_domain::{
        ContentField, ContentFormat, ContentId, ContentKind, ContentRef, ToolInvocation,
    };
    use agena_tool::{completed_tool_title, provider_tools::CLOUD_TOOLS};

    use super::*;

    fn raw(payload: Value) -> RawOutput {
        RawOutput {
            payload: Some(payload),
            ..Default::default()
        }
    }

    fn render(tool: &str, raw: &RawOutput) -> Vec<ViewBlock> {
        BuiltinHumanRenderer::new(tool)
            .render_human(&RenderContext::default(), raw)
            .unwrap()
    }

    fn markdown<'a>(blocks: &'a [ViewBlock], id: &str) -> &'a str {
        blocks
            .iter()
            .find(|block| block.block_id() == Some(id))
            .and_then(ViewBlock::text_value)
            .unwrap_or_else(|| panic!("missing text block {id}: {blocks:?}"))
    }

    fn display(blocks: &[ViewBlock]) -> String {
        serde_json::to_string(blocks).unwrap()
    }

    #[test]
    fn opaque_json_canary_is_redacted_from_title_summary_and_blocks() {
        let secret = "result-access-token-canary";
        let value = json!({"access_token": secret, "label": "Visible evidence"});
        let invocation = ToolInvocation::new("opaque.result", Default::default());
        for raw in [
            RawOutput::text(value.to_string()),
            RawOutput::text(json!(value.to_string()).to_string()),
            raw(json!({"message": value.to_string(), "label": "Visible evidence"})),
            raw(json!({"text": value.to_string(), "metadata": {"label": "Visible evidence"}})),
        ] {
            let title = completed_tool_title(&invocation, &raw);
            let summary = BuiltinHumanRenderer::human_summary_for_tool(&invocation.name, &raw);
            assert!(
                !title.contains(secret) && !title.contains("access_token"),
                "{title}"
            );
            assert!(
                !summary.contains(secret) && !summary.contains("access_token"),
                "{summary}"
            );
            assert!(!BuiltinHumanRenderer::human_summary(&raw).contains(secret));
            let blocks = display(&render(&invocation.name, &raw));
            assert!(
                blocks.contains("redacted") && blocks.contains("Visible evidence"),
                "{blocks}"
            );
            assert!(!blocks.contains(secret), "{blocks}");
        }
        let clipped = RawOutput::text(format!(r#"{{"access_token":"{secret}","label":"clipped"#));
        assert!(!completed_tool_title(&invocation, &clipped).contains(secret));
        assert!(!BuiltinHumanRenderer::human_summary(&clipped).contains(secret));
        assert!(!display(&render(&invocation.name, &clipped)).contains(secret));
    }

    #[test]
    fn failure_and_shell_receipt_take_precedence_over_display_strings() {
        for (tool, payload, expected) in [
            (
                "opaque",
                json!({"status":"completed","state":"failed","message":"All good","results":[1, 2]}),
                "failed",
            ),
            (
                "mcp.tools.call",
                json!({"is_error":true,"content":[{"type":"text","text":"server failure"}]}),
                "failed",
            ),
            (
                "bash",
                json!({"exit_code":1,"text":"{\"status\":\"failed\"}","metadata":{"exit_interpretation":"no_matches"}}),
                "no matches",
            ),
            (
                "shell.exec",
                json!({"exit_code":0,"text":"{\"exit_code\":24,\"status\":\"failed\"}"}),
                "passed",
            ),
        ] {
            let result = raw(payload);
            assert_eq!(
                BuiltinHumanRenderer::human_summary_for_tool(tool, &result),
                expected
            );
            let invocation = ToolInvocation::new(tool, Default::default());
            assert!(completed_tool_title(&invocation, &result).ends_with(expected));
        }
    }

    #[test]
    fn cloud_receipts_are_readable_for_every_registered_identity() {
        for tool in CLOUD_TOOLS {
            let result = raw(json!({
                "provider": tool.provider,
                "execution_location": "vendor_cloud",
                "provider_status": "completed",
                "resource_id": "vendor-471",
                "receipt_path": "receipts/cloud-471.json",
                "response": {"response": {"id": "vendor-471", "status": "completed", "vendor_fact": "transport accepted"}},
            }));
            let text = display(&render(tool.name, &result));
            assert!(
                text.contains("receipts/cloud-471.json"),
                "{}: {text}",
                tool.name
            );
            assert!(text.contains("transport accepted"), "{}: {text}", tool.name);
            assert_eq!(
                text.matches("vendor-471").count(),
                1,
                "{}: {text}",
                tool.name
            );
        }
        let result = raw(json!({
            "response": {"response": {"done": true, "error":{"message":"Batch expired at the provider"}}},
            "receipt_path":"/artifacts/expired.json",
        }));
        assert_eq!(
            BuiltinHumanRenderer::human_summary_for_tool("gemini.operations", &result),
            "failed"
        );
        let blocks = display(&render("gemini.operations", &result));
        assert_eq!(
            blocks.matches("Batch expired at the provider").count(),
            1,
            "{blocks}"
        );
        assert!(blocks.contains("/artifacts/expired.json"));
        let result = raw(json!({"response":{"response":{"input_tokens":31}}}));
        assert_eq!(
            BuiltinHumanRenderer::human_summary_for_tool("claude.count_tokens", &result),
            "31 tokens"
        );
        assert!(display(&render("claude.count_tokens", &result)).contains("31"));
        let result =
            raw(json!({"outcome":"failed","response_receipt":{"path":"receipts/shell.json"}}));
        let text = display(&render("chatgpt.shell", &result));
        assert!(text.contains("receipts/shell.json"), "{text}");
        assert_eq!(text.matches("failed").count(), 1, "{text}");
    }

    #[test]
    fn patch_and_named_edit_show_post_edit_evidence_including_diagnostic_range() {
        let validation = json!({"files":[
            {"file":"src/lib.rs","state":"current","total_diagnostics":7,"truncated":true,
             "diagnostics":[{"severity":"error","message":"expected expression",
                 "range":{"start":{"line":6,"character":1},"end":{"line":6,"character":1}}}]},
            {"file":"src/main.rs","state":"unavailable_after_edit","error":"language server disconnected"}
        ],"omitted_files":1});
        for (tool, result) in [
            (
                "fs.apply_patch",
                raw(
                    json!({"operation_id":"patch", "changes":[{"kind":"updated","path":"src/lib.rs"}], "diff":"+before", "post_edit_validation":validation}),
                ),
            ),
            (
                "fs.apply_patch",
                RawOutput::text(
                    json!({"path":"src/lib.rs","diff":"+before","post_edit_validation":validation})
                        .to_string(),
                ),
            ),
            (
                "fs.write",
                raw(
                    json!({"path":"src/lib.rs","diff":"","diff_truncated":true,"additions":8,"deletions":2,"post_edit_validation":validation}),
                ),
            ),
        ] {
            let blocks = render(tool, &result);
            let serialized = display(&blocks);
            for evidence in [
                "Post-edit diagnostics",
                "expected expression",
                "language server disconnected",
                "line 7:2",
                "Showing 1 of 7",
                "omitted from validation",
            ] {
                assert!(serialized.contains(evidence), "{tool}: {serialized}");
            }
            assert!(!serialized.contains("line 7:2:7:2"), "{serialized}");
            assert_unique_ids(&blocks);
            if tool == "fs.write" {
                assert_eq!(
                    blocks
                        .iter()
                        .filter(|block| block.block_id() == Some("diff-status"))
                        .count(),
                    1
                );
            }
        }
    }

    #[test]
    fn diagnostics_headlines_distinguish_unknown_from_an_observed_total() {
        for (payload, expected) in [
            (
                json!({"file":"a.rs","state":"unknown","entries":[],"total_diagnostics":0}),
                "diagnostics unavailable",
            ),
            (
                json!({"file":"a.rs","state":"current","entries":[],"total_diagnostics":0}),
                "0 diagnostics",
            ),
            (
                json!({"file":"a.rs","state":"current","entries":["a.rs:1:2 [error] first"],"total_diagnostics":7}),
                "7 diagnostics",
            ),
        ] {
            let result = raw(payload);
            assert_eq!(
                BuiltinHumanRenderer::human_summary_for_tool("lsp.diagnostics", &result),
                expected
            );
            let title = completed_tool_title(
                &ToolInvocation::new("lsp.diagnostics", Default::default()),
                &result,
            );
            assert!(title.ends_with(expected), "{title}");
        }
    }

    #[test]
    fn legacy_grep_keeps_drive_letters_columns_and_colons_in_match_text() {
        let blocks = render(
            "fs.grep",
            &raw(json!({"results":[
                "src/lib.rs:12: ERROR: disk full", r"C:\work\lib.rs:7:2: ERROR: disk full",
            ]})),
        );
        assert!(matches!(&blocks[0], ViewBlock::Table { columns, rows, .. }
        if columns == &["Path", "Line", "Column", "Match"]
        && rows == &vec![
            vec![json!("src/lib.rs"), json!("12"), Value::Null, json!("ERROR: disk full")],
            vec![json!(r"C:\work\lib.rs"), json!("7"), json!("2"), json!("ERROR: disk full")],
        ]));
    }

    #[test]
    fn file_and_page_cards_own_distinct_facts_and_escape_markdown() {
        let glob = render("fs.glob", &raw(json!({"paths":["with\x60tick.rs"]})));
        assert!(markdown(&glob, "matches").contains("- \x60\x60 with\x60tick.rs \x60\x60"));
        let result = raw(json!({"files":[
            {"path":"src/[main]#x.rs","status":"read","content":"fn example() {}"},
            {"path":"missing.rs","status":"error","error":"file missing"},
            {"path":"later.rs","status":"not_read_budget"}
        ]}));
        assert_eq!(
            BuiltinHumanRenderer::human_summary_for_tool("agena_fs_read_many", &result),
            "1 file read · 1 error"
        );
        let blocks = render("agena_fs_read_many", &result);
        assert!(markdown(&blocks, "file-preview-0").starts_with("### src/\\[main\\]\\#x.rs\n"));
        let doc = display(&blocks);
        for path in ["main", "missing.rs", "later.rs"] {
            assert_eq!(doc.matches(path).count(), 1, "{doc}");
        }
        let blank = render(
            "fs.read",
            &raw(json!({"preview": " \n", "loaded_paths": ["a.rs"]})),
        );
        assert!(
            !blank
                .iter()
                .any(|block| block.block_id() == Some("preview"))
        );

        let url = "https://example.test/release(1)";
        let result = raw(json!({
            "url":url,"final_url":url,"canonical_url":url,"status":200,"markdown":"# Main body",
            "text":"Page ID: read-1\n# Main body\n\nA distinct continuation note."
        }));
        for tool in ["web.fetch", "web.read"] {
            let text = display(&render(tool, &result));
            assert_eq!(text.matches("example.test").count(), 1, "{text}");
            assert!(text.contains("https://example.test/release%281%29"));
            assert_eq!(text.matches("# Main body").count(), 1, "{text}");
            assert_eq!(
                text.matches("A distinct continuation note.").count(),
                1,
                "{text}"
            );
        }
        let blocks = render("web.query", &raw(json!({"results":[],"omitted_count":0})));
        assert_eq!(
            markdown(&blocks, "web-query-results"),
            "No matching stored pages."
        );
        assert!(!display(&blocks).contains("Omitted"));
    }

    #[test]
    fn workflow_cards_keep_outcomes_and_long_finding_bodies_without_repetition() {
        for (tool, payload, expected) in [
            (
                "cron.delete",
                json!({"id":"job-221","removed":false}),
                "Schedule not found",
            ),
            (
                "cron.resume",
                json!({"job":{"id":"job-221","completed":true,"prompt":"one-shot"}}),
                "Schedule already completed",
            ),
            (
                "cron.update",
                json!({"job":{"id":"job-221","paused":true}}),
                "Schedule updated",
            ),
            (
                "browser.close",
                json!({"session_id":"job-221","closed":false}),
                "Page not closed",
            ),
            (
                "memory.write",
                json!({"name":"job-221","saved":false}),
                "Memory not saved",
            ),
        ] {
            let result = display(&render(tool, &raw(payload)));
            assert!(result.contains(expected), "{result}");
            assert_eq!(result.matches("job-221").count(), 1, "{result}");
        }
        let report = raw(json!({
            "summary":"Summary in the title","text":"Summary in the title",
            "findings":[{"severity":"high","title":"Message body","file":"a.rs","line":4,
                        "body": format!("{}\n\n## Suggested fix", "long wording ".repeat(180))}]
        }));
        let report_blocks = render("report.findings", &report);
        assert!(markdown(&report_blocks, "finding-0").ends_with("## Suggested fix"));
        assert!(!display(&report_blocks).contains("Summary in the title"));
        assert!(
            !report_blocks
                .iter()
                .any(|block| matches!(block, ViewBlock::Table { .. }))
        );

        let renamed = raw(
            json!({"session":{"id":81,"title":"Release prep"},"text":"Renamed session #81 to Release prep."}),
        );
        let blocks = display(&render("session.rename", &renamed));
        assert_eq!(blocks.matches("81").count(), 1, "{blocks}");
        assert!(!blocks.contains("Release prep"));
        let blocks = display(&render(
            "agent.wait",
            &raw(json!({"status":"ready","state":"ready"})),
        ));
        assert_eq!(blocks.matches("ready").count(), 1, "{blocks}");
    }

    #[test]
    fn mcp_projects_structured_content_once_and_renders_non_text_items() {
        let result = raw(json!({
            "text": "{\"value\":\"only one answer\"}",
            "structured_content": {"value": "only one answer"},
            "content": [
                {"type":"text","text":"{ \"value\": \"only one answer\" }"},
                {"type":"image","mimeType":"image/png","data":"aW1hZ2U="},
                {"type":"resource_link","name":"Guide","uri":"mcp://handbook"}
            ]
        }));
        let blocks = render("mcp.tools.call", &result);
        let text = display(&blocks);
        assert_eq!(text.matches("only one answer").count(), 1, "{text}");
        assert!(text.contains("mcp://handbook"), "{text}");
        assert!(blocks.iter().any(|block| matches!(block, ViewBlock::Media { artifact, .. } if artifact.mime == "image/png")));
        let prompt = raw(json!({"prompts":[{"name":"review","arguments":[
            {"name":"path","required":true,"description":"Source file"},
            {"name":"style","required":false}
        ]}]}));
        let blocks = render("mcp.prompts.list", &prompt);
        assert!(matches!(&blocks[0], ViewBlock::Table { rows, .. }
            if rows[0] == vec![json!("review"), json!("path (required) – Source file; style")]));
    }

    #[test]
    fn hosted_shell_and_advisor_keep_tail_errors_and_one_status() {
        let result = raw(
            json!({"status":"failed","output":format!("{}tail: out of space", "more output\n".repeat(1700))}),
        );
        let blocks = render("chatgpt.shell", &result);
        assert!(markdown(&blocks, "provider-shell-output").contains("tail: out of space"));
        assert_eq!(display(&blocks).matches("**Status**: failed").count(), 1);
        let result = raw(json!({"error":{"message":"advisor quota exhausted"}}));
        let blocks = display(&render("claude.advisor", &result));
        assert_eq!(blocks.matches("advisor quota exhausted").count(), 1);
        assert_eq!(blocks.matches("Advisor error").count(), 1);
        assert!(!blocks.contains("Provider error"));
    }

    #[test]
    fn opaque_and_external_agent_views_deduplicate_text_and_apply_budget() {
        for result in [
            raw(
                json!({"text":"Some unique result", "message":"Some unique result","output_capture_error":"capture disk full"}),
            ),
            RawOutput::text(
                json!({"message":"Some unique result","output_capture_error":"capture disk full"})
                    .to_string(),
            ),
        ] {
            let blocks = display(&render("opaque.result", &result));
            assert_eq!(blocks.matches("Some unique result").count(), 1, "{blocks}");
            assert_eq!(blocks.matches("capture disk full").count(), 1, "{blocks}");
        }
        let body = format!("ACP output start\n{}\nACP output end", "中".repeat(20_000));
        let mut items = vec![json!({"type":"resource","text":body})];
        items.extend((0..80).map(
            |index| json!({"type":"resource","text":format!("{index} {}", "m".repeat(4000))}),
        ));
        let result = raw(json!({"text":body,"external_agent":{"content":items}}));
        let blocks = BuiltinHumanRenderer::external_agent_blocks(&result).unwrap();
        assert!(markdown(&blocks, "acp-result").contains("ACP output end"));
        assert!(markdown(&blocks, "acp-result").contains("middle truncated in this view"));
        let serialized = display(&blocks);
        assert_eq!(serialized.matches("ACP output start").count(), 1);
        assert!(serialized.len() <= BuiltinHumanRenderer::MAX_DOCUMENT_BYTES);
        assert!(
            blocks
                .iter()
                .any(|block| block.block_id() == Some("projection-limit"))
        );
        assert_unique_ids(&blocks);
    }

    #[test]
    fn external_agent_session_items_render_agent_session_links_when_mirrored() {
        let linked = raw(json!({
            "external_agent": {
                "content": [
                    {
                        "type": "session",
                        "session_id": "native-sub-1",
                        "agena_session_id": 4503599627370500_i64,
                        "title": "Research Worker"
                    },
                    {
                        "type": "session",
                        "session_id": "unlinked-sub"
                    }
                ]
            }
        }));
        let blocks = BuiltinHumanRenderer::external_agent_blocks(&linked).unwrap();
        assert!(blocks.iter().any(|block| matches!(
            block,
            ViewBlock::AgentSession { session_id, .. } if *session_id == 4503599627370500_i64
        )));
        assert!(blocks.iter().any(|block| matches!(
            block,
            ViewBlock::Text { text, .. } if text == "Subagent unlinked-sub"
        )));
        assert_unique_ids(&blocks);
    }

    #[test]
    fn terminal_evidence_survives_screen_resource_and_command_context() {
        let blocks = render(
            "shell.read",
            &raw(json!({"terminal":{"text":"current screen","truncated":true},"exit_code":3})),
        );
        assert_eq!(markdown(&blocks, "terminal-screen"), "current screen");
        assert!(markdown(&blocks, "process-meta").contains("**Terminal screen**: truncated"));
        let resource = ContentRef {
            resource_id: ContentId::new(),
            kind: ContentKind::Log,
        };
        let blocks = render(
            "shell.exec",
            &raw(json!({"output_resource":resource,"exit_code":9})),
        );
        assert!(
            matches!(blocks.first(), Some(ViewBlock::Content { resource: value, .. }) if value == &resource)
        );
        assert!(markdown(&blocks, "process-meta").contains("**Exit code**: 9"));
        let ctx = RenderContext {
            command: Some("cargo fmt".into()),
            ..Default::default()
        };
        let result = raw(json!({"action":"exec","exit_code":0}));
        for (renderer, expected) in [
            (BuiltinHumanRenderer::new("shell.exec"), "cargo fmt"),
            (
                BuiltinHumanRenderer::new("shell.exec").with_command("cargo check"),
                "cargo check",
            ),
        ] {
            let blocks = renderer.render_human(&ctx, &result).unwrap();
            assert!(
                matches!(&blocks[0], ViewBlock::Command { command, .. } if command == expected)
            );
        }
    }

    #[test]
    fn spilled_and_managed_outputs_are_not_empty_and_media_fallback_keeps_availability() {
        let result = RawOutput {
            fields: vec![ContentField {
                pointer: "/text".into(),
                format: ContentFormat::Plain,
                resource: ContentRef {
                    resource_id: ContentId::new(),
                    kind: ContentKind::Text,
                },
            }],
            ..Default::default()
        };
        assert!(!result.is_empty() && result.has_resources());
        assert_eq!(
            BuiltinHumanRenderer::human_summary(&result),
            "1 output field"
        );
        assert!(render("fs.read", &result).is_empty());
        let result = RawOutput {
            managed_outputs: vec![agena_domain::ToolManagedOutput::new("receipt.txt")],
            ..Default::default()
        };
        let blocks = display(&render("opaque", &result));
        assert!(
            blocks.contains("receipt.txt") && !blocks.contains("No output"),
            "{blocks}"
        );

        let result: RawOutput = serde_json::from_value(json!({
            "payload":{"attachment":{"path":"old.png","kind":"image","mime":"image/png","size_bytes":49}},
            "attachments":[
                {"kind":"image","mime":"image/png","filename":"available.png","source":{"source":"url","url":"file:///available.png"}},
                {"kind":"image","mime":"image/png","filename":"old.png","source":{"source":"unavailable","reason":"bytes have expired"}},
                {"kind":"image","mime":"image/png","filename":"available.png","source":{"source":"url","url":"file:///available.png"}}
            ]
        })).unwrap();
        let blocks = render("fs.read_media", &result);
        assert!(markdown(&blocks, "attachments").contains("bytes have expired"));
        assert!(!markdown(&blocks, "attachments").contains("available.png"));
        assert!(!markdown(&blocks, "attachments").contains("old.png"));
        assert_eq!(display(&blocks).matches("file:///available.png").count(), 1);
    }

    #[test]
    fn tables_redact_only_sensitive_cells_keep_parent_context_and_note_omissions() {
        let settings = raw(json!({"items":[
            {"path":"provider.api_key","value":"settings-secret-canary","source":"workspace"},
            {"path":"ui.accent","value":"green","source":"default"}
        ]}));
        let blocks = render("settings.list", &settings);
        assert!(matches!(&blocks[0], ViewBlock::Table { rows, .. }
        if rows == &vec![
            vec![json!("provider.api_key"), json!("[redacted]"), json!("workspace")],
            vec![json!("ui.accent"), json!("green"), json!("default")],
        ]));
        assert!(!display(&blocks).contains("settings-secret-canary"));

        let columns = (0..13)
            .map(|index| (format!("field_{index:02}"), json!(index)))
            .collect::<serde_json::Map<_, _>>();
        let result = raw(json!({
            "results":[columns],
            "steps":[{"name":"Compile","checkpoints":[{"text":"compile check"}]},
                     {"name":"Test","checkpoints":[{"text":"test check"}]}],
            "a_b":{"value":"underscore-key"}, "a-b":{"value":"hyphen-key"}
        }));
        let blocks = render("plugin.result", &result);
        let text = display(&blocks);
        for label in [
            "Additional columns omitted",
            "Compile · Checkpoints",
            "Test · Checkpoints",
            "compile check",
            "test check",
            "underscore-key",
            "hyphen-key",
        ] {
            assert!(text.contains(label), "{label}: {text}");
        }
        assert_unique_ids(&blocks);
        assert_eq!(blocks, render("plugin.result", &result));

        let rows = (0..130).map(|index| json!({"name":format!("record {index}"),"metadata":{"scope":{"kind":"session","session_id":47,"instance_id":"instance"}}})).collect::<Vec<_>>();
        let blocks = display(&render("memory.list", &raw(json!({"memories":rows}))));
        assert!(blocks.contains("Session #47") && blocks.contains("of 130 rows"));
        assert!(!blocks.contains("instance_id"));
        let rows = (0..130)
            .map(|index| json!({"frame_id":format!("frame {index}")}))
            .collect::<Vec<_>>();
        let blocks = render("browser.frames", &raw(json!({"frames":rows})));
        assert!(display(&blocks).contains("of 130 rows"));
    }

    #[test]
    fn aggregate_projection_budget_applies_across_tables_and_text() {
        let row = (0..10)
            .map(|index| (format!("column{index}"), json!("x".repeat(200))))
            .collect::<serde_json::Map<_, _>>();
        let arrays = (0..12)
            .map(|index| (format!("group{index}"), json!(vec![row.clone(); 300])))
            .collect::<serde_json::Map<_, _>>();
        let result = raw(Value::Object(arrays));
        let blocks = render("opaque", &result);
        let rows = blocks.iter().filter_map(|block| match block {
            ViewBlock::Table { rows, .. } => Some(rows),
            _ => None,
        });
        assert!(blocks.len() <= BuiltinHumanRenderer::MAX_DOCUMENT_BLOCKS);
        assert!(display(&blocks).len() <= BuiltinHumanRenderer::MAX_DOCUMENT_BYTES);
        assert!(rows.clone().map(Vec::len).sum::<usize>() <= 240);
        assert!(rows.flatten().map(Vec::len).sum::<usize>() <= 1_200);
        assert!(
            blocks
                .iter()
                .any(|block| block.block_id() == Some("projection-limit"))
        );
        assert!(
            blocks
                .iter()
                .any(|block| matches!(block, ViewBlock::Table { .. }))
        );
    }

    #[test]
    fn clipped_markdown_keeps_valid_fences_and_drops_orphan_table_rows() {
        let document = format!(
            "# Start\n\x60\x60\x60rust\n{}\n\x60\x60\x60\n## End",
            "let x = 1;\n".repeat(2500)
        );
        let blocks = render("web.read", &raw(json!({"markdown":document})));
        let preview = markdown(&blocks, "web-fetch-content");
        assert_eq!(
            preview
                .lines()
                .filter(|line| line.starts_with('\x60'))
                .count(),
            4
        );
        assert!(
            preview.contains(
                "\x60\x60\x60\n\n… [middle truncated in this view] …\n\n\x60\x60\x60rust\n"
            )
        );
        assert!(preview.ends_with("## End"));
        let table = format!(
            "| Column | Value |\n| --- | --- |\n{}\n## Bottom",
            "| a | b |\n".repeat(2400)
        );
        let blocks = render("web.read", &raw(json!({"markdown":table})));
        let preview = markdown(&blocks, "web-fetch-content");
        let (before, after) = preview
            .split_once("… [middle truncated in this view] …")
            .unwrap();
        assert!(
            before
                .lines()
                .filter(|line| line.starts_with('|'))
                .all(|line| line.ends_with('|'))
        );
        assert!(after.trim().starts_with("## Bottom"), "{after}");
    }

    #[test]
    fn typed_and_json_text_receipts_share_the_lsp_and_web_formatters() {
        let cases = [
            (
                "lsp.start",
                "agena_lsp_start",
                json!({"server":"rust-analyzer","root":"/project"}),
                "lsp-start",
            ),
            (
                "lsp.stop",
                "lsp_stop",
                json!({"server":"rust-analyzer","stopped_instances":2}),
                "lsp-stop",
            ),
            (
                "lsp.symbols",
                "agena_lsp_symbols",
                json!({"symbols":[{"name":"main","kind":12,"path":"test.rs",
              "range":{"start":{"line":6,"character":1},"end":{"line":6,"character":8}}}],"total_symbols":22,"truncated":true}),
                "lsp-symbols",
            ),
            (
                "lsp.diagnostics_many",
                "agena_lsp_diagnostics_many",
                json!({"files":[{"file":"test.rs","state":"current","total_diagnostics":1,"entries":["test.rs:2:3 [warning] test warning"]}]}),
                "lsp-diagnostics-many-0-entries",
            ),
            (
                "web.search",
                "agena_web__search",
                json!({"query":"example","backend":"engine","results":[{"title":"Example","url":"https://example.test","snippet":"sample result"}]}),
                "search",
            ),
        ];
        for (typed, legacy, payload, id) in cases {
            let left = render(typed, &raw(payload.clone()));
            let right = render(legacy, &RawOutput::text(payload.to_string()));
            assert_eq!(left, right, "{typed}");
            assert!(
                left.iter().any(|block| block.block_id() == Some(id)),
                "{left:?}"
            );
        }
        let blocks = render(
            "web.search",
            &raw(
                json!({"engine":"engine","results":[{"title":"Example","url":"https://example.test","description":"sample result"}]}),
            ),
        );
        assert!(
            matches!(&blocks[1], ViewBlock::SearchResults { items, .. } if items[0].snippet.as_deref() == Some("sample result"))
        );
    }

    #[test]
    fn browser_details_expose_the_tool_specific_evidence() {
        for (tool, payload, label) in [
            (
                "browser.content",
                json!({"format":"dom_html","content_id":"capture-12","content":"<h1>Page body</h1>","next_offset":17}),
                "\x60\x60\x60html",
            ),
            (
                "browser.evaluate",
                json!({"status":"exception","exception":{"message":"TypeError: undefined","line":3}}),
                "TypeError: undefined",
            ),
            (
                "browser.frames",
                json!({"frames":[{"frame_id":"frame-11","parent_frame_id":"frame-main","context_ready":true}]}),
                "frame-main",
            ),
            (
                "browser.inspect",
                json!({"match_count":1,"selector":"#name","element":{"text":"Visible label","visible":true}}),
                "Visible label",
            ),
            (
                "browser.diagnostics",
                json!({"logs":[{"message":"Console problem","level":"error"}],"next_seq":7,"has_more":true}),
                "Next sequence",
            ),
            (
                "browser.upload",
                json!({"session_id":"pg","action":{"kind":"upload","status":"outcome_unknown"},"next_step":"Inspect the file input"}),
                "outcome unknown",
            ),
            (
                "browser.snapshot",
                json!({"snapshot":{"tree":"button: about"}}),
                "\x60\x60\x60text",
            ),
        ] {
            let blocks = render(tool, &raw(payload));
            let text = display(&blocks);
            assert!(text.contains(label), "{tool}: {text}");
            assert!(
                !blocks
                    .iter()
                    .any(|block| matches!(block, ViewBlock::Json { .. }))
            );
        }
    }

    fn assert_unique_ids(blocks: &[ViewBlock]) {
        let mut ids = HashSet::new();
        for id in blocks.iter().filter_map(ViewBlock::block_id) {
            assert!(ids.insert(id), "duplicate ID {id} in {blocks:?}");
        }
    }
}
