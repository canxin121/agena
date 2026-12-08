//! Resolve every change against the original file. Matching is exact and
//! line-oriented; ambiguous matches fail before the transaction commits.
use super::{Hunk, MAX_PATCH_FILE_BYTES, ToolError};
use similar::{ChangeTag, TextDiff};

fn body(line: &str) -> &str {
    line.strip_suffix('\n')
        .map(|s| s.strip_suffix('\r').unwrap_or(s))
        .unwrap_or(line)
}
fn ending(line: &str) -> &str {
    if line.ends_with("\r\n") {
        "\r\n"
    } else if line.ends_with('\n') {
        "\n"
    } else {
        ""
    }
}
pub(super) struct MatchBudget<'a> {
    remaining: usize,
    deadline: std::time::Instant,
    cancel: Option<&'a tokio_util::sync::CancellationToken>,
}

impl<'a> MatchBudget<'a> {
    /// Creates a new patch-matching budget with default byte/time bounds and an optional cancellation token.
    pub fn new(cancel: Option<&'a tokio_util::sync::CancellationToken>) -> Self {
        Self {
            remaining: 256 * 1024 * 1024,
            deadline: std::time::Instant::now() + std::time::Duration::from_secs(5),
            cancel,
        }
    }

    fn charge(&mut self, bytes: usize) -> Result<(), ToolError> {
        if self.cancel.is_some_and(|token| token.is_cancelled()) {
            return Err(ToolError::Cancelled);
        }
        if bytes > self.remaining || std::time::Instant::now() >= self.deadline {
            return Err(ToolError::invalid_patch(
                "patch hunk matching exceeded its work limit; add distinguishing context",
            ));
        }
        self.remaining -= bytes;
        Ok(())
    }
}

fn unique(
    values: impl Iterator<Item = usize>,
    label: &str,
    path: &str,
    mut matches: impl FnMut(usize) -> Result<bool, ToolError>,
) -> Result<usize, ToolError> {
    let mut found = None;
    for index in values {
        if matches(index)? && found.replace(index).is_some() {
            return Err(ToolError::invalid_patch(format!(
                "ambiguous {label} in {path}; include more exact context"
            )));
        }
    }
    found.ok_or_else(|| {
        ToolError::invalid_patch(format!("failed to locate {label} in target file: {path}"))
    })
}

pub(super) fn apply_hunks(
    path: &str,
    original: &str,
    hunks: &[Hunk],
    budget: &mut MatchBudget<'_>,
) -> Result<String, ToolError> {
    budget.charge(original.len())?;
    let mut offsets = vec![0];
    let mut end = 0;
    for line in original.split_inclusive('\n') {
        end += line.len();
        offsets.push(end);
    }
    let line_count = offsets.len() - 1;
    let line_at = |index| &original[offsets[index]..offsets[index + 1]];
    let default_eol = (0..line_count)
        .map(|index| ending(line_at(index)))
        .find(|eol| !eol.is_empty())
        .unwrap_or("\n");
    let mut cursor = 0;
    let mut copied = 0;
    let mut output = String::new();
    for (index, hunk) in hunks.iter().enumerate() {
        budget.charge(hunk.old.len() + hunk.new.len())?;
        for anchor in &hunk.contexts {
            cursor = unique(cursor..line_count, "context anchor", path, |i| {
                budget.charge(1 + line_at(i).len().min(anchor.len()))?;
                Ok(body(line_at(i)) == anchor)
            })? + 1;
        }
        let old: Vec<_> = hunk.old.lines().collect();
        let new: Vec<_> = hunk.new.lines().collect();
        let label = format!("update hunk {}", index + 1);
        let start = if old.is_empty() {
            if hunk.contexts.is_empty() {
                line_count
            } else {
                cursor
            }
        } else {
            unique(
                cursor..=line_count.saturating_sub(old.len()),
                &label,
                path,
                |start| {
                    let end = start.saturating_add(old.len());
                    budget.charge(1)?;
                    if end > line_count || (hunk.end_of_file && end != line_count) {
                        return Ok(false);
                    }
                    for (actual, expected) in (start..end).map(line_at).zip(&old) {
                        budget.charge(1 + actual.len().min(expected.len()))?;
                        if body(actual) != *expected {
                            return Ok(false);
                        }
                    }
                    Ok(true)
                },
            )?
        };
        let end = start + old.len();
        if hunk.end_of_file && end != line_count {
            return Err(ToolError::invalid_patch(
                "EOF hunk does not reach the end of the file",
            ));
        }
        if (hunk.old_no_newline && (end != line_count || original.ends_with('\n')))
            || (hunk.new_no_newline && end != line_count)
        {
            return Err(ToolError::invalid_patch(
                "no-newline marker does not describe a final file line",
            ));
        }
        let local_eol = (start..end)
            .map(|index| ending(line_at(index)))
            .find(|s| !s.is_empty())
            .unwrap_or(default_eol);
        let replacement_budget = new.iter().try_fold(0usize, |total, line| {
            total.checked_add(line.len() + local_eol.len())
        });
        if replacement_budget.is_none_or(|bytes| bytes as u64 > MAX_PATCH_FILE_BYTES) {
            return Err(ToolError::invalid_patch(
                "updated file exceeds the 16 MiB limit",
            ));
        }
        let mut replacement: Vec<String> = new
            .iter()
            .map(|line| format!("{line}{local_eol}"))
            .collect();
        // Equal/context lines retain their original line endings, including
        // mixed LF/CRLF files. Only genuinely inserted lines choose an ending.
        for change in TextDiff::configure()
            .deadline(budget.deadline)
            .diff_lines(&hunk.old, &hunk.new)
            .iter_all_changes()
        {
            if change.tag() == ChangeTag::Equal
                && let (Some(old_index), Some(new_index)) = (change.old_index(), change.new_index())
            {
                replacement[new_index] = line_at(start + old_index).to_owned();
            }
        }
        budget.charge(0)?;
        let no_final_newline = hunk.new_no_newline
            || (!hunk.old_no_newline && !original.is_empty() && !original.ends_with('\n'));
        let replacement_len = replacement.len();
        for (i, line) in replacement.iter_mut().enumerate() {
            if end == line_count && i + 1 == replacement_len && no_final_newline {
                let len = body(line).len();
                line.truncate(len);
            } else if !line.ends_with('\n') {
                line.push_str(local_eol);
            }
        }
        output.push_str(&original[copied..offsets[start]]);
        if old.is_empty()
            && start == line_count
            && !original.is_empty()
            && !original.ends_with('\n')
            && !replacement.is_empty()
        {
            output.push_str(local_eol);
        }
        for line in replacement {
            output.push_str(&line);
        }
        copied = offsets[end];
        cursor = end;
        if output.len().saturating_add(original.len() - copied) as u64 > MAX_PATCH_FILE_BYTES {
            return Err(ToolError::invalid_patch(
                "updated file exceeds the 16 MiB limit",
            ));
        }
    }
    output.push_str(&original[copied..]);
    Ok(output)
}
