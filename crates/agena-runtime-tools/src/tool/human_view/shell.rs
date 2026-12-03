use agena_domain::{CommandOutputStream, ContentFormat, ContentRef, ViewBlock};
use serde::Deserialize;
use serde_json::{Map, Value};

use super::BuiltinHumanRenderer;

impl BuiltinHumanRenderer {
    fn process_table(object: &Map<String, Value>) -> Option<ViewBlock> {
        Self::scalar_table(
            "processes",
            "Processes",
            Self::object_array(object, "processes")?,
            &[
                ("process_id", "ID"),
                ("status", "Status"),
                ("command", "Command"),
                ("exit_code", "Exit"),
                ("buffered_lines", "Buffered"),
                ("dropped_lines", "Dropped"),
            ],
        )
    }

    fn event_text(object: &Map<String, Value>, stream: &str) -> String {
        let Some(events) = Self::object_array(object, "events") else {
            return String::new();
        };
        let mut head = Vec::new();
        let mut tail = std::collections::VecDeque::new();
        let mut omitted = false;
        for line in events
            .iter()
            .filter(|event| event["stream"] == stream)
            .filter_map(|event| event["line"].as_str())
        {
            if head.len() < Self::GENERIC_MAX_ROWS / 2 {
                head.push(Self::bounded_generic_text(line));
            } else {
                if tail.len() == Self::GENERIC_MAX_ROWS / 2 {
                    tail.pop_front();
                    omitted = true;
                }
                tail.push_back(line);
            }
        }
        if omitted {
            head.push("… [events omitted] …".to_owned());
        }
        head.extend(tail.into_iter().map(Self::bounded_generic_text));
        Self::bounded_human_text(&head.join("\n"))
    }

    pub(super) fn shell_blocks(
        key: &str,
        object: &Map<String, Value>,
        plain_text: &str,
        command: Option<&str>,
        cwd: Option<&str>,
    ) -> Vec<ViewBlock> {
        if ![
            "action",
            "output",
            "output_resource",
            "terminal",
            "status",
            "exit_code",
            "processes",
        ]
        .iter()
        .any(|field| object.contains_key(*field))
        {
            return Vec::new();
        }
        let action = object
            .get("action")
            .and_then(Value::as_str)
            .unwrap_or_else(|| key.split_once('.').map_or("exec", |(_, action)| action));
        let resource = object
            .get("output_resource")
            .and_then(|value| ContentRef::deserialize(value).ok());
        let terminal = object.get("terminal").filter(|value| value.is_object());
        let exit_code = object.get("exit_code").and_then(|value| {
            value
                .as_i64()
                .and_then(|number| i32::try_from(number).ok())
                .or_else(|| value.as_str()?.parse().ok())
        });
        let output = object
            .get("output")
            .and_then(Value::as_str)
            .filter(|text| !text.is_empty());
        let mut blocks = Vec::new();
        if let Some(resource) = resource {
            blocks.push(ViewBlock::Content {
                id: "output".into(),
                resource,
                format: ContentFormat::Plain,
            });
        } else if let Some(screen) = terminal {
            if let Some(text) = screen["text"].as_str().filter(|text| !text.is_empty()) {
                blocks.push(ViewBlock::log(
                    "terminal-screen",
                    CommandOutputStream::Stdout,
                    Self::bounded_human_text(text),
                ));
            }
        } else if matches!(action, "run" | "exec" | "spawn" | "watch") {
            let stdout = output
                .or_else(|| (!plain_text.is_empty()).then_some(plain_text))
                .map_or_else(
                    || Self::event_text(object, "stdout"),
                    Self::bounded_human_text,
                );
            blocks.push(ViewBlock::Command {
                id: Some("command".into()),
                command: command
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("shell {action}")),
                cwd: cwd.map(str::to_owned),
                exit_code,
                stdout,
                stderr: Self::event_text(object, "stderr"),
            });
        } else {
            let interactive = matches!(
                action,
                "open" | "read" | "wait" | "write" | "resize" | "signal"
            );
            if !interactive || object.get("background").and_then(Value::as_bool) == Some(true) {
                for (id, stream) in [
                    ("stdout", CommandOutputStream::Stdout),
                    ("stderr", CommandOutputStream::Stderr),
                ] {
                    let text = Self::event_text(object, id);
                    if !text.is_empty() {
                        blocks.push(ViewBlock::log(id, stream, text));
                    }
                }
            }
            if let Some(output) = output
                && (interactive
                    || !blocks
                        .iter()
                        .any(|block| block.block_id() == Some("stdout")))
            {
                let (id, text) = if interactive {
                    (
                        "terminal-output",
                        crate::tool::terminal_tool::display_output(output),
                    )
                } else {
                    ("stdout", output.to_owned())
                };
                blocks.push(ViewBlock::log(
                    id,
                    CommandOutputStream::Stdout,
                    Self::bounded_human_text(&text),
                ));
            }
        }

        let mut fields = vec![("Action", action.to_owned())];
        if let Some(exit_code) = exit_code
            && !blocks
                .iter()
                .any(|block| matches!(block, ViewBlock::Command { .. }))
        {
            fields.push(("Exit code", exit_code.to_string()));
        }
        if terminal.is_some_and(|terminal| terminal["truncated"] == true) {
            fields.push(("Terminal screen", "truncated".to_owned()));
        }
        for (key, label) in [
            ("completion_reason", "Completion"),
            ("shell", "Shell"),
            ("status", "Status"),
            ("process_id", "Process"),
            ("description", "Description"),
        ] {
            fields.push((label, Self::object_text(object, key)));
        }
        for (key, label) in [
            ("dropped_bytes", "Dropped bytes"),
            ("dropped_lines", "Dropped lines"),
        ] {
            let count = Self::object_count(object, key);
            if count > 0 {
                fields.push((label, count.to_string()));
            }
        }
        if object.get("ready").and_then(Value::as_bool) == Some(true) {
            fields.push(("Service", "ready; process may continue running".into()));
        }
        if object.get("background").and_then(Value::as_bool) == Some(true) {
            fields.push(("Background", "yes".into()));
        }
        if object.get("has_more").and_then(Value::as_bool) == Some(true) {
            fields.push(("Events", "more available".into()));
        }
        let offset = Self::object_count(object, "next_event_offset");
        if offset != 0 {
            fields.push((
                "Continue event bytes",
                format!(
                    "since_seq={}, event_offset={offset}",
                    Self::object_count(object, "last_seq")
                ),
            ));
        }
        if let Some(metadata) = object.get("metadata") {
            for (label, flag, count) in [
                (
                    "Stdout capture",
                    "stdout_capture_truncated",
                    "stdout_observed_bytes",
                ),
                (
                    "Stderr capture",
                    "stderr_capture_truncated",
                    "stderr_observed_bytes",
                ),
            ] {
                if metadata[flag] == true || metadata[flag] == "true" {
                    let description = metadata[count].as_str().map_or_else(
                        || "truncated".to_owned(),
                        |count| format!("truncated · {count} bytes observed"),
                    );
                    fields.push((label, description));
                }
            }
        }
        blocks.push(Self::details_block("process-meta", "Process", &fields));
        if let Some(table) = Self::process_table(object) {
            blocks.push(table);
        } else if action == "list" {
            blocks.push(Self::markdown_block("processes", "No active processes."));
        } else if action == "logs"
            && !blocks
                .iter()
                .any(|block| matches!(block, ViewBlock::Log { .. }))
        {
            blocks.push(Self::markdown_block(
                "processes",
                "No process events returned.",
            ));
        }
        blocks
    }

    pub(super) fn monitor_blocks(
        key: &str,
        object: &Map<String, Value>,
        plain_text: &str,
    ) -> Vec<ViewBlock> {
        let mut blocks = Vec::new();
        let output = object
            .get("output")
            .and_then(Value::as_str)
            .unwrap_or(plain_text);
        if !output.trim().is_empty() {
            blocks.push(ViewBlock::log(
                "monitor-output",
                CommandOutputStream::Stdout,
                Self::bounded_human_text(output),
            ));
        }
        if let Some(block) = Self::details_block_if_nonempty(
            "monitor-meta",
            "Monitor",
            &[
                (
                    "Action",
                    object
                        .get("action")
                        .and_then(Value::as_str)
                        .or_else(|| key.split_once('.').map(|(_, action)| action))
                        .unwrap_or_default()
                        .to_owned(),
                ),
                ("Monitor", Self::object_text(object, "monitor_id")),
                ("Status", Self::object_text(object, "status")),
                ("Completion", Self::object_text(object, "completion_reason")),
                ("Exit", Self::object_text(object, "exit_code")),
            ],
        ) {
            blocks.push(block);
        }
        blocks.extend(Self::process_table(object));
        blocks
    }
}
