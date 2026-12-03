//! UI-only translations for composed tool headlines.
//!
//! `agena_tool` composes English headlines such as
//! `Execute command · cargo test · passed` and stores them with the durable
//! transcript facts. A client renders the same headline in its own language by
//! mapping the known vocabulary segment by segment: action phrases, status and
//! fact phrases, and count units. Dynamic values (paths, commands, ids, codes)
//! are never translated, and a locale without a vocabulary keeps the English
//! headline, so a missing translation never blanks a row.
//!
//! Every locale file pairs the English key with its translation and keeps the
//! canonical key sets below.

mod locale_ar;
mod locale_de;
mod locale_es;
mod locale_fr;
mod locale_hi;
mod locale_ja;
mod locale_ko;
mod locale_pt;
mod locale_zh;

/// Canonical action keys, in the order the English table declares them.
pub const ACTION_KEYS: &[&str] = &[
    "Start agent",
    "Message agent",
    "Wait for agents",
    "Continue agent",
    "Cancel agent",
    "Read",
    "Read files",
    "Write",
    "Apply patch",
    "Find files",
    "Search files",
    "Replace text",
    "Inspect file",
    "Read document",
    "Run command",
    "Execute command",
    "Spawn background command",
    "Watch command output",
    "Open interactive terminal",
    "Read terminal output",
    "List processes",
    "Show process logs",
    "Stop process",
    "Interact with terminal",
    "Resize terminal",
    "Signal terminal",
    "Start monitor",
    "Stop monitor",
    "Search tools",
    "List tools",
    "Read tool help",
    "List tool tags",
    "Call tool",
    "List plugins",
    "Search plugins",
    "List plugin tags",
    "Ask user",
    "Send notification",
    "Fetch page",
    "Read pages",
    "Continue reading page",
    "Search crawled pages",
    "Read memory",
    "Save memory",
    "Delete memory",
    "Update settings",
    "Reset settings",
    "Edit text",
    "Edit image",
    "Rename session",
    "Open page",
    "View image",
    "Inspect symbol",
    "Create",
    "Update",
    "Delete",
    "Wait for process",
    "Search web",
    "Search maps",
    "Read web context",
    "Run code",
    "Run process",
    "Run hosted shell",
    "Consult advisor",
    "Generate image via OpenAI Responses",
    "Generate image",
    "Enter snapshot",
    "Exit snapshot",
    "Find definition",
    "Find references",
    "Check diagnostics",
    "List language servers",
    "Start language server",
    "Stop language servers",
    "Find implementations",
    "Find symbols",
    "Check file diagnostics",
    "Call MCP tool",
    "Search MCP tools",
    "List MCP tools",
    "Read MCP resource",
    "List MCP resources",
    "List MCP resource templates",
    "List MCP prompts",
    "Get MCP prompt",
    "List MCP connections",
    "Inspect MCP connection",
    "Reconnect MCP connection",
    "Search memory",
    "List memories",
    "Inspect settings",
    "Create schedule",
    "List schedules",
    "Update schedule",
    "Delete schedule",
    "Pause schedule",
    "Resume schedule",
    "Show schedule history",
    "Update plan",
    "Inspect plan",
    "Clear plan",
    "Edit plan",
    "Update plan phase",
    "Review plan",
    "Set plan",
    "Review findings",
    "Inspect environment",
    "Inspect session",
    "Inspect model",
    "Inspect token usage",
    "Read setting",
    "List settings",
    "Delete setting",
    "Patch settings",
    "Validate settings",
    "Inspect snapshot",
    "Inspect repository",
    "Click element",
    "Enter text",
    "Capture page",
    "Inspect page",
    "Wait for page",
    "Close page",
    "Download file",
    "List pages",
    "Close browser",
    "Read page content",
    "Evaluate JavaScript",
    "List page frames",
    "Inspect element",
    "Inspect browser diagnostics",
    "Select upload files",
    "Crawl site",
    "Run Python",
    "Edit image via OpenAI Images API",
    "Run shell",
    "Fetch web content",
    "Read URL context",
    "Analyze images",
    "Analyze documents",
    "Upload file",
    "Inspect uploaded file",
    "Delete uploaded file",
    "Manage files",
    "Run inference",
    "Manage batches",
    "Count tokens",
    "Manage hosted agents",
    "Manage knowledge stores",
    "Manage execution containers",
    "Manage background responses",
    "Generate images via OpenAI Images API",
    "Transcribe audio",
    "Generate speech",
    "Create embeddings",
    "Moderate content",
    "Manage platform resources",
    "Analyze audio",
    "Run realtime voice",
    "Manage cloud Skills",
    "Inspect long-running operations",
    "Manage background interactions",
    "Generate video",
    "Edit video",
    "Generate music",
    "Manage context caches",
    "Analyze video",
];

/// Canonical status and fact keys.
pub const FACT_KEYS: &[&str] = &[
    "passed",
    "failed",
    "cancelled",
    "declined",
    "timed out",
    "completed",
    "running",
    "queued",
    "pending",
    "permission denied",
    "response received",
    "image response received",
    "more available",
    "truncated",
    "no output",
    "No output.",
    "search was partial or truncated",
    "1 file changed",
    "outcome unknown",
    "diagnostics unavailable",
    "no matches",
    "differences found",
    "output truncated",
    "incomplete",
    "unavailable",
    "not found",
    "structured result",
    "not closed",
    "not saved",
    "already completed",
    "renamed",
    "continuation required",
    "stopped",
    "closed",
    "updated",
    "created",
    "saved",
    "removed",
    "resumed",
    "paused",
    "valid",
    "invalid",
];

/// Canonical count-unit keys. Each key starts with the space that separates it
/// from the count in an English headline.
pub const UNIT_KEYS: &[&str] = &[
    " lines",
    " items",
    " matches",
    " files",
    " tools",
    " chunks",
    " events",
    " paths",
    " results",
    " packages",
    " steps",
    " tasks",
    " sources",
    " sessions",
    " servers",
    " tools available",
    " matching files",
    " files read",
    " files loaded",
    " files changed",
    " diagnostics",
    " symbols",
    " definitions",
    " references",
    " implementations",
    " connections",
    " resources",
    " resource templates",
    " prompts",
    " messages",
    " tokens",
    " findings",
    " errors",
    " warnings",
    " frames",
    " content blocks",
    " processes",
    " pending calls",
    " output fields",
    " outputs saved",
    " attachments",
    " images",
    " interactive elements",
    " schedules",
    " runs",
    " records",
    " settings",
    " replacements",
    " pages",
    " places",
    " outputs",
    " instances stopped",
];

/// Separator used by [`crate::compose_tool_title`] between headline parts.
const SEGMENT_SEPARATOR: &str = " · ";

struct Vocabulary {
    actions: &'static [(&'static str, &'static str)],
    facts: &'static [(&'static str, &'static str)],
    units: &'static [(&'static str, &'static str, &'static str)],
    cloud: &'static str,
    /// Exit-code label with a `{code}` placeholder.
    exit_code: &'static str,
}

macro_rules! vocabulary {
    ($tag:literal, $actions:path, $facts:path, $units:path, $cloud:path, $exit_code:path) => {
        (
            $tag,
            Vocabulary {
                actions: $actions,
                facts: $facts,
                units: $units,
                cloud: $cloud,
                exit_code: $exit_code,
            },
        )
    };
}

const LOCALES: &[(&str, Vocabulary)] = &[
    vocabulary!(
        "zh-CN",
        locale_zh::simplified::ACTIONS,
        locale_zh::simplified::FACTS,
        locale_zh::simplified::UNITS,
        locale_zh::simplified::CLOUD,
        locale_zh::simplified::EXIT_CODE
    ),
    vocabulary!(
        "zh-TW",
        locale_zh::traditional::ACTIONS,
        locale_zh::traditional::FACTS,
        locale_zh::traditional::UNITS,
        locale_zh::traditional::CLOUD,
        locale_zh::traditional::EXIT_CODE
    ),
    vocabulary!(
        "ja-JP",
        locale_ja::ACTIONS,
        locale_ja::FACTS,
        locale_ja::UNITS,
        locale_ja::CLOUD,
        locale_ja::EXIT_CODE
    ),
    vocabulary!(
        "ko-KR",
        locale_ko::ACTIONS,
        locale_ko::FACTS,
        locale_ko::UNITS,
        locale_ko::CLOUD,
        locale_ko::EXIT_CODE
    ),
    vocabulary!(
        "fr-FR",
        locale_fr::ACTIONS,
        locale_fr::FACTS,
        locale_fr::UNITS,
        locale_fr::CLOUD,
        locale_fr::EXIT_CODE
    ),
    vocabulary!(
        "de-DE",
        locale_de::ACTIONS,
        locale_de::FACTS,
        locale_de::UNITS,
        locale_de::CLOUD,
        locale_de::EXIT_CODE
    ),
    vocabulary!(
        "es-ES",
        locale_es::ACTIONS,
        locale_es::FACTS,
        locale_es::UNITS,
        locale_es::CLOUD,
        locale_es::EXIT_CODE
    ),
    vocabulary!(
        "hi-IN",
        locale_hi::ACTIONS,
        locale_hi::FACTS,
        locale_hi::UNITS,
        locale_hi::CLOUD,
        locale_hi::EXIT_CODE
    ),
    vocabulary!(
        "ar-SA",
        locale_ar::ACTIONS,
        locale_ar::FACTS,
        locale_ar::UNITS,
        locale_ar::CLOUD,
        locale_ar::EXIT_CODE
    ),
    vocabulary!(
        "pt-BR",
        locale_pt::ACTIONS,
        locale_pt::FACTS,
        locale_pt::UNITS,
        locale_pt::CLOUD,
        locale_pt::EXIT_CODE
    ),
];

/// Translate the action and result facts in a composed tool headline.
/// Invocation subjects that resemble result facts are quoted at composition
/// time so their role survives storage as a plain string.
pub fn localize_tool_title(title: &str, locale: &str) -> String {
    let mut parts = title.split(SEGMENT_SEPARATOR).map(str::trim);
    let first = parts.next().unwrap_or_default();
    let vocabulary = vocabulary_for(locale);
    let mut result = vocabulary
        .and_then(|vocabulary| localize_action(vocabulary, first))
        .or_else(|| vocabulary.and_then(|vocabulary| localize_fact(vocabulary, first)))
        .unwrap_or_else(|| first.to_owned());
    for part in parts {
        result.push_str(SEGMENT_SEPARATOR);
        if let Some(subject) = quoted_subject(part) {
            result.push_str(subject);
        } else if let Some(translated) =
            vocabulary.and_then(|vocabulary| localize_fact(vocabulary, part))
        {
            result.push_str(&translated);
        } else {
            result.push_str(part);
        }
    }
    result
}

pub(crate) fn protect_subject(subject: &str, action: &str, compound_action: bool) -> String {
    subject
        .split(SEGMENT_SEPARATOR)
        .enumerate()
        .map(|(index, part)| {
            let compound = compound_action && index == 0;
            let collides_with_action =
                compound && ACTION_KEYS.contains(&format!("{action} {part}").as_str());
            if (!compound && is_semantic_fact(part))
                || quoted_subject(part).is_some()
                || collides_with_action
            {
                format!("“{part}”")
            } else {
                part.to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join(SEGMENT_SEPARATOR)
}

fn quoted_subject(part: &str) -> Option<&str> {
    part.strip_prefix('“')?.strip_suffix('”')
}

pub(crate) fn is_semantic_fact(part: &str) -> bool {
    FACT_KEYS.contains(&part)
        || exit_number(part).is_some()
        || UNIT_KEYS.iter().any(|unit| {
            count_for_unit(part, unit).is_some()
                || count_for_unit(part, crate::singular_count_unit(unit.trim_start())).is_some()
        })
}

fn vocabulary_for(locale: &str) -> Option<&'static Vocabulary> {
    let normalized = locale.trim().replace('_', "-").to_ascii_lowercase();
    let language = normalized.split('-').next().unwrap_or_default();
    let canonical = match language {
        "zh" if is_traditional(&normalized) => "zh-TW",
        "zh" => "zh-CN",
        "ja" => "ja-JP",
        "ko" => "ko-KR",
        "fr" => "fr-FR",
        "de" => "de-DE",
        "es" => "es-ES",
        "hi" => "hi-IN",
        "ar" => "ar-SA",
        "pt" => "pt-BR",
        _ => return None,
    };
    LOCALES
        .iter()
        .find_map(|(tag, vocabulary)| (*tag == canonical).then_some(vocabulary))
}

/// Region and script decide between the two Chinese vocabularies; a bare `zh`
/// follows the repository default of simplified Chinese.
fn is_traditional(normalized: &str) -> bool {
    normalized.contains("hant")
        || normalized.contains("tw")
        || normalized.contains("hk")
        || normalized.contains("mo")
}

fn localize_action(vocabulary: &Vocabulary, part: &str) -> Option<String> {
    if let Some(action) = lookup(vocabulary.actions, part) {
        return Some(action.to_owned());
    }
    if let Some(cloud) = crate::provider_tools::CLOUD_TOOLS
        .iter()
        .find(|tool| tool.title == part)
        && let Some((action, _)) = cloud.title.rsplit_once(" in ")
    {
        let action = lookup(vocabulary.actions, action)?;
        return Some(
            vocabulary
                .cloud
                .replace("{action}", action)
                .replace("{provider}", cloud.provider_label),
        );
    }
    vocabulary
        .actions
        .iter()
        .filter(|(action, _)| crate::action_is_noun_phrase_with_subject(action))
        .filter_map(|(action, localized)| {
            let subject = part.strip_prefix(action)?.strip_prefix(' ')?;
            Some((
                action.len(),
                localized,
                quoted_subject(subject).unwrap_or(subject),
            ))
        })
        .max_by_key(|(length, _, _)| *length)
        .map(|(_, localized, subject)| format!("{localized} {subject}"))
}

fn localize_fact(vocabulary: &Vocabulary, segment: &str) -> Option<String> {
    lookup(vocabulary.facts, segment)
        .map(str::to_owned)
        .or_else(|| exit_number(segment).map(|code| vocabulary.exit_code.replace("{code}", code)))
        .or_else(|| counted_unit(vocabulary, segment))
}

fn lookup(pairs: &'static [(&'static str, &'static str)], key: &str) -> Option<&'static str> {
    pairs
        .iter()
        .find_map(|(english, localized)| (*english == key).then_some(*localized))
}

fn exit_number(segment: &str) -> Option<&str> {
    let number = segment.strip_prefix("exit ")?.trim();
    number.parse::<i64>().ok()?;
    Some(number)
}

fn count_for_unit<'a>(segment: &'a str, unit: &str) -> Option<&'a str> {
    let (count, separator) = segment.strip_suffix(unit.trim_start())?.rsplit_once(' ')?;
    (separator.is_empty() && is_count(count)).then_some(count)
}

fn counted_unit(vocabulary: &Vocabulary, segment: &str) -> Option<String> {
    for (unit, singular, plural) in vocabulary.units {
        let one = crate::singular_count_unit(unit.trim_start());
        if let Some(count) = count_for_unit(segment, one)
            && count.rsplit('/').next() == Some("1")
        {
            return Some(format!("{count}{singular}"));
        }
        if let Some(count) = count_for_unit(segment, unit) {
            return Some(format!("{count}{plural}"));
        }
    }
    None
}

/// Whether a fragment is a plain count: digits with `/`, `.`, `%`, `–` or a
/// trailing `+`.
fn is_count(fragment: &str) -> bool {
    let fragment = fragment.trim();
    if fragment.is_empty() {
        return false;
    }
    let mut digits = 0usize;
    for character in fragment.chars() {
        match character {
            '0'..='9' => digits += 1,
            '/' | '.' | '%' | '-' | '+' | '\u{2013}' | '~' => {}
            _ => return false,
        }
    }
    digits > 0
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use agena_domain::{RawOutput, ToolInvocation};
    use serde_json::json;

    use super::*;
    use crate::{completed_tool_title, initial_tool_title, provider_tools::CLOUD_TOOLS};

    #[test]
    fn every_locale_has_the_same_keys_and_localizes_each_registered_cloud_action() {
        let actions: BTreeSet<_> = ACTION_KEYS.iter().copied().collect();
        let facts: BTreeSet<_> = FACT_KEYS.iter().copied().collect();
        let units: BTreeSet<_> = UNIT_KEYS.iter().copied().collect();
        assert_eq!(CLOUD_TOOLS.len(), 71);
        assert_eq!(LOCALES.len(), 10);
        for (tag, locale) in LOCALES {
            assert_eq!(
                locale
                    .actions
                    .iter()
                    .map(|(key, _)| *key)
                    .collect::<BTreeSet<_>>(),
                actions,
                "{tag}"
            );
            assert_eq!(
                locale
                    .facts
                    .iter()
                    .map(|(key, _)| *key)
                    .collect::<BTreeSet<_>>(),
                facts,
                "{tag}"
            );
            assert_eq!(
                locale
                    .units
                    .iter()
                    .map(|(key, _, _)| *key)
                    .collect::<BTreeSet<_>>(),
                units,
                "{tag}"
            );
            assert_eq!(locale.actions.len(), actions.len(), "{tag}");
            assert_eq!(locale.facts.len(), facts.len(), "{tag}");
            assert_eq!(locale.units.len(), units.len(), "{tag}");
            for tool in CLOUD_TOOLS {
                let title = initial_tool_title(&ToolInvocation::new(tool.name, Default::default()));
                let localized = localize_tool_title(&title, tag);
                assert_ne!(localized, title, "{tag}: {}", tool.name);
                assert!(
                    localized.contains(tool.provider_label),
                    "{tag}: {localized}"
                );
            }
            for (unit, singular, plural) in locale.units {
                let english_singular = crate::singular_count_unit(unit.trim_start());
                let singular_title = format!("1 {english_singular}");
                let singular_translation = lookup(locale.facts, &singular_title)
                    .map_or_else(|| format!("1{singular}"), str::to_owned);
                assert_eq!(
                    localize_tool_title(&singular_title, tag),
                    singular_translation
                );
                assert_eq!(
                    localize_tool_title(&format!("2{unit}"), tag),
                    format!("2{plural}")
                );
            }
        }
    }

    #[test]
    fn invocation_subjects_keep_their_spelling_even_when_they_look_like_facts() {
        let call = ToolInvocation::new(
            "fs.grep",
            json!({"pattern":"failed · 1 match · List tools"})
                .try_into()
                .unwrap(),
        );
        let raw = RawOutput {
            payload: Some(json!({"matches":2})),
            ..Default::default()
        };
        let title = completed_tool_title(&call, &raw);
        assert_eq!(
            localize_tool_title(&title, "zh-CN"),
            "搜索文件 · failed · 1 match · List tools · 2处匹配"
        );
        let call = ToolInvocation::new("fs.grep", json!({"pattern":"failed"}).try_into().unwrap());
        assert_eq!(
            localize_tool_title(&initial_tool_title(&call), "zh-CN"),
            "搜索文件 · failed"
        );
        let call = ToolInvocation::new("fs.read", json!({"path":"files"}).try_into().unwrap());
        assert_eq!(
            localize_tool_title(&initial_tool_title(&call), "zh-CN"),
            "读取 files"
        );
        assert_eq!(
            localize_tool_title("List MCP connections · outcome unknown", "zh-CN"),
            "列出 MCP 连接 · 结果未知"
        );
        assert_eq!(
            localize_tool_title("Wait for process · exit -9", "zh-CN"),
            "等待进程 · 退出码 -9"
        );
    }
}
