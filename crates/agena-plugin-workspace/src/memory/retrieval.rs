//! Request-local query planning and bounded context assembly primitives.
//!
//! A query is a hint for finding evidence, never a new statement of fact. Only
//! visible text participates: attachments, reasoning and tool payloads remain
//! opaque and are preserved by the caller's original message projection.

use std::sync::LazyLock;

use agena_domain::text::{MarkerPlacement, truncate_head_tail_scalars, truncate_scalars_prefix};
use agena_memory_index::MemoryExcerptAnchor;
use agena_plugin_host::{ChatMessage, ChatMessagesTransformInput};

const MAX_QUERY_CHARS: usize = 2048;
const MAX_HISTORY_PART_CHARS: usize = 512;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct RetrievalQuery {
    pub text: String,
    pub used_history: bool,
}

fn text_parts(message: &ChatMessage) -> impl DoubleEndedIterator<Item = &str> {
    message.content.as_str().into_iter().chain(
        message
            .content
            .as_array()
            .into_iter()
            .flatten()
            .filter(|part| part.get("type").and_then(serde_json::Value::as_str) == Some("text"))
            .filter_map(|part| part.get("text").and_then(serde_json::Value::as_str)),
    )
}

fn visible_text(message: &ChatMessage, limit: usize) -> String {
    if let Some(text) = message.content.as_str() {
        return bounded_query_text(text.trim(), limit);
    }
    let chars = || text_parts(message).flat_map(|part| part.chars().chain(std::iter::once('\n')));
    let prefix = chars().take(limit + 2).collect::<String>();
    if prefix.trim_end().chars().count() <= limit && prefix.chars().count() <= limit + 1 {
        return prefix.trim().to_owned();
    }
    if limit < 6 {
        return truncate_chars(prefix.trim(), limit);
    }
    let (head, tail) = ((limit - 3) / 3, limit - 3 - (limit - 3) / 3);
    let head = truncate_scalars_prefix(prefix.trim_start(), head).text;
    let tail = chars().rev().skip(1).take(tail).collect::<Vec<_>>();
    let mut text = format!("{head}\n…\n");
    text.extend(tail.into_iter().rev());
    text
}

pub(super) fn plan_query(
    input: &ChatMessagesTransformInput,
    context_threshold: usize,
) -> Option<RetrievalQuery> {
    let latest = input
        .messages
        .iter()
        .rposition(|message| message.role == "user")?;
    let message = &input.messages[latest];
    if text_parts(message).any(skips_memory) {
        return None;
    }
    let mut query = visible_text(message, MAX_QUERY_CHARS);
    let needs_context =
        query.chars().take(context_threshold).count() < context_threshold || is_followup(&query);
    let mut remaining = MAX_QUERY_CHARS - query.chars().count();
    let mut used_history = false;
    if needs_context && remaining > 0 {
        let mut users = 0;
        let mut assistants = 0;
        for message in input.messages[..latest].iter().rev() {
            let relevant = matches!(message.role.as_str(), "user" if users < 2)
                || matches!(message.role.as_str(), "assistant" if assistants < 1);
            if relevant {
                let separator = usize::from(!query.is_empty());
                let budget = remaining
                    .saturating_sub(separator)
                    .min(MAX_HISTORY_PART_CHARS);
                if budget == 0 {
                    break;
                }
                let prior = visible_text(message, budget);
                if !prior.is_empty() && !text_parts(message).any(skips_memory) {
                    if message.role == "user" {
                        users += 1;
                    } else {
                        assistants += 1;
                    }
                    if separator != 0 {
                        query.push('\n');
                    }
                    query.push_str(&prior);
                    remaining -= prior.chars().count() + separator;
                    used_history = true;
                }
            }
            if users == 2 && assistants == 1 {
                break;
            }
        }
    }
    Some(RetrievalQuery {
        text: query,
        used_history,
    })
}

fn bounded_query_text(text: &str, limit: usize) -> String {
    if limit < 6 {
        return truncate_chars(text, limit);
    }
    truncate_head_tail_scalars(text, limit, 1, 3, "\n…\n", MarkerPlacement::InsideBudget).text
}

fn is_followup(text: &str) -> bool {
    if truncate_scalars_prefix(text, 96).truncated {
        return false;
    }
    let lowered = text.to_ascii_lowercase();
    [
        "继续",
        "接着",
        "上次",
        "刚才",
        "之前那个",
        "按那个",
        "那就",
        "这个方案",
        "continue",
        "resume",
        "go on",
        "what about that",
        "as before",
        "same as",
    ]
    .iter()
    .any(|prefix| lowered.starts_with(prefix))
}

fn skips_memory(text: &str) -> bool {
    // A user's opt-out applies even when it is in text omitted from the query.
    static OPT_OUT: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::RegexBuilder::new(concat!(
            "ignore memory|don't use memory|do not use memory|not use memory|without memory|",
            "不要用记忆|不要使用记忆|不使用记忆|不用记忆|不要读取记忆|不要调用记忆|",
            "忽略记忆|不要参考历史记忆"
        ))
        .case_insensitive(true)
        .build()
        .expect("valid memory opt-out patterns")
    });
    OPT_OUT.is_match(text)
}

pub(super) fn truncate_chars(text: &str, limit: usize) -> String {
    truncate_scalars_prefix(text, limit).text.to_owned()
}

/// A model-independent estimate: ASCII word runs use four bytes per token;
/// punctuation and non-ASCII text are budgeted conservatively. Callers also
/// enforce a byte cap, so high-entropy strings cannot grow an unbounded prompt.
fn consume_budget(
    chars: impl Iterator<Item = char>,
    max_tokens: usize,
    max_bytes: usize,
) -> (usize, usize) {
    let mut tokens = 0;
    let mut bytes = 0;
    let mut ascii_run = 0usize;
    for ch in chars {
        let width = ch.len_utf8();
        let cost = if ch.is_ascii_alphanumeric() {
            let cost = usize::from(ascii_run.is_multiple_of(4));
            ascii_run += 1;
            cost
        } else {
            ascii_run = 0;
            if ch.is_ascii_whitespace() {
                0
            } else {
                width.min(3)
            }
        };
        if cost > max_tokens - tokens || width > max_bytes - bytes {
            break;
        }
        tokens += cost;
        bytes += width;
    }
    (bytes, tokens)
}

pub(super) fn estimated_tokens(text: &str) -> usize {
    consume_budget(text.chars(), usize::MAX, usize::MAX).1
}

/// Return a UTF-8-safe prefix fitting both the estimated token and byte budgets.
pub(super) fn fit_to_budget(text: &str, tokens: usize) -> String {
    let (bytes, _) = consume_budget(text.chars(), tokens, tokens.saturating_mul(4));
    text[..bytes].to_owned()
}

pub(super) fn fit_evidence(
    text: &str,
    anchor: Option<MemoryExcerptAnchor>,
    tokens: usize,
    bytes: usize,
) -> &str {
    let bytes = bytes.min(tokens.saturating_mul(4));
    let Some(anchor) = anchor
        .filter(|anchor| anchor.start < anchor.end && text.get(anchor.start..anchor.end).is_some())
    else {
        return &text[..consume_budget(text.chars(), tokens, bytes).0];
    };
    let evidence = &text[anchor.start..anchor.end];
    let (matched, match_tokens) = consume_budget(evidence.chars(), tokens, bytes);
    if matched != evidence.len() {
        return &evidence[..matched];
    }
    let (before, before_tokens) = consume_budget(
        text[..anchor.start].chars().rev(),
        (tokens / 4).min(tokens - match_tokens),
        (bytes / 4).min(bytes - matched),
    );
    let (after, _) = consume_budget(
        text[anchor.end..].chars(),
        tokens - match_tokens - before_tokens,
        bytes - matched - before,
    );
    &text[anchor.start - before..anchor.end + after]
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn input(messages: Vec<ChatMessage>) -> ChatMessagesTransformInput {
        ChatMessagesTransformInput {
            session_id: 42,
            workspace_root: None,
            messages,
        }
    }

    #[test]
    fn multipart_text_is_recalled_without_attachment_or_reasoning_payloads() {
        let message = ChatMessage {
            role: "user".into(),
            content: json!([
                {"type":"text","text":"我们之前数据库"},
                {"type":"attachment","attachment":{"data":"PRIVATE_BASE64","text":"not query text"}},
                {"type":"reasoning","text":"private reasoning"},
                {"type":"text","text":"选型是什么"}
            ]),
            provider_state: Some(json!({"opaque":"preserve"})),
        };
        let original = message.clone();
        let query = plan_query(&input(vec![message.clone()]), 8).unwrap();
        assert_eq!(query.text, "我们之前数据库\n选型是什么");
        assert_eq!(message.content, original.content);
        assert_eq!(message.provider_state, original.provider_state);
    }

    #[test]
    fn continuation_reuses_recent_task_context_and_short_specific_queries_still_search() {
        let query = plan_query(
            &input(vec![
                ChatMessage::system("system memory must not enter query"),
                ChatMessage::user("修复 PostgreSQL 的连接池"),
                ChatMessage::assistant("下一步检查 pool.rs 中的 idle_timeout"),
                ChatMessage::user("继续"),
            ]),
            8,
        )
        .unwrap();
        assert!(query.used_history);
        assert!(query.text.starts_with("继续"));
        assert!(query.text.contains("PostgreSQL"));
        assert!(query.text.contains("pool.rs"));
        assert!(!query.text.contains("system memory"));
        assert_eq!(
            plan_query(&input(vec![ChatMessage::user("数据库")]), 8)
                .unwrap()
                .text,
            "数据库"
        );
    }

    #[test]
    fn a_new_specific_request_does_not_drag_in_unrelated_history() {
        let query = plan_query(
            &input(vec![
                ChatMessage::user("Unrelated old task"),
                ChatMessage::user("解释数据库连接池配置"),
            ]),
            8,
        )
        .unwrap();
        assert!(!query.used_history);
        assert_eq!(query.text, "解释数据库连接池配置");
    }

    #[test]
    fn explicit_memory_opt_out_works_in_chinese_english_and_multipart() {
        for text in [
            "这次不要使用记忆，重新分析",
            "Do not use memory for this task",
        ] {
            assert!(plan_query(&input(vec![ChatMessage::user(text)]), 8).is_none());
        }
        let message = ChatMessage {
            role: "user".into(),
            content: json!([
                {"type":"text","text":"忽略记忆"}, {"type":"attachment","attachment":{}}
            ]),
            provider_state: None,
        };
        assert!(plan_query(&input(vec![message]), 8).is_none());
    }

    #[test]
    fn image_only_input_keeps_core_recall_and_query_work_is_bounded() {
        let message = ChatMessage {
            role: "user".into(),
            content: json!([
                {"type":"attachment","attachment":{"data":"opaque"}}
            ]),
            provider_state: None,
        };
        assert_eq!(plan_query(&input(vec![message]), 8).unwrap().text, "");
        let long = "任务内容".repeat(10_000);
        assert_eq!(
            plan_query(&input(vec![ChatMessage::user(long)]), 8)
                .unwrap()
                .text
                .chars()
                .count(),
            MAX_QUERY_CHARS
        );
    }

    #[test]
    fn tool_only_assistant_messages_do_not_hide_task_context() {
        let tool_only = ChatMessage {
            role: "assistant".into(),
            content: json!([
                {"type":"tool_call","id":"call-1","arguments_json":"{}"}
            ]),
            provider_state: None,
        };
        let query = plan_query(
            &input(vec![
                ChatMessage::user("修复数据库连接池"),
                ChatMessage::assistant("下一步核对 pool.rs 的 acquire_timeout"),
                tool_only,
                ChatMessage::user("继续"),
            ]),
            8,
        )
        .unwrap();
        assert!(query.text.contains("acquire_timeout"));
    }

    #[test]
    fn long_pasted_logs_do_not_erase_the_question_at_the_end() {
        let message = format!(
            "报错背景开始\n{}\n请查找之前 database-decision 的决定",
            "重复日志 ".repeat(2000)
        );
        let query = plan_query(&input(vec![ChatMessage::user(message)]), 8).unwrap();
        assert!(query.text.starts_with("报错背景开始"));
        assert!(query.text.ends_with("请查找之前 database-decision 的决定"));
        assert_eq!(query.text.chars().count(), MAX_QUERY_CHARS);
    }

    #[test]
    fn full_query_budget_does_not_report_unused_history() {
        let latest = format!("{} recent-task", "界".repeat(MAX_QUERY_CHARS));
        let query = plan_query(
            &input(vec![
                ChatMessage::user("old-task"),
                ChatMessage::user(latest),
            ]),
            MAX_QUERY_CHARS * 2,
        )
        .unwrap();
        assert!(!query.used_history);
        assert!(query.text.ends_with("recent-task"));
        assert_eq!(query.text.chars().count(), MAX_QUERY_CHARS);
    }

    #[test]
    fn budget_handles_cjk_emoji_and_ascii_without_broken_utf8() {
        for text in [
            "中文记忆🙂数据库选型".repeat(100),
            "abcdef0123456789 ".repeat(100),
        ] {
            for budget in [0, 1, 2, 3, 8, 31, 128] {
                let fitted = fit_to_budget(&text, budget);
                assert!(estimated_tokens(&fitted) <= budget);
                assert!(fitted.len() <= budget * 4);
                assert!(text.starts_with(&fitted));
            }
        }
    }
}
