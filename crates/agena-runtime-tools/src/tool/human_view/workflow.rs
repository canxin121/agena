use agena_domain::{RawOutput, ViewBlock};
use agena_tool::ToolResultData;
use chrono::{DateTime, Utc};
use serde_json::{Map, Value, json};

use super::BuiltinHumanRenderer;

impl BuiltinHumanRenderer {
    fn cron_job_fields(job: &Map<String, Value>) -> [(&'static str, String); 6] {
        let mut schedule = job
            .get("expression")
            .and_then(Value::as_str)
            .or_else(|| job.get("at").and_then(Value::as_str))
            .map(Self::bounded_generic_text)
            .unwrap_or_default();
        if let Some(timezone) =
            Self::object_string(job, "timezone").filter(|_| !schedule.is_empty())
        {
            schedule.push_str(&format!(" ({})", Self::bounded_generic_text(&timezone)));
        }
        let status = if job.get("completed") == Some(&Value::Bool(true)) {
            "completed".to_owned()
        } else if job.get("paused") == Some(&Value::Bool(true)) {
            "paused".to_owned()
        } else {
            Self::object_string(job, "last_run_status").unwrap_or_else(|| "ready".into())
        };
        [
            ("ID", Self::object_text(job, "id")),
            ("Schedule", schedule),
            ("Status", status),
            (
                "Next run",
                job.get("next_fire_at")
                    .and_then(Value::as_str)
                    .map(Self::compact_timestamp)
                    .unwrap_or_default(),
            ),
            ("Task", Self::object_text(job, "prompt")),
            (
                "Issue",
                job.get("last_run_failure")
                    .filter(|value| !value.is_null())
                    .map(Self::readable_problem)
                    .unwrap_or_default(),
            ),
        ]
    }

    pub(super) fn specific_cron_blocks(key: &str, object: &Map<String, Value>) -> Vec<ViewBlock> {
        let block = match key {
            "cron.create" if object.contains_key("id") => Self::details_block(
                "cron",
                "Schedule",
                &[
                    ("ID", Self::object_text(object, "id")),
                    ("Next run", Self::object_text(object, "next_fire_at")),
                ],
            ),
            "cron.delete" if object.contains_key("removed") => Self::details_block(
                "cron",
                if object.get("removed") == Some(&Value::Bool(true)) {
                    "Schedule removed"
                } else {
                    "Schedule not found"
                },
                &[("ID", Self::object_text(object, "id"))],
            ),
            "cron.update" | "cron.pause" | "cron.resume" => {
                let job = object
                    .get("job")
                    .and_then(Value::as_object)
                    .unwrap_or(object);
                if !job.contains_key("id") {
                    return Vec::new();
                }
                let title = match key {
                    "cron.pause" => "Schedule paused",
                    "cron.resume" if job.get("completed") == Some(&Value::Bool(true)) => {
                        "Schedule already completed"
                    }
                    "cron.resume" => "Schedule resumed",
                    _ => "Schedule updated",
                };
                let mut fields = Self::cron_job_fields(job);
                // The completed resume result already explains the status in its heading.
                if title == "Schedule already completed" {
                    fields[2].1.clear();
                }
                Self::details_block("cron", title, &fields)
            }
            "cron.list" => {
                let jobs = Self::object_array(object, "jobs").map_or(&[][..], Vec::as_slice);
                Self::table_block(
                    "cron-jobs",
                    vec!["ID", "Schedule", "Status", "Next", "Task", "Issue"],
                    Self::limited_rows(jobs, |value| {
                        let fields = Self::cron_job_fields(value.as_object()?);
                        Some(
                            fields
                                .into_iter()
                                .map(|(_, value)| Value::String(value))
                                .collect(),
                        )
                    }),
                )
                .unwrap_or_else(|| Self::markdown_block("cron-jobs", "No scheduled jobs."))
            }
            "cron.history" => {
                let entries = Self::object_array(object, "entries").map_or(&[][..], Vec::as_slice);
                Self::table_block(
                    "cron-history",
                    vec![
                        "Job",
                        "Triggered",
                        "Status",
                        "Attempt",
                        "Delivery",
                        "Session",
                        "Issue",
                    ],
                    Self::limited_rows(entries, |value| {
                        let entry = value.as_object()?;
                        Some(vec![
                            Self::object_cell(entry, "job_id"),
                            json!(
                                entry
                                    .get("triggered_at")
                                    .and_then(Value::as_str)
                                    .map(Self::compact_timestamp)
                            ),
                            Self::object_cell(entry, "status"),
                            Self::object_cell(entry, "attempt"),
                            Self::object_cell(entry, "delivery_key"),
                            Self::object_cell(entry, "session_id"),
                            json!(
                                entry
                                    .get("failure")
                                    .filter(|value| !value.is_null())
                                    .map(Self::readable_problem)
                            ),
                        ])
                    }),
                )
                .unwrap_or_else(|| Self::markdown_block("cron-history", "No run history."))
            }
            _ => return Vec::new(),
        };
        vec![block]
    }

    /// ISO timestamps are useful in the raw result but too wide for a table
    /// cell and a collapsed title. Keep the date, minute, and timezone while
    /// dropping seconds/fractional precision.
    fn compact_timestamp(value: &str) -> String {
        let value = value.trim();
        if value.is_ascii()
            && value.len() >= 16
            && value.as_bytes().get(10) == Some(&b'T')
            && value.as_bytes().get(13) == Some(&b':')
        {
            let mut compact = format!("{} {}", &value[..10], &value[11..16]);
            if value.ends_with('Z') {
                compact.push('Z');
            } else if value.as_bytes().get(19) == Some(&b'+')
                || value.as_bytes().get(19) == Some(&b'-')
            {
                let end = value
                    .char_indices()
                    .skip(19)
                    .take_while(|(_, character)| *character != ' ')
                    .map(|(index, character)| index + character.len_utf8())
                    .last()
                    .unwrap_or(value.len())
                    .min(value.len());
                compact.push_str(&value[19..end.min(25)]);
            }
            return compact;
        }
        Self::bounded_generic_text(value)
    }

    pub(super) fn compact_epoch_millis(value: &Value) -> String {
        let Some(millis) = value
            .as_i64()
            .or_else(|| value.as_u64().and_then(|value| i64::try_from(value).ok()))
        else {
            return Self::generic_field_value(value);
        };
        DateTime::<Utc>::from_timestamp_millis(millis)
            .map(|timestamp| timestamp.format("%Y-%m-%d %H:%M UTC").to_string())
            .unwrap_or_else(|| millis.to_string())
    }

    pub(super) fn string_list_block(
        id: impl Into<String>,
        title: &str,
        values: Option<&Vec<Value>>,
        empty: &str,
    ) -> ViewBlock {
        let Some(values) = values.filter(|values| !values.is_empty()) else {
            return Self::markdown_block(id, format!("### {}\n{empty}", Self::heading_text(title)));
        };
        let mut body = format!("### {}", Self::heading_text(title));
        for value in values.iter().take(Self::GENERIC_MAX_ROWS) {
            body.push_str(&format!(
                "\n- {}",
                Self::inline_code(&Self::generic_field_value(value))
            ));
        }
        if values.len() > Self::GENERIC_MAX_ROWS {
            body.push_str(&format!(
                "\n\n_Up to {} of {} items shown._",
                Self::GENERIC_MAX_ROWS,
                values.len()
            ));
        }
        Self::markdown_block(id, Self::bounded_markdown(&body))
    }

    pub(super) fn tool_search_blocks(object: &Map<String, Value>) -> Vec<ViewBlock> {
        let Some(results) = Self::object_array(object, "results") else {
            return Vec::new();
        };
        vec![Self::string_list_block(
            "tools",
            "Available tools",
            Some(results),
            "No matching tools.",
        )]
    }

    pub(super) fn specific_interaction_blocks(
        key: &str,
        object: &Map<String, Value>,
    ) -> Vec<ViewBlock> {
        let mut blocks = Vec::new();
        match key {
            "interaction.ask" | "ask_user" => {
                let answers = object.get("answers").and_then(Value::as_object);
                if let Some(questions) = Self::object_array(object, "questions") {
                    let rows = questions
                        .iter()
                        .enumerate()
                        .filter_map(|(index, question)| {
                            let question = question.as_object()?;
                            let prompt = question
                                .get("question")
                                .or_else(|| question.get("text"))
                                .map(Self::generic_field_value)
                                .unwrap_or_else(|| format!("Question {}", index + 1));
                            let answer = answers
                                .and_then(|answers| answers.get(index.to_string().as_str()))
                                .map(Self::generic_field_value)
                                .unwrap_or_else(|| "—".to_owned());
                            Some(vec![Value::String(prompt), Value::String(answer)])
                        })
                        .collect::<Vec<_>>();
                    if let Some(table) =
                        Self::table_block("interaction-answers", vec!["Question", "Answer"], rows)
                    {
                        blocks.push(table);
                    }
                } else if let Some(answers) = answers {
                    let rows = answers
                        .iter()
                        .map(|(question, answer)| {
                            vec![
                                Value::String(question.clone()),
                                Value::String(Self::generic_field_value(answer)),
                            ]
                        })
                        .collect::<Vec<_>>();
                    if let Some(table) =
                        Self::table_block("interaction-answers", vec!["Question", "Answer"], rows)
                    {
                        blocks.push(table);
                    }
                }
                if let Some(block) = Self::details_block_if_nonempty(
                    "interaction-status",
                    "User input",
                    &[
                        ("Timed out", Self::object_text(object, "timed_out")),
                        ("Auto resolved", Self::object_text(object, "auto_resolved")),
                    ],
                ) {
                    blocks.push(block);
                }
                if blocks.is_empty() {
                    blocks.push(Self::markdown_block(
                        "interaction-answers",
                        "### Answers\nNo answers were recorded.",
                    ));
                }
            }
            "interaction.notify" => {
                if let Some(block) = Self::details_block_if_nonempty(
                    "notification-meta",
                    "Notification",
                    &[
                        ("Title", Self::object_text(object, "title")),
                        ("Level", Self::object_text(object, "level")),
                    ],
                ) {
                    blocks.push(block);
                }
                if let Some(body) = Self::object_string(object, "body_markdown") {
                    blocks.push(Self::markdown_block("notification-body", body));
                } else if blocks.is_empty() {
                    blocks.push(Self::markdown_block(
                        "notification-body",
                        "### Notification\nNo notification body.",
                    ));
                }
            }
            _ => {}
        }
        blocks
    }

    fn parse_discovery_tool_line(line: &str) -> Option<Vec<Value>> {
        let mut rest = line.trim().strip_prefix("- ")?.trim();
        let name_end = rest.find(char::is_whitespace)?;
        let name = rest[..name_end].to_owned();
        rest = rest[name_end..].trim_start();
        let tags_end = rest.strip_prefix('[')?.find(']')?;
        let tags = rest[1..=tags_end].to_owned();
        rest = rest[tags_end + 2..].trim_start();
        let mut plugin = String::new();
        if rest.starts_with('(')
            && let Some(end) = rest.find(')')
        {
            plugin = rest[1..end].to_owned();
            rest = rest[end + 1..].trim_start();
        }
        let summary = rest
            .strip_prefix(':')
            .map(str::trim)
            .unwrap_or_default()
            .to_owned();
        Some(vec![
            Value::String(name),
            Value::String(tags),
            Value::String(plugin),
            Value::String(summary),
        ])
    }

    fn parse_discovery_plugin_line(line: &str) -> Option<Vec<Value>> {
        let mut rest = line.trim().strip_prefix("- ")?.trim();
        let name_end = rest.find(char::is_whitespace)?;
        let name = rest[..name_end].to_owned();
        rest = rest[name_end..].trim_start();
        let tags_end = rest.strip_prefix('[')?.find(']')?;
        let tags = rest[1..=tags_end].to_owned();
        rest = rest[tags_end + 2..].trim_start();
        let mut version = String::new();
        if rest.starts_with('(')
            && let Some(end) = rest.find(')')
        {
            version = rest[1..end]
                .strip_prefix('v')
                .unwrap_or(&rest[1..end])
                .to_owned();
            rest = rest[end + 1..].trim_start();
        }
        let (summary, tools) = if let Some(summary) = rest.strip_prefix(':') {
            let summary = summary.trim();
            if let Some((summary, tools)) = summary.split_once(" · tools:") {
                (summary.trim().to_owned(), tools.trim().to_owned())
            } else {
                (summary.to_owned(), String::new())
            }
        } else {
            (String::new(), String::new())
        };
        Some(vec![
            Value::String(name),
            Value::String(version),
            Value::String(tags),
            Value::String(tools),
            Value::String(summary),
        ])
    }

    pub(super) fn specific_discovery_text_blocks(tool_name: &str, text: &str) -> Vec<ViewBlock> {
        let text = text.trim();
        if text.is_empty() {
            return Vec::new();
        }
        let key = agena_tool::normalized_tool_identity(tool_name);
        let is_tools_api = key.starts_with("tools.")
            || key.starts_with("tools_")
            || key.starts_with("plugins.")
            || key.starts_with("plugins_");
        if !is_tools_api {
            return Vec::new();
        }
        if key == "tools.help" || key == "tools_help" {
            return vec![Self::markdown_block("discovery-help", text.to_owned())];
        }
        let is_plugins = key.contains("plugins");
        let is_tags = key.ends_with("tags") || key.ends_with("_tags");
        let mut rows = Vec::new();
        let mut unparsed = Vec::new();
        for line in text.lines() {
            let line = line.trim();
            if !line.starts_with("- ") {
                continue;
            }
            let row = if is_tags {
                line.strip_prefix("- ")
                    .and_then(|value| value.split_once(':'))
                    .map(|(tag, count)| {
                        vec![
                            Value::String(tag.trim().to_owned()),
                            Value::String(count.trim().to_owned()),
                        ]
                    })
            } else if is_plugins {
                Self::parse_discovery_plugin_line(line)
            } else {
                Self::parse_discovery_tool_line(line)
            };
            if let Some(row) = row {
                rows.push(row);
            } else {
                unparsed.push(line.to_owned());
            }
        }

        let mut blocks = Vec::new();
        if let Some(first_line) = text.lines().map(str::trim).find(|line| !line.is_empty()) {
            blocks.push(Self::markdown_block(
                "discovery-page",
                format!("### Discovery page\n{first_line}"),
            ));
        }
        let columns = if is_tags {
            vec!["Tag", "Count"]
        } else if is_plugins {
            vec!["Plugin", "Version", "Tags", "Tools", "Summary"]
        } else {
            vec!["Tool", "Tags", "Plugin", "Summary"]
        };
        let has_rows = !rows.is_empty();
        if let Some(table) = Self::table_block(
            if is_tags {
                "discovery-tags"
            } else if is_plugins {
                "discovery-plugins"
            } else {
                "discovery-tools"
            },
            columns,
            rows,
        ) {
            blocks.push(table);
        } else if !has_rows {
            let empty_label = if is_tags {
                "tags"
            } else if is_plugins {
                "plugins"
            } else {
                "tools"
            };
            blocks.push(Self::markdown_block(
                "discovery-empty",
                format!(
                    "### {}\nNo matching {empty_label} found.",
                    Self::humanize_key(empty_label)
                ),
            ));
        }
        if !unparsed.is_empty() {
            blocks.push(Self::markdown_block(
                "discovery-source",
                format!("### Additional output\n{}", unparsed.join("\n")),
            ));
        }
        if blocks.len() == 1
            && blocks
                .first()
                .and_then(ViewBlock::text_value)
                .is_some_and(|value| {
                    value
                        == format!(
                            "### Discovery page\n{}",
                            text.lines().next().unwrap_or_default()
                        )
                })
        {
            blocks.clear();
            blocks.push(Self::markdown_block("discovery", text.to_owned()));
        }
        blocks
    }

    fn memory_field<'a>(object: &'a Map<String, Value>, key: &str) -> Option<&'a Value> {
        match key.split_once('.') {
            Some((parent, field)) => object.get(parent)?.as_object()?.get(field),
            None => object.get(key),
        }
    }

    fn memory_text(object: &Map<String, Value>, key: &str) -> String {
        let Some(value) = Self::memory_field(object, key).filter(|value| !value.is_null()) else {
            return String::new();
        };
        if key == "metadata.scope"
            && let Some(kind) = value.get("kind").and_then(Value::as_str)
        {
            return if kind == "session" {
                value
                    .get("session_id")
                    .and_then(Value::as_i64)
                    .map_or_else(|| "Session".to_owned(), |id| format!("Session #{id}"))
            } else {
                kind.to_owned()
            };
        }
        Self::generic_field_value(value)
    }

    fn memory_table(id: &str, values: &[Value], columns: &[(&str, &str)]) -> Option<ViewBlock> {
        let rows = Self::limited_rows(values, |value| {
            let object = value.as_object()?;
            Some(
                columns
                    .iter()
                    .map(|(key, _)| {
                        if *key == "metadata.scope" {
                            Value::String(Self::memory_text(object, key))
                        } else {
                            Self::memory_field(object, key)
                                .map(Self::bounded_generic_value)
                                .unwrap_or(Value::Null)
                        }
                    })
                    .collect(),
            )
        });
        Self::table_block(id, columns.iter().map(|(_, label)| *label).collect(), rows)
    }

    pub(super) fn specific_memory_blocks(key: &str, object: &Map<String, Value>) -> Vec<ViewBlock> {
        // Revision hashes stay in the machine payload; the human projection
        // follows the shared rule that omits technical identifiers.
        let mut blocks = Vec::new();
        match key {
            "memory.search" => {
                let fields = [
                    ("Query", Self::object_text(object, "query")),
                    ("Limit", Self::object_text(object, "limit")),
                ];
                if let Some(block) =
                    Self::details_block_if_nonempty("memory-search-meta", "Memory search", &fields)
                {
                    blocks.push(block);
                }
                if let Some(results) = Self::object_array(object, "results")
                    && let Some(table) = Self::memory_table(
                        "memory-results",
                        results,
                        &[
                            ("name", "Name"),
                            ("metadata.kind", "Kind"),
                            ("metadata.scope", "Scope"),
                            ("metadata.status", "Status"),
                            ("excerpt.text", "Excerpt"),
                        ],
                    )
                {
                    blocks.push(table);
                } else if let Some(results) = object
                    .get("results")
                    .filter(|value| value.as_array().is_some_and(|results| !results.is_empty()))
                {
                    blocks.extend(Self::generic_value_blocks(
                        "memory-results",
                        "Matching memories",
                        results,
                    ));
                } else if object
                    .get("results")
                    .and_then(Value::as_array)
                    .is_some_and(Vec::is_empty)
                {
                    blocks.push(Self::markdown_block(
                        "memory-results",
                        "### Matching memories\nNo matching memories found.",
                    ));
                }
            }
            "memory.list" => {
                let fields = [("Limit", Self::object_text(object, "limit"))];
                if let Some(block) =
                    Self::details_block_if_nonempty("memory-list-meta", "Memory catalog", &fields)
                {
                    blocks.push(block);
                }
                if let Some(memories) = Self::object_array(object, "memories")
                    && let Some(table) = Self::memory_table(
                        "memories",
                        memories,
                        &[
                            ("name", "Name"),
                            ("metadata.kind", "Kind"),
                            ("metadata.scope", "Scope"),
                            ("metadata.status", "Status"),
                            ("description", "Description"),
                        ],
                    )
                {
                    blocks.push(table);
                } else if let Some(memories) = object.get("memories").filter(|value| {
                    value
                        .as_array()
                        .is_some_and(|memories| !memories.is_empty())
                }) {
                    blocks.extend(Self::generic_value_blocks(
                        "memories",
                        "Memory records",
                        memories,
                    ));
                } else if object
                    .get("memories")
                    .and_then(Value::as_array)
                    .is_some_and(Vec::is_empty)
                {
                    blocks.push(Self::markdown_block(
                        "memories",
                        "### Memory records\nNo memory records found.",
                    ));
                }
            }
            "memory.get" => {
                let mut fields = vec![
                    ("Name", Self::object_text(object, "name")),
                    ("Kind", Self::memory_text(object, "metadata.kind")),
                    ("Scope", Self::memory_text(object, "metadata.scope")),
                    ("Status", Self::memory_text(object, "metadata.status")),
                    ("Description", Self::object_text(object, "description")),
                    ("File", Self::object_text(object, "file_name")),
                ];
                fields.extend(Self::body_range_fields(object));
                if let Some(block) =
                    Self::details_block_if_nonempty("memory-meta", "Memory", &fields)
                {
                    blocks.push(block);
                }
                if let Some(body) = Self::object_string(object, "body") {
                    blocks.push(Self::markdown_block(
                        "memory-body",
                        format!("### Memory content\n{}", Self::bounded_markdown(&body)),
                    ));
                }
            }
            "memory.write" => {
                let fields = [
                    ("Name", Self::object_text(object, "name")),
                    ("Kind", Self::memory_text(object, "metadata.kind")),
                    ("Scope", Self::memory_text(object, "metadata.scope")),
                    ("Status", Self::memory_text(object, "metadata.status")),
                    ("Description", Self::object_text(object, "description")),
                    ("File", Self::object_text(object, "file_name")),
                ];
                let title = match object
                    .get("saved")
                    .or_else(|| object.get("written"))
                    .and_then(Value::as_bool)
                {
                    Some(true) => "Memory saved",
                    Some(false) => "Memory not saved",
                    None => "Memory write",
                };
                if let Some(block) = Self::details_block_if_nonempty("memory-write", title, &fields)
                {
                    blocks.push(block);
                } else {
                    blocks.push(Self::markdown_block("memory-write", format!("### {title}")));
                }
                if let Some(body) = Self::object_string(object, "body") {
                    blocks.push(Self::markdown_block(
                        "memory-body",
                        format!("### Memory content\n{}", Self::bounded_markdown(&body)),
                    ));
                }
            }
            "memory.delete" => {
                let fields = [
                    ("Name", Self::object_text(object, "name")),
                    ("Deleted", Self::object_text(object, "deleted")),
                ];
                if let Some(block) =
                    Self::details_block_if_nonempty("memory-delete", "Memory deletion", &fields)
                {
                    blocks.push(block);
                } else {
                    blocks.push(Self::markdown_block(
                        "memory-delete",
                        "### Memory deletion\nNo deletion details returned.",
                    ));
                }
            }
            _ => {}
        }
        blocks
    }

    pub(super) fn specific_plan_blocks(key: &str, object: &Map<String, Value>) -> Vec<ViewBlock> {
        let mut blocks = Vec::new();
        if object.get("cleared").and_then(Value::as_bool).is_some() {
            let fields = [("Cleared", Self::object_text(object, "cleared"))];
            blocks.push(Self::details_block("plan-clear", "Plan", &fields));
        }
        let plan = object.get("plan").and_then(Value::as_object);
        if let Some(plan) = plan {
            let fields = [
                ("Title", Self::object_text(plan, "title")),
                ("Objective", Self::object_text(plan, "objective")),
                ("Phase", Self::object_text(plan, "phase")),
                ("Autorun", Self::object_text(plan, "autorun")),
                ("View", Self::object_text(object, "view")),
                ("Decision", Self::object_text(object, "decision")),
            ];
            if let Some(block) = Self::details_block_if_nonempty("plan-meta", "Plan", &fields) {
                blocks.push(block);
            }
            if let Some(steps) = plan.get("steps").and_then(Value::as_array) {
                let rows = steps
                    .iter()
                    .enumerate()
                    .filter_map(|(index, step)| {
                        let step = step.as_object()?;
                        Some(vec![
                            json!(index + 1),
                            step.get("title").cloned().unwrap_or(Value::Null),
                            step.get("status").cloned().unwrap_or(Value::Null),
                            step.get("executor").cloned().unwrap_or(Value::Null),
                            json!(
                                step.get("checkpoints")
                                    .and_then(Value::as_array)
                                    .map_or(0, Vec::len)
                            ),
                            step.get("note").cloned().unwrap_or(Value::Null),
                        ])
                    })
                    .collect::<Vec<_>>();
                if let Some(table) = Self::table_block(
                    "plan-steps",
                    vec!["#", "Step", "Status", "Executor", "Checks", "Note"],
                    rows,
                ) {
                    blocks.push(table);
                } else if steps.is_empty() {
                    blocks.push(Self::markdown_block(
                        "plan-steps",
                        "### Plan steps\nNo plan steps defined.",
                    ));
                }

                let mut checkpoint_rows = Vec::new();
                for (step_index, step) in steps.iter().enumerate() {
                    let Some(step) = step.as_object() else {
                        continue;
                    };
                    let Some(checkpoints) = step.get("checkpoints").and_then(Value::as_array)
                    else {
                        continue;
                    };
                    for (check_index, checkpoint) in checkpoints.iter().enumerate() {
                        let Some(checkpoint) = checkpoint.as_object() else {
                            continue;
                        };
                        checkpoint_rows.push(vec![
                            json!(step_index + 1),
                            step.get("title").cloned().unwrap_or(Value::Null),
                            json!(check_index + 1),
                            checkpoint.get("text").cloned().unwrap_or(Value::Null),
                            checkpoint.get("status").cloned().unwrap_or(Value::Null),
                        ]);
                    }
                }
                if let Some(table) = Self::table_block(
                    "plan-checkpoints",
                    vec!["Step", "Step title", "Check", "Checkpoint", "Status"],
                    checkpoint_rows,
                ) {
                    blocks.push(table);
                }
            }
            if let Some(document) = Self::object_string(plan, "document_markdown") {
                blocks.push(Self::markdown_block(
                    "plan-document",
                    Self::bounded_human_text(&document),
                ));
            }
        }
        if let Some(current_step) = object.get("current_step").and_then(Value::as_object) {
            let fields = [
                ("Index", Self::object_text(object, "current_step_index")),
                ("Title", Self::object_text(current_step, "title")),
                ("Goal", Self::object_text(object, "current_step_goal")),
                ("Status", Self::object_text(current_step, "status")),
            ];
            if let Some(block) =
                Self::details_block_if_nonempty("plan-current", "Current step", &fields)
            {
                blocks.push(block);
            }
        }
        if key == "plan.review"
            && let Some(decision) = Self::object_string(object, "decision")
            && !blocks.iter().any(|block| {
                block
                    .text_value()
                    .is_some_and(|text| text.contains(&format!("**Decision**: {decision}")))
            })
        {
            blocks.push(Self::markdown_block(
                "plan-decision",
                format!("### Review decision\n{decision}"),
            ));
        }
        if blocks.is_empty() {
            blocks.push(Self::markdown_block(
                "plan-empty",
                "### Plan\nNo plan details returned.",
            ));
        }
        blocks
    }

    pub(super) fn specific_report_blocks(object: &Map<String, Value>) -> Vec<ViewBlock> {
        let Some(findings) = Self::object_array(object, "findings") else {
            return Vec::new();
        };
        if findings.is_empty() {
            return vec![Self::markdown_block("findings", "No findings returned.")];
        }
        let mut blocks = Vec::new();
        for (index, finding) in findings
            .iter()
            .take(Self::MAX_DOCUMENT_BLOCKS / 2)
            .filter_map(Value::as_object)
            .enumerate()
        {
            let title = Self::object_string(finding, "title")
                .unwrap_or_else(|| format!("Finding {}", index + 1));
            let mut location = Self::object_text(finding, "file");
            if !location.is_empty()
                && let Some(line) = finding.get("line").and_then(Value::as_u64)
            {
                location.push_str(&format!(":{line}"));
                if let Some(end) = finding
                    .get("end_line")
                    .and_then(Value::as_u64)
                    .filter(|end| *end != line)
                {
                    location.push_str(&format!("–{end}"));
                }
            }
            let mut block = Self::details_block(
                format!("finding-{index}"),
                &title,
                &[
                    ("Severity", Self::object_text(finding, "severity")),
                    ("File", location),
                    ("Confidence", Self::object_text(finding, "confidence")),
                ],
            );
            if let ViewBlock::Markdown { text, .. } = &mut block
                && let Some(body) = finding
                    .get("body")
                    .and_then(Value::as_str)
                    .filter(|body| !body.trim().is_empty())
            {
                text.push_str("\n\n");
                text.push_str(&Self::bounded_markdown(body));
            }
            blocks.push(block);
        }
        blocks.extend(Self::omitted_rows("findings", findings.len(), blocks.len()));
        blocks
    }

    pub(super) fn specific_session_blocks(
        key: &str,
        object: &Map<String, Value>,
    ) -> Vec<ViewBlock> {
        let mut blocks = Vec::new();
        match key {
            "session.environment" => {
                let fields = [
                    ("Workspace", Self::object_text(object, "workspace_root")),
                    ("Git branch", Self::object_text(object, "git_branch")),
                    ("Commit", Self::object_text(object, "git_short_sha")),
                    ("Dirty", Self::object_text(object, "git_dirty")),
                    ("Shell", Self::object_text(object, "shell")),
                    ("OS", Self::object_text(object, "os")),
                    ("Architecture", Self::object_text(object, "arch")),
                ];
                if let Some(block) =
                    Self::details_block_if_nonempty("environment", "Environment", &fields)
                {
                    blocks.push(block);
                }
                if let Some(available) = object
                    .get("cli_tools")
                    .and_then(|cli| cli.get("available"))
                    .and_then(Value::as_object)
                {
                    let rows = available
                        .iter()
                        .map(|(name, path)| serde_json::json!({"name": name, "executable": path}))
                        .collect::<Vec<_>>();
                    if let Some(table) = Self::scalar_table(
                        "environment-cli-tools",
                        "Available host CLIs",
                        &rows,
                        &[("name", "Tool"), ("executable", "Executable")],
                    ) {
                        blocks.push(table);
                    } else {
                        blocks.push(Self::markdown_block(
                            "environment-cli-tools",
                            "### Available host CLIs\nNo catalogued executables found on PATH.",
                        ));
                    }
                }
                if let Some(error) = Self::object_string(object, "git_error") {
                    blocks.push(Self::markdown_block(
                        "environment-git-error",
                        format!("### Git status unavailable\n{error}"),
                    ));
                }
            }
            "session.executables" => {
                if let Some(tools) = Self::object_array(object, "tools") {
                    if let Some(table) = Self::scalar_table(
                        "executables",
                        "Host executables",
                        tools,
                        &[
                            ("name", "Tool"),
                            ("available", "Available"),
                            ("executable", "Executable"),
                            ("version", "Version"),
                            ("purpose", "Purpose"),
                            ("probe_error", "Version probe error"),
                        ],
                    ) {
                        blocks.push(table);
                    } else {
                        blocks.push(Self::markdown_block(
                            "executables",
                            "### Host executables\nNo matching executables found on PATH.",
                        ));
                    }
                    let guidance = tools
                        .iter()
                        .filter_map(Value::as_object)
                        .filter_map(|tool| {
                            let text = Self::object_string(tool, "guidance")?;
                            Some((Self::object_text(tool, "name"), text))
                        })
                        .collect::<Vec<_>>();
                    let fields = guidance
                        .iter()
                        .map(|(name, text)| (name.as_str(), text.clone()))
                        .collect::<Vec<_>>();
                    if let Some(block) = Self::details_block_if_nonempty(
                        "executable-guidance",
                        "Usage guidance",
                        &fields,
                    ) {
                        blocks.push(block);
                    }
                }
                if let Some(missing) = Self::object_array(object, "missing")
                    && !missing.is_empty()
                {
                    blocks.push(Self::markdown_block(
                        "executables-missing",
                        format!(
                            "### Unavailable\n{}",
                            missing
                                .iter()
                                .filter_map(Value::as_str)
                                .collect::<Vec<_>>()
                                .join(", ")
                        ),
                    ));
                }
            }
            "session.model" => {
                let fields = [
                    ("Provider", Self::object_text(object, "model_provider_id")),
                    ("Adapter", Self::object_text(object, "model_adapter_id")),
                    ("Model", Self::object_text(object, "model_id")),
                    ("Thinking", Self::object_text(object, "thinking_mode")),
                    ("Speed", Self::object_text(object, "speed_mode")),
                    ("Verbosity", Self::object_text(object, "verbosity")),
                    (
                        "Context window",
                        Self::object_text(object, "model_context_window_tokens"),
                    ),
                    (
                        "Max input",
                        Self::object_text(object, "model_max_input_tokens"),
                    ),
                    (
                        "Max output",
                        Self::object_text(object, "model_max_output_tokens"),
                    ),
                ];
                if let Some(block) = Self::details_block_if_nonempty("model", "Model", &fields) {
                    blocks.push(block);
                }
            }
            "session.tokens" => {
                let fields = [
                    ("Current", Self::object_text(object, "current_tokens")),
                    (
                        "Measured prompt",
                        Self::object_text(object, "measured_prompt_tokens"),
                    ),
                    ("Projected", Self::object_text(object, "projected_tokens")),
                    ("Limit", Self::object_text(object, "limit_tokens")),
                    ("Remaining", Self::object_text(object, "remaining_tokens")),
                    ("Reserved", Self::object_text(object, "reserved_tokens")),
                    ("Usage ratio", Self::object_text(object, "usage_ratio")),
                ];
                if let Some(block) =
                    Self::details_block_if_nonempty("tokens", "Token usage", &fields)
                {
                    blocks.push(block);
                }
            }
            "session.get" | "session.rename" => {
                let session = object
                    .get("session")
                    .and_then(Value::as_object)
                    .unwrap_or(object);
                let fields = [
                    ("ID", Self::object_text(session, "id")),
                    (
                        "Title",
                        if key == "session.rename" {
                            String::new()
                        } else {
                            Self::object_text(session, "title")
                        },
                    ),
                    ("Parent", Self::object_text(session, "parent_id")),
                    ("Root", Self::object_text(session, "root_id")),
                    ("Subagent", Self::object_text(session, "is_subagent")),
                ];
                if let Some(block) = Self::details_block_if_nonempty("session", "Session", &fields)
                {
                    blocks.push(block);
                }
            }
            _ => {}
        }
        blocks
    }

    pub(super) fn specific_agent_blocks(object: &Map<String, Value>) -> Vec<ViewBlock> {
        let fields = [
            ("Agent", Self::object_text(object, "agent_id")),
            ("Name", Self::object_text(object, "name")),
            (
                "Status",
                Self::object_string(object, "status")
                    .or_else(|| Self::object_string(object, "state"))
                    .unwrap_or_default(),
            ),
            ("Wake reason", Self::object_text(object, "reason")),
        ];
        Self::details_block_if_nonempty("agent", "Agent", &fields)
            .into_iter()
            .collect()
    }

    pub(super) fn specific_settings_blocks(
        key: &str,
        object: &Map<String, Value>,
    ) -> Vec<ViewBlock> {
        let mut blocks = Vec::new();
        match key {
            "settings.get" => {
                let fields = [
                    ("Path", Self::object_text(object, "path")),
                    ("Source", Self::object_text(object, "source")),
                    ("Layer", Self::object_text(object, "layer")),
                    ("Config path", Self::object_text(object, "config_path")),
                    ("Found", Self::object_text(object, "config_found")),
                ];
                if let Some(block) =
                    Self::details_block_if_nonempty("settings-read-meta", "Setting", &fields)
                {
                    blocks.push(block);
                }
                if let Some(value) = object.get("value") {
                    let path = Self::object_string(object, "path");
                    let value = Self::redacted_setting_value(value, path.as_deref());
                    blocks.extend(Self::generic_value_blocks(
                        "settings-value",
                        "Value",
                        &value,
                    ));
                }
            }
            "settings.list" => {
                if let Some(items) = Self::object_array(object, "items") {
                    if !items.is_empty()
                        && let Some(table) = Self::scalar_table(
                            "settings-items",
                            "Settings",
                            items,
                            &[
                                ("path", "Path"),
                                ("kind", "Kind"),
                                ("value", "Value"),
                                ("source", "Source"),
                            ],
                        )
                    {
                        blocks.push(table);
                    } else if items.is_empty() {
                        blocks.push(Self::markdown_block(
                            "settings-items",
                            "### Settings\nNo settings found.",
                        ));
                    }
                }
                let fields = [
                    ("Source", Self::object_text(object, "source")),
                    ("Path", Self::object_text(object, "path")),
                    ("Config path", Self::object_text(object, "config_path")),
                    ("Found", Self::object_text(object, "config_found")),
                ];
                if let Some(block) = Self::details_block_if_nonempty(
                    "settings-list-meta",
                    "Settings source",
                    &fields,
                ) {
                    blocks.push(block);
                }
            }
            "settings.inspect" => {
                let fields = [("Path", Self::object_text(object, "path"))];
                if let Some(block) = Self::details_block_if_nonempty(
                    "settings-inspect-meta",
                    "Settings inspection",
                    &fields,
                ) {
                    blocks.push(block);
                }
                for (child_key, title) in [
                    ("global", "Global"),
                    ("workspace", "Workspace"),
                    ("effective", "Effective"),
                    ("applied_layers", "Applied layers"),
                    ("layers", "Layers"),
                ] {
                    if let Some(value) = object.get(child_key) {
                        let child_id = format!("settings-{child_key}");
                        let path = Self::object_string(object, "path");
                        let value = Self::redacted_setting_value(value, path.as_deref());
                        blocks.extend(Self::generic_value_blocks(child_id.as_str(), title, &value));
                    }
                }
            }
            "settings.set" | "settings.delete" | "settings.patch" => {
                let fields = [
                    ("Operation", Self::object_text(object, "operation")),
                    ("Path", Self::object_text(object, "path")),
                    ("Layer", Self::object_text(object, "layer")),
                    ("Config path", Self::object_text(object, "config_path")),
                    ("Dry run", Self::object_text(object, "dry_run")),
                    ("Changed", Self::object_text(object, "changed")),
                    ("Created", Self::object_text(object, "created")),
                    ("Deleted", Self::object_text(object, "deleted")),
                    ("Validated", Self::object_text(object, "validated")),
                    (
                        "Reload required",
                        Self::object_text(object, "reload_required"),
                    ),
                    (
                        "Reload requested",
                        Self::object_text(object, "reload_requested"),
                    ),
                ];
                if let Some(block) = Self::details_block_if_nonempty(
                    "settings-edit-meta",
                    "Settings change",
                    &fields,
                ) {
                    blocks.push(block);
                }
                for (child_key, title) in [
                    ("previous", "Previous"),
                    ("current", "Current"),
                    ("reload", "Reload"),
                ] {
                    if let Some(value) = object.get(child_key) {
                        let child_id = format!("settings-{child_key}");
                        let path = Self::object_string(object, "path");
                        let value = Self::redacted_setting_value(value, path.as_deref());
                        blocks.extend(Self::generic_value_blocks(child_id.as_str(), title, &value));
                    }
                }
                for child_key in ["updated_paths", "changed_paths", "deleted_paths"] {
                    if let Some(value) = object.get(child_key) {
                        let child_id = format!("settings-{child_key}");
                        let child_title = Self::humanize_key(child_key);
                        blocks.extend(Self::generic_value_blocks(
                            child_id.as_str(),
                            child_title.as_str(),
                            value,
                        ));
                    }
                }
            }
            "settings.validate" => {
                let fields = [
                    ("Valid", Self::object_text(object, "valid")),
                    ("Layer", Self::object_text(object, "layer")),
                    ("Config path", Self::object_text(object, "config_path")),
                    ("Found", Self::object_text(object, "config_found")),
                ];
                if let Some(block) = Self::details_block_if_nonempty(
                    "settings-validation",
                    "Settings validation",
                    &fields,
                ) {
                    blocks.push(block);
                }
                if let Some(warnings) = Self::object_array(object, "warnings") {
                    if !warnings.is_empty()
                        && let Some(table) = Self::scalar_table(
                            "settings-warnings",
                            "Validation warnings",
                            warnings,
                            &[("path", "Path"), ("message", "Warning")],
                        )
                    {
                        blocks.push(table);
                    } else if warnings.is_empty() {
                        blocks.push(Self::markdown_block(
                            "settings-warnings",
                            "### Validation warnings\nNo validation warnings.",
                        ));
                    }
                }
                if let Some(files) = object.get("files") {
                    blocks.extend(Self::generic_value_blocks("settings-files", "Files", files));
                }
            }
            _ => {}
        }
        blocks
    }

    pub(super) fn specific_repository_blocks(
        key: &str,
        object: &Map<String, Value>,
    ) -> Vec<ViewBlock> {
        let mut blocks = Vec::new();
        match key {
            "repo.status" | "snapshot.status" => {
                let fields = [
                    ("Root", Self::object_text(object, "root")),
                    ("Branch", Self::object_text(object, "branch")),
                    ("Head", Self::object_text(object, "head")),
                    ("Dirty", Self::object_text(object, "dirty")),
                ];
                if let Some(block) =
                    Self::details_block_if_nonempty("repository-meta", "Repository", &fields)
                {
                    blocks.push(block);
                }
                if let Some(changes) = Self::object_array(object, "changes") {
                    if !changes.is_empty()
                        && let Some(table) = Self::scalar_table(
                            "repository-changes",
                            "Changes",
                            changes,
                            &[
                                ("path", "Path"),
                                ("kind", "Kind"),
                                ("additions", "Additions"),
                                ("deletions", "Deletions"),
                            ],
                        )
                    {
                        blocks.push(table);
                    } else if changes.is_empty() {
                        blocks.push(Self::markdown_block(
                            "repository-changes",
                            "### Changes\nNo uncommitted changes.",
                        ));
                    }
                }
                if let Some(snapshots) = Self::object_array(object, "snapshots") {
                    if !snapshots.is_empty()
                        && let Some(table) = Self::scalar_table(
                            "active-snapshots",
                            "Active snapshots",
                            snapshots,
                            &[
                                ("session_id", "Session"),
                                ("path", "Path"),
                                ("branch", "Branch"),
                                ("created_here", "Created here"),
                            ],
                        )
                    {
                        blocks.push(table);
                    } else if snapshots.is_empty() {
                        blocks.push(Self::markdown_block(
                            "active-snapshots",
                            "### Active snapshots\nNo active snapshots.",
                        ));
                    }
                }
            }
            "snapshot.enter" | "snapshot.exit" => {
                let fields = [
                    ("Action", Self::object_text(object, "action")),
                    ("Path", Self::object_text(object, "path")),
                    ("Branch", Self::object_text(object, "branch")),
                    ("Backend", Self::object_text(object, "backend")),
                    ("Note", Self::object_text(object, "note")),
                ];
                if let Some(block) =
                    Self::details_block_if_nonempty("snapshot-operation", "Snapshot", &fields)
                {
                    blocks.push(block);
                }
            }
            _ => {}
        }
        blocks
    }

    /// Extract plain text from an ACP output string, a single-field text wrapper (`{"output": "..."}` as emitted by
    /// Antigravity), or MCP-style text content items.
    pub fn external_agent_output_text(value: &Value) -> Option<String> {
        match value {
            Value::String(text) => (!text.trim().is_empty()).then(|| text.clone()),
            Value::Object(map) => {
                if map.len() == 1 {
                    for key in ["output", "text", "result", "stdout"] {
                        if let Some(text) = map
                            .get(key)
                            .and_then(Value::as_str)
                            .filter(|text| !text.trim().is_empty())
                        {
                            return Some(text.to_owned());
                        }
                    }
                }
                if let Some(items) = map.get("content").and_then(Value::as_array) {
                    let parts = items
                        .iter()
                        .filter_map(|item| {
                            (item["type"] == "text")
                                .then(|| item["text"].as_str())
                                .flatten()
                                .filter(|text| !text.trim().is_empty())
                        })
                        .collect::<Vec<_>>();
                    if !parts.is_empty() {
                        return Some(parts.join("\n"));
                    }
                }
                None
            }
            _ => None,
        }
    }

    /// Projects an external-agent tool output into compact human-view presentation blocks.
    pub fn external_agent_blocks(raw: &RawOutput) -> Option<Vec<ViewBlock>> {
        Some(Self::compact_blocks(Self::project_external_agent(
            raw,
            &ToolResultData::new(raw),
        )?))
    }

    pub(super) fn project_external_agent(
        raw: &RawOutput,
        data: &ToolResultData<'_>,
    ) -> Option<Vec<ViewBlock>> {
        let result = raw
            .payload
            .as_ref()?
            .get("external_agent")
            .filter(|value| value.is_object())?;
        let mut blocks = Vec::new();
        let mut original_text = data.plain_text();
        let legacy_text;
        if original_text.trim().is_empty() {
            legacy_text = Self::external_agent_output_text(&result["output"]);
            original_text = legacy_text.as_deref().unwrap_or_default();
        }
        let mut rendered_text = std::collections::HashSet::new();
        let trimmed = original_text.trim();
        if !trimmed.is_empty() {
            rendered_text.insert(trimmed);
            blocks.push(ViewBlock::Text {
                id: Some("acp-result".into()),
                text: Self::bounded_human_text(&Self::redacted_display_text(original_text)),
            });
        } else if let Some(value) = data.text_json() {
            blocks.extend(Self::generic_value_blocks("acp-result", "Result", value));
        }
        let locations = result["locations"]
            .as_array()
            .into_iter()
            .flatten()
            .take(Self::GENERIC_MAX_ROWS)
            .filter_map(|location| {
                Some(vec![
                    Value::String(location["path"].as_str()?.to_owned()),
                    location["line"].clone(),
                ])
            })
            .collect::<Vec<_>>();
        if !locations.is_empty() {
            blocks.push(ViewBlock::Table {
                id: Some("acp-locations".into()),
                columns: vec!["Path".into(), "Line".into()],
                rows: locations,
            });
        }
        for (index, item) in result["content"]
            .as_array()
            .into_iter()
            .flatten()
            .take(Self::MAX_DOCUMENT_BLOCKS)
            .enumerate()
        {
            let id = format!("acp-content-{index}");
            match item["type"].as_str() {
                Some("diff") if item["changes"].is_array() => {
                    let rows = item["changes"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .take(Self::GENERIC_MAX_ROWS)
                        .filter_map(|change| {
                            Some(vec![
                                Value::String(change["operation"].as_str()?.to_owned()),
                                Value::String(change["path"].as_str()?.to_owned()),
                                change["old_path"].clone(),
                            ])
                        })
                        .collect::<Vec<_>>();
                    if !rows.is_empty() {
                        blocks.push(ViewBlock::Table {
                            id: Some(id.clone()),
                            columns: vec!["Operation".into(), "Path".into(), "From".into()],
                            rows,
                        });
                    }
                    if let Some(diff) = item["patch"]
                        .as_str()
                        .filter(|diff| !diff.trim().is_empty())
                    {
                        blocks.push(ViewBlock::Diff {
                            id: Some(format!("{id}-patch")),
                            diff: Self::bounded_human_text(diff),
                            language: Some("diff".into()),
                        });
                    }
                    if item["truncated"] == true {
                        blocks.push(ViewBlock::Text {
                            id: Some(format!("{id}-truncated")),
                            text: "Diff preview truncated.".into(),
                        });
                    }
                }
                Some("diff") => {
                    let Some(path) = item["path"].as_str() else {
                        continue;
                    };
                    let path = path.replace(['\n', '\r', '\t'], " ");
                    let preview = crate::file_diff_preview(
                        &path,
                        item["old_text"].as_str(),
                        item["new_text"].as_str(),
                    );
                    if preview.diff.is_empty() {
                        blocks.push(ViewBlock::Text {
                            id: Some(id.clone()),
                            text: format!("{path}: no text changes"),
                        });
                    } else {
                        blocks.push(ViewBlock::Diff {
                            id: Some(id.clone()),
                            diff: preview.diff,
                            language: Some("diff".into()),
                        });
                    }
                    if preview.diff_truncated || item["truncated"] == true {
                        blocks.push(ViewBlock::Text {
                            id: Some(format!("{id}-truncated")),
                            text: "Diff preview truncated.".into(),
                        });
                    }
                }
                Some("terminal") => {
                    if let Some(terminal) = item["terminal_id"].as_str() {
                        blocks.push(ViewBlock::Text {
                            id: Some(id.clone()),
                            text: format!("Terminal {terminal}"),
                        });
                        if let Some(output) =
                            item["output"].as_str().filter(|text| !text.is_empty())
                        {
                            blocks.push(ViewBlock::Log {
                                id: Some(format!("{id}-output")),
                                stream: agena_domain::CommandOutputStream::Stdout,
                                text: Self::bounded_human_text(output),
                            });
                        }
                    }
                }
                Some("session") => {
                    if let Some(agena_session_id) = item["agena_session_id"].as_i64() {
                        blocks.push(ViewBlock::AgentSession {
                            id,
                            session_id: agena_session_id,
                        });
                    } else if let Some(session) = item["session_id"].as_str() {
                        blocks.push(ViewBlock::Text {
                            id: Some(id),
                            text: format!("Subagent {session}"),
                        });
                    }
                }
                Some("resource" | "text") => {
                    if let Some(text) = item["text"]
                        .as_str()
                        .map(str::trim)
                        .filter(|text| !text.is_empty())
                        && rendered_text.insert(text)
                    {
                        blocks.push(ViewBlock::Text {
                            id: Some(id),
                            text: Self::bounded_human_text(&Self::redacted_display_text(text)),
                        });
                    }
                }
                _ => {}
            }
        }
        if blocks.is_empty() && !result["output"].is_null() {
            blocks.push(ViewBlock::Json {
                id: Some("acp-raw-result".into()),
                value: Self::redacted_setting_value(&result["output"], None),
            });
        }
        Self::raw_attachment_blocks(&mut blocks, raw);
        Self::raw_flags(&mut blocks, raw, data);
        Some(blocks)
    }
}
