//! Presentation metadata coverage test across all bundled plugins.

use std::collections::BTreeSet;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;

// Must stay aligned with `agena_tool_api::PLUGIN_SUMMARY_MAX_CHARS` and `TOOL_SUMMARY_MAX_CHARS`.
const PLUGIN_SUMMARY_MAX_CHARS: usize = 280;
const TOOL_SUMMARY_MAX_CHARS: usize = 240;

#[test]
fn every_bundled_plugin_declares_complete_presentation_metadata() {
    let manifests = crate::capability_manifest::bundled_plugin_manifests();
    let registered: BTreeSet<_> = crate::plugins::sources::bundled_plugin_entries()
        .into_keys()
        .collect();
    let declared: BTreeSet<_> = manifests
        .iter()
        .map(|(manifest, _)| format!("{}.{}", manifest.namespace, manifest.name))
        .collect();
    assert_eq!(
        declared, registered,
        "metadata coverage must include every registered plugin"
    );

    for (manifest, _) in manifests {
        let id = format!("{}.{}", manifest.namespace, manifest.name);
        assert!(
            manifest
                .display_name
                .as_deref()
                .is_some_and(|name| !name.trim().is_empty()),
            "{id}: display name"
        );
        assert!(!manifest.version.trim().is_empty(), "{id}: version");
        assert_eq!(manifest.authors, ["canxin121"], "{id}: authors");
        let summary = manifest
            .summary
            .as_deref()
            .map(str::trim)
            .filter(|summary| !summary.is_empty())
            .unwrap_or_else(|| panic!("{id}: summary"));
        let help = manifest
            .help
            .as_deref()
            .map(str::trim)
            .filter(|help| !help.is_empty())
            .unwrap_or_else(|| panic!("{id}: help"));
        assert!(
            summary.chars().count() <= PLUGIN_SUMMARY_MAX_CHARS,
            "{id}: summary exceeds {PLUGIN_SUMMARY_MAX_CHARS} chars ({} chars): {summary}",
            summary.chars().count()
        );
        assert_ne!(
            help, summary,
            "{id}: help must provide guidance beyond repeating summary"
        );
        assert!(!manifest.tags.is_empty(), "{id}: tags");
        let chinese = manifest
            .translations
            .get("zh-CN")
            .expect("Chinese plugin documentation");
        let zh_summary = chinese
            .summary
            .as_deref()
            .map(str::trim)
            .filter(|summary| !summary.is_empty())
            .unwrap_or_else(|| panic!("{id}: Chinese summary"));
        let zh_help = chinese
            .help
            .as_deref()
            .map(str::trim)
            .filter(|help| !help.is_empty())
            .unwrap_or_else(|| panic!("{id}: Chinese help"));
        assert!(
            zh_summary.chars().count() <= PLUGIN_SUMMARY_MAX_CHARS,
            "{id}: Chinese summary exceeds {PLUGIN_SUMMARY_MAX_CHARS} chars ({} chars): {zh_summary}",
            zh_summary.chars().count()
        );
        assert_ne!(
            zh_help, zh_summary,
            "{id}: Chinese help must provide guidance beyond repeating summary"
        );

        for tool in &manifest.tools {
            let tool_id = format!("{id}.{}", tool.name);
            let tool_summary = tool
                .docs
                .summary
                .as_deref()
                .map(str::trim)
                .filter(|summary| !summary.is_empty())
                .unwrap_or_else(|| panic!("{tool_id}: tool summary"));
            assert!(
                tool_summary.chars().count() <= TOOL_SUMMARY_MAX_CHARS,
                "{tool_id}: tool summary exceeds {TOOL_SUMMARY_MAX_CHARS} chars ({} chars): {tool_summary}",
                tool_summary.chars().count()
            );
            assert!(
                !tool_summary.starts_with("Requires a ")
                    && !tool_summary.starts_with("Requires an ")
                    && !tool_summary.starts_with("Model-based tools default"),
                "{tool_id}: tool summary must lead with capability instead of boilerplate prefix: {tool_summary}"
            );
        }

        let icon = manifest.icon.as_deref().expect("bundled plugin icon");
        let encoded = icon
            .strip_prefix("data:image/svg+xml;base64,")
            .expect("self-contained SVG data URI");
        let svg = String::from_utf8(STANDARD.decode(encoded).expect("valid base64 icon"))
            .expect("UTF-8 SVG");
        assert!(
            svg.starts_with("<svg ") && svg.trim_end().ends_with("</svg>"),
            "{id}: SVG document"
        );
        assert!(svg.contains("fill=\"#"), "{id}: explicit image color");
        assert!(
            !svg.contains("currentColor"),
            "{id}: image color must not depend on host CSS"
        );
        assert_eq!(
            agena_plugin_host::sdk::normalize_plugin_icon(icon).as_deref(),
            Some(icon),
            "{id}: supported icon source"
        );
    }
}
