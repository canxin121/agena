use serde_json::{Value, json};

use super::prompt_cache::PromptCacheControl;

const CACHE_SLOTS: usize = 4;
const CACHE_LOOKBACK: usize = 20;
const STABLE_ANCHOR_STRIDE: usize = 16;

pub(crate) fn apply_cache_breakpoints(body: &mut Value) -> bool {
    let mut remaining = CACHE_SLOTS;
    let automatic = keep_breakpoint(body, true, &mut remaining);
    let last_tool = body
        .get_mut("tools")
        .and_then(|tools| clean_blocks(tools, &mut remaining, Value::is_object));
    let last_system = body
        .get_mut("system")
        .and_then(|system| clean_blocks(system, &mut remaining, eligible_block));

    let mut positions = Vec::new();
    let mut position = 0usize;
    if let Some(messages) = body["messages"].as_array_mut() {
        for (message, value) in messages.iter_mut().enumerate() {
            let user = value["role"] == "user";
            let Some(blocks) = value["content"].as_array_mut() else {
                continue;
            };
            let mut previous = None;
            for (block, value) in blocks.iter_mut().enumerate() {
                let kind = match value["type"].as_str() {
                    Some("tool_use") => Some("tool_use"),
                    Some("tool_result") => Some("tool_result"),
                    _ => None,
                };
                // Anthropic counts a run of parallel calls or results as one
                // position in the cache lookback.
                if kind.is_none() || kind != previous {
                    position += 1;
                }
                previous = kind;
                let eligible = eligible_block(value);
                keep_breakpoint(value, eligible, &mut remaining);
                if eligible {
                    positions.push(CachePosition {
                        message,
                        block,
                        position,
                        user: user && kind != Some("tool_result"),
                    });
                }
            }
        }
    }

    let control = match inherited_cache_ttl(body) {
        Some(ttl) => json!(PromptCacheControl::ephemeral_with_ttl(ttl)),
        None => json!(PromptCacheControl::ephemeral()),
    };
    if let Some(index) = last_tool {
        add_breakpoint(&mut body["tools"][index], &control, &mut remaining);
    }
    if let Some(index) = last_system {
        add_breakpoint(&mut body["system"][index], &control, &mut remaining);
    }
    if let Some(tail) = positions.last() {
        // A user prefix stays put across tool follow-ups. For longer suffixes,
        // keep an earlier eligible position in the advancing tail's window.
        let start = tail.position.saturating_sub(CACHE_LOOKBACK - 1);
        let window = positions
            .iter()
            .rev()
            .skip(1)
            .take_while(|point| point.position >= start);
        let stable = window
            .clone()
            .find(|point| point.user)
            .or_else(|| {
                window.clone().find(|point| {
                    point.position < tail.position && point.position % STABLE_ANCHOR_STRIDE == 0
                })
            })
            .or_else(|| window.last());
        if let Some(stable) = stable {
            add_breakpoint(
                &mut body["messages"][stable.message]["content"][stable.block],
                &control,
                &mut remaining,
            );
        }
        if !automatic {
            add_breakpoint(
                &mut body["messages"][tail.message]["content"][tail.block],
                &control,
                &mut remaining,
            );
        }
    }
    has_one_hour_cache_control(body)
}

fn has_one_hour_cache_control(body: &Value) -> bool {
    let is_one_hour = |value: &Value| {
        value
            .get("cache_control")
            .and_then(|control| control.get("ttl"))
            .and_then(Value::as_str)
            == Some("1h")
    };
    if is_one_hour(body) {
        return true;
    }
    for key in ["tools", "system"] {
        if let Some(items) = body.get(key).and_then(Value::as_array)
            && items.iter().any(is_one_hour)
        {
            return true;
        }
    }
    body.get("messages")
        .and_then(Value::as_array)
        .is_some_and(|messages| {
            messages.iter().any(|message| {
                message
                    .get("content")
                    .and_then(Value::as_array)
                    .is_some_and(|blocks| blocks.iter().any(is_one_hour))
            })
        })
}

struct CachePosition {
    message: usize,
    block: usize,
    position: usize,
    user: bool,
}

fn clean_blocks(
    blocks: &mut Value,
    remaining: &mut usize,
    eligible: impl Fn(&Value) -> bool,
) -> Option<usize> {
    let mut last = None;
    if let Some(blocks) = blocks.as_array_mut() {
        for (index, block) in blocks.iter_mut().enumerate() {
            let eligible = eligible(block);
            keep_breakpoint(block, eligible, remaining);
            if eligible {
                last = Some(index);
            }
        }
    }
    last
}

fn eligible_block(block: &Value) -> bool {
    match block["type"].as_str() {
        Some("text") => has_content(&block["text"]),
        Some("compaction") => {
            has_content(&block["content"]) || has_content(&block["encrypted_content"])
        }
        Some(
            "image"
            | "document"
            | "tool_use"
            | "tool_result"
            | "server_tool_use"
            | "web_search_tool_result",
        ) => true,
        _ => false,
    }
}

fn has_content(value: &Value) -> bool {
    value.as_str().is_some_and(|text| !text.trim().is_empty())
}

fn keep_breakpoint(block: &mut Value, eligible: bool, remaining: &mut usize) -> bool {
    let Some(object) = block.as_object_mut() else {
        return false;
    };
    if let Some(control) = object.get("cache_control") {
        if eligible && *remaining > 0 && control["type"] == "ephemeral" {
            *remaining -= 1;
            return true;
        }
        object.remove("cache_control");
    }
    false
}

fn inherited_cache_ttl(body: &Value) -> Option<String> {
    let extract = |value: &Value| -> Option<String> {
        value
            .get("cache_control")
            .filter(|cc| cc["type"] == "ephemeral")
            .and_then(|cc| cc.get("ttl"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|ttl| !ttl.is_empty())
            .map(ToOwned::to_owned)
    };
    if let Some(ttl) = extract(body) {
        return Some(ttl);
    }
    for key in ["tools", "system"] {
        if let Some(items) = body.get(key).and_then(Value::as_array)
            && let Some(ttl) = items.iter().find_map(extract)
        {
            return Some(ttl);
        }
    }
    None
}

fn add_breakpoint(block: &mut Value, control: &Value, remaining: &mut usize) {
    if *remaining > 0 && block.get("cache_control").is_none() {
        block["cache_control"] = control.clone();
        *remaining -= 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stable_breakpoint_stays_pinned_across_long_tool_loop() {
        let mut messages = vec![json!({
            "role": "user",
            "content": [{"type": "text", "text": "Start task"}]
        })];
        let mut stable_anchors = Vec::new();

        for round in 1..=25 {
            let call_id = format!("call_{round}");
            messages.push(json!({
                "role": "assistant",
                "content": [{
                    "type": "tool_use",
                    "id": call_id,
                    "name": "read_file",
                    "input": {"path": format!("file_{round}.rs")}
                }]
            }));
            messages.push(json!({
                "role": "user",
                "content": [{
                    "type": "tool_result",
                    "tool_use_id": call_id,
                    "content": "ok"
                }]
            }));

            let mut body = json!({
                "tools": [{"name": "read_file"}],
                "system": [{"type": "text", "text": "System prompt"}],
                "messages": messages.clone(),
            });
            apply_cache_breakpoints(&mut body);

            let marked: Vec<(usize, usize)> = body["messages"]
                .as_array()
                .unwrap()
                .iter()
                .enumerate()
                .flat_map(|(msg_idx, msg)| {
                    msg["content"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .enumerate()
                        .filter_map(move |(blk_idx, block)| {
                            block.get("cache_control").map(|_| (msg_idx, blk_idx))
                        })
                })
                .collect();

            // Slot 1 is on tools, slot 2 on system, slots 3 & 4 on messages (stable + tail).
            assert_eq!(marked.len(), 2, "round {round} should mark stable + tail");
            assert_eq!(
                marked[1],
                (messages.len() - 1, 0),
                "round {round} tail should be the latest tool_result"
            );
            stable_anchors.push((round, marked[0]));
        }

        // Rounds 1..=9: user message at position 1 is still inside CACHE_LOOKBACK (20).
        for &(round, anchor) in &stable_anchors[0..9] {
            assert_eq!(
                anchor,
                (0, 0),
                "round {round} should keep user anchor at (0, 0)"
            );
        }

        // Rounds 10..=15 (tail positions 21..=31): pinned at position 16 (message index 15).
        for &(round, anchor) in &stable_anchors[9..15] {
            assert_eq!(
                anchor,
                (15, 0),
                "round {round} should stay pinned at stride position 16 (msg 15)"
            );
        }

        // Rounds 16..=23 (tail positions 33..=47): pinned at position 32 (message index 31).
        for &(round, anchor) in &stable_anchors[15..23] {
            assert_eq!(
                anchor,
                (31, 0),
                "round {round} should stay pinned at stride position 32 (msg 31)"
            );
        }

        // Rounds 24..=25 (tail positions 49..=51): pinned at position 48 (message index 47).
        for &(round, anchor) in &stable_anchors[23..25] {
            assert_eq!(
                anchor,
                (47, 0),
                "round {round} should stay pinned at stride position 48 (msg 47)"
            );
        }
    }

    #[test]
    fn explicit_1h_ttl_propagates_to_generated_breakpoints() {
        let mut body = json!({
            "cache_control": {"type": "ephemeral", "ttl": "1h"},
            "tools": [{"name": "read_file"}],
            "system": [{"type": "text", "text": "System prompt"}],
            "messages": [
                {"role": "user", "content": [{"type": "text", "text": "Hello"}]},
                {"role": "assistant", "content": [{"type": "text", "text": "Hi"}]},
                {"role": "user", "content": [{"type": "text", "text": "Next"}]}
            ]
        });
        apply_cache_breakpoints(&mut body);
        assert_eq!(
            body["tools"][0]["cache_control"],
            json!({"type": "ephemeral", "ttl": "1h"})
        );
        assert_eq!(
            body["system"][0]["cache_control"],
            json!({"type": "ephemeral", "ttl": "1h"})
        );
        assert_eq!(
            body["messages"][0]["content"][0]["cache_control"],
            json!({"type": "ephemeral", "ttl": "1h"})
        );
    }
}
