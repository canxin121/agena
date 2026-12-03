mod stream;
use std::cmp::min;
use std::fs::File;
use std::io::{Read, Seek};
use std::path::Path;

use crate::part::ReadToolInput;
use agena_tool::ReadMode;

use super::{
    ToolError, ToolExecutionView, ToolExecutor, ToolPayloadExecution, ToolPayloadOutput,
    file_attachment,
};

const DEFAULT_OFFSET: usize = 1;
const DEFAULT_LIMIT: usize = 2000;
const MAX_LINE_CHARS: usize = 2000;
const AUTO_DETECT_BYTES: usize = 8 * 1024;
const MAX_DIRECTORY_ENTRIES: usize = 20_000;

pub(super) fn execute(
    executor: &ToolExecutor,
    input: &ReadToolInput,
) -> Result<ToolPayloadExecution, ToolError> {
    executor.ensure_not_cancelled()?;
    let target = executor.resolve_target_path_in_folder(&input.file_path, input.folder.as_deref());

    execute_at(executor, input, &target, None)
}

pub(crate) fn execute_at(
    executor: &ToolExecutor,
    input: &ReadToolInput,
    target: &Path,
    capability: Option<&crate::fs_broker::FileCapability>,
) -> Result<ToolPayloadExecution, ToolError> {
    execute_at_with_checkpoints(executor, input, target, capability, true)
}

pub(crate) fn execute_in_worker(
    executor: &ToolExecutor,
    input: &ReadToolInput,
) -> Result<ToolPayloadExecution, ToolError> {
    let target = executor.resolve_target_path_in_folder(&input.file_path, input.folder.as_deref());
    let access = executor.read_path_filter();
    access.predicate().allows(&target);
    access.finish(Ok(()))?;
    execute_at_with_checkpoints(executor, input, &target, None, false)
}

fn execute_at_with_checkpoints(
    executor: &ToolExecutor,
    input: &ReadToolInput,
    target: &Path,
    capability: Option<&crate::fs_broker::FileCapability>,
    use_line_checkpoints: bool,
) -> Result<ToolPayloadExecution, ToolError> {
    executor.ensure_not_cancelled()?;
    let directory = match capability {
        Some(capability) => capability.open_dir()?,
        None => crate::fs_broker::open_directory(target)?,
    };
    let offset = parse_offset(input.offset);
    let limit = parse_limit(input.limit);
    let display_path = executor.display_path(target);

    if input.byte_offset.is_some() || input.byte_limit.is_some() {
        if input.offset.is_some()
            || input.limit.is_some()
            || matches!(input.mode, ReadMode::Attachment)
            || directory.is_some()
        {
            return Err(ToolError::invalid_input(
                "byte ranges require a text file and cannot be combined with line/entry offset, limit or attachment mode",
            ));
        }
        return stream::read_bytes(
            executor,
            input,
            open_file(input, target, capability)?,
            &display_path,
        );
    }

    if let Some(directory) = directory {
        if matches!(input.mode, ReadMode::Attachment) {
            return Err(ToolError::invalid_field(
                "mode",
                agena_failure::FieldIssueKind::Unsupported,
                format!(
                    "read mode=attachment does not support directories: {}",
                    input.file_path
                ),
            ));
        }

        let filter = executor.read_path_filter();
        let predicate = filter.predicate();
        let (preview, next_offset, count, boundary) = filter.finish(read_directory_listing(
            &directory,
            target,
            offset,
            limit,
            &predicate,
            executor.cancellation_token(),
        ))?;
        let scan_truncated = boundary.is_some();
        let truncated = next_offset.is_some() || scan_truncated;
        let output = ToolPayloadOutput::Read {
            read_info: Some(serde_json::json!({
                "unit": "entries", "observed_entries": count, "scan_boundary": boundary,
                "offset": offset, "next_offset": next_offset,
            })),
            preview: Some(preview.clone()),
            truncated,
            loaded_paths: vec![display_path.clone()],
            attachment: None,
        };

        let summary = if scan_truncated {
            format!("at least {count} items · directory scan bounded")
        } else if truncated {
            format!("{count} items · more available")
        } else {
            format!("{count} items")
        };
        let mut view =
            ToolExecutionView::simple(format!("Read {}", display_path), summary, preview);
        view.metadata
            .insert("kind".to_string(), "directory".to_string());
        view.metadata
            .insert("offset".to_string(), offset.to_string());
        view.metadata.insert("limit".to_string(), limit.to_string());
        view.metadata
            .insert("item_count".to_string(), count.to_string());
        view.metadata
            .insert("observed_entries".into(), count.to_string());
        view.metadata
            .insert("scan_truncated".to_string(), scan_truncated.to_string());
        if let Some(boundary) = boundary {
            view.metadata
                .insert("scan_boundary".into(), boundary.into());
        }
        if let Some(next_offset) = next_offset {
            view.metadata
                .insert("next_offset".into(), next_offset.to_string());
        }
        view.metadata
            .insert("truncated".to_string(), truncated.to_string());
        return Ok(ToolPayloadExecution::new(output, view));
    }

    let mut file = open_file(input, target, capability)?;
    if matches!(input.mode, ReadMode::Attachment) {
        return file_attachment::execute_for_read_attachment_at(
            executor,
            target,
            &input.file_path,
            file,
        );
    }
    if matches!(input.mode, ReadMode::Auto) {
        let prefix = read_prefix(&mut file, AUTO_DETECT_BYTES)?;
        if file_attachment::should_attach_in_read_auto(target, &prefix) {
            file.rewind()?;
            return file_attachment::execute_for_read_attachment_at(
                executor,
                target,
                &input.file_path,
                file,
            );
        }
        file.rewind()?;
    }

    let page = stream::read_page(
        file,
        target,
        offset,
        limit,
        executor.cancellation_token(),
        use_line_checkpoints,
    )?;
    let truncated =
        page.next_offset.is_some() || page.next_byte_offset.is_some() || page.truncated_lines;
    let mut info = serde_json::json!({"offset":offset,"returned_lines":page.returned,"next_offset":page.next_offset,"total_lines":page.total_lines,
        "truncated_lines":page.truncated_lines,"scanned_bytes":page.scanned_bytes,
        "checkpoint_line":page.checkpoint_line,"checkpoint_byte":page.checkpoint_byte,"source_bytes":page.source_bytes,"modified_ns":page.modified_ns.map(|value|value.to_string())});
    if let Some(next) = page.next_byte_offset {
        info["next_byte_offset"] = serde_json::json!(next);
    }
    let output = ToolPayloadOutput::Read {
        preview: Some(page.preview.clone()),
        truncated,
        loaded_paths: vec![display_path.clone()],
        attachment: None,
        read_info: Some(info),
    };
    let summary = match page.total_lines {
        Some(total) => format!("{} of {total} lines", page.returned),
        None => format!("{} lines · more available", page.returned),
    };
    let mut view = ToolExecutionView::simple(format!("Read {display_path}"), summary, page.preview);
    view.metadata.insert("kind".into(), "file".into());
    view.metadata.insert("offset".into(), offset.to_string());
    view.metadata.insert("limit".into(), limit.to_string());
    view.metadata
        .insert("truncated".into(), truncated.to_string());
    if let Some(next) = page.next_offset {
        view.metadata.insert("next_offset".into(), next.to_string());
    }

    Ok(ToolPayloadExecution::new(output, view))
}

fn open_file(
    input: &ReadToolInput,
    target: &Path,
    capability: Option<&crate::fs_broker::FileCapability>,
) -> Result<File, ToolError> {
    let file = match capability {
        Some(capability) => capability.open_regular(),
        None => crate::fs_broker::open_regular_file(target).map(Some),
    };
    match file {
        Ok(Some(file)) => Ok(file),
        Ok(None) => Err(missing_file(input)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Err(missing_file(input)),
        Err(error) => Err(error.into()),
    }
}

fn missing_file(input: &ReadToolInput) -> ToolError {
    ToolError::invalid_field(
        "file_path",
        agena_failure::FieldIssueKind::NotFound,
        format!("read target does not exist: {}", input.file_path),
    )
}

fn read_prefix(file: &mut File, limit: usize) -> Result<Vec<u8>, ToolError> {
    let mut bytes = Vec::with_capacity(limit + 3);
    (&mut *file).take(limit as u64).read_to_end(&mut bytes)?;
    if let Err(error) = std::str::from_utf8(&bytes)
        && error.error_len().is_none()
    {
        let start = error.valid_up_to();
        let scalar_width = match bytes[start] {
            0xc2..=0xdf => 2,
            0xe0..=0xef => 3,
            0xf0..=0xf4 => 4,
            _ => unreachable!("UTF-8 validator identified an incomplete scalar"),
        };
        let needed = start + scalar_width - bytes.len();
        file.take(needed as u64).read_to_end(&mut bytes)?;
    }
    Ok(bytes)
}

fn parse_offset(value: Option<u32>) -> usize {
    value
        .and_then(|v| usize::try_from(v).ok())
        .filter(|v| *v > 0)
        .unwrap_or(DEFAULT_OFFSET)
}

fn parse_limit(value: Option<u32>) -> usize {
    value
        .and_then(|v| usize::try_from(v).ok())
        .filter(|v| *v > 0)
        .unwrap_or(DEFAULT_LIMIT)
        .min(DEFAULT_LIMIT)
}

fn read_directory_listing(
    dir: &cap_std::fs::Dir,
    path: &Path,
    offset: usize,
    limit: usize,
    access: &agena_tool::path_filter::PathPredicate,
    cancel: Option<&tokio_util::sync::CancellationToken>,
) -> Result<(String, Option<usize>, usize, Option<&'static str>), ToolError> {
    let mut entries = Vec::new();
    let mut boundary = None;
    let started = std::time::Instant::now();
    for (entry_index, entry) in dir.entries()?.enumerate() {
        if cancel.is_some_and(|token| token.is_cancelled()) {
            return Err(ToolError::Cancelled);
        }
        if entry_index >= MAX_DIRECTORY_ENTRIES {
            boundary = Some("entry_limit");
            break;
        }
        if started.elapsed().saturating_sub(access.waited()) >= std::time::Duration::from_secs(5) {
            boundary = Some("deadline");
            break;
        }
        let entry = entry?;
        let child = path.join(entry.file_name());
        if !access.allows(&child) {
            break;
        }
        let mut name = entry.file_name().to_string_lossy().into_owned();
        if entry.file_type()?.is_dir() {
            name.push('/');
        }
        entries.push(name);
    }

    entries.sort();

    if entries.is_empty() || (boundary.is_some() && offset > entries.len()) {
        return Ok((String::new(), None, entries.len(), boundary));
    }

    if offset > entries.len() {
        return Err(ToolError::invalid_field(
            "offset",
            agena_failure::FieldIssueKind::OutOfRange,
            format!(
                "read offset {} exceeds directory entry count {}",
                offset,
                entries.len()
            ),
        ));
    }

    let start = offset - 1;
    let end = min(start + limit, entries.len());
    let preview = entries[start..end].join("\n");
    let next_offset = (end < entries.len()).then_some(end + 1);
    Ok((preview, next_offset, entries.len(), boundary))
}

fn truncate_line_chars(input: &str) -> String {
    let mut iter = input.chars();
    let mut out = String::new();
    for _ in 0..MAX_LINE_CHARS {
        let Some(ch) = iter.next() else {
            return out;
        };
        out.push(ch);
    }

    if iter.next().is_some() {
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directory_read_checks_each_child_before_returning_a_listing() {
        let fixture = tempfile::tempdir().unwrap();
        let workspace = fixture.path().canonicalize().unwrap();
        let denied = workspace.join("private");
        std::fs::write(&denied, "private").unwrap();
        let executor = ToolExecutor::new(
            &workspace,
            crate::authorization::ExecutionPrincipal::new(
                crate::permission::PermissionPolicy::allow_all(),
                crate::permission::ToolPermissionPolicy::allow_all(),
            ),
            agena_plugin_host::PluginHost::new_empty(),
            None,
            None,
        )
        .with_permission_config(
            &serde_json::from_value(serde_json::json!({
                "path":{"workspace":"readonly", "rules":{"<workspace>/private":"deny"}}
            }))
            .unwrap(),
        );
        let input: ReadToolInput =
            serde_json::from_value(serde_json::json!({"file_path": workspace})).unwrap();
        let error = execute(&executor, &input).unwrap_err();
        assert!(matches!(error, ToolError::PolicyDenied(denial) if matches!(
            &denial.action, agena_domain::PermissionAction::PathAccess { target_path, .. } if target_path.ends_with("/private")
        )));
    }

    #[test]
    fn auto_detection_reads_through_a_scalar_split_at_eight_kib() {
        let mut file = tempfile::tempfile().unwrap();
        use std::io::Write as _;
        let text = format!("{}🙂", "a".repeat(AUTO_DETECT_BYTES - 1));
        file.write_all(text.as_bytes()).unwrap();
        file.rewind().unwrap();
        let prefix = read_prefix(&mut file, AUTO_DETECT_BYTES).unwrap();
        assert_eq!(prefix, text.as_bytes());
        assert!(!file_attachment::should_attach_in_read_auto(
            Path::new("test.txt"),
            &prefix
        ));
    }
}
