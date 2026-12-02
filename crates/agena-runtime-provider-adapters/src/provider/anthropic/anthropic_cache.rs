use serde_json::{Value, json};

use super::prompt_cache::PromptCacheControl;

const CACHE_SLOTS: usize = 4;
const CACHE_LOOKBACK: usize = 20;

pub(super) fn apply_cache_breakpoints(body: &mut Value) {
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

    let control = json!(PromptCacheControl::ephemeral());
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

fn add_breakpoint(block: &mut Value, control: &Value, remaining: &mut usize) {
    if *remaining > 0 && block.get("cache_control").is_none() {
        block["cache_control"] = control.clone();
        *remaining -= 1;
    }
}
