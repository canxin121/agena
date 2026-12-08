use std::ops::Range;

pub(crate) struct DiffPatch {
    pub source: String,
    pub files: Vec<DiffFile>,
}

impl DiffPatch {
    /// Parses unified diff text into a structured `DiffPatch`.
    pub fn parse(text: &str) -> Self {
        let source = crate::sanitize_terminal_text(text);
        let files = transcript_diff_files(&source);
        Self { source, files }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DiffRowKind {
    Context,
    Added,
    Removed,
    Hunk,
    Note,
}

#[derive(Debug)]
pub(crate) struct DiffRow {
    pub kind: DiffRowKind,
    pub text: Range<usize>,
    pub old_line: Option<usize>,
    pub new_line: Option<usize>,
}

#[derive(Debug, Default)]
pub(crate) struct DiffFile {
    pub change: Option<char>,
    pub path: String,
    pub old_path: String,
    pub additions: usize,
    pub deletions: usize,
    pub last_line: usize,
    pub rows: Vec<DiffRow>,
}

fn transcript_diff_files(diff: &str) -> Vec<DiffFile> {
    let mut files = Vec::new();
    let mut file = DiffFile::default();
    let (mut old_line, mut new_line) = (1, 1);
    let (mut old_left, mut new_left) = (0, 0);
    let mut legacy_hunk = false;
    let mut header_complete = false;
    let flush = |files: &mut Vec<DiffFile>, file: &mut DiffFile| {
        if file.change.is_none()
            && !file.old_path.is_empty()
            && !file.path.is_empty()
            && file.old_path != file.path
        {
            file.change = Some('R');
        }
        if !file.path.is_empty() || !file.old_path.is_empty() || !file.rows.is_empty() {
            files.push(std::mem::take(file));
        }
    };
    let path = |value: &str| {
        let value = value.split('\t').next().unwrap_or(value);
        value
            .strip_prefix("a/")
            .or_else(|| value.strip_prefix("b/"))
            .unwrap_or(value)
            .to_owned()
    };
    let mut offset = 0;
    for line in diff.split_inclusive('\n') {
        let raw = line.strip_suffix('\n').unwrap_or(line);
        let text = offset..offset + raw.len();
        offset += line.len();
        if raw.starts_with("diff --git ") {
            flush(&mut files, &mut file);
            file.path = raw
                .rsplit_once(" b/")
                .map(|(_, value)| value.to_owned())
                .unwrap_or_default();
            old_left = 0;
            new_left = 0;
            legacy_hunk = false;
            header_complete = false;
            continue;
        }
        if raw.starts_with("@@") {
            let mut fields = raw.split_whitespace().skip(1);
            let range = |field: Option<&str>| -> Option<(usize, usize)> {
                let value = field?.get(1..)?;
                let (start, count) = value.split_once(',').unwrap_or((value, "1"));
                Some((start.parse().ok()?, count.parse().ok()?))
            };
            if let (Some(old), Some(new)) = (range(fields.next()), range(fields.next())) {
                (old_line, old_left) = old;
                (new_line, new_left) = new;
                legacy_hunk = false;
            } else {
                old_line = 1;
                new_line = 1;
                legacy_hunk = true;
            }
            file.rows.push(DiffRow {
                kind: DiffRowKind::Hunk,
                text,
                old_line: None,
                new_line: None,
            });
            continue;
        }
        let in_hunk = legacy_hunk || old_left > 0 || new_left > 0;
        if !in_hunk && let Some(value) = raw.strip_prefix("--- ") {
            if !file.rows.is_empty() || header_complete {
                flush(&mut files, &mut file);
            }
            header_complete = false;
            if value == "/dev/null" {
                file.change = Some('A');
            }
            file.old_path = if value == "/dev/null" {
                String::new()
            } else {
                path(value)
            };
            continue;
        }
        if !in_hunk && let Some(value) = raw.strip_prefix("+++ ") {
            header_complete = true;
            if value == "/dev/null" {
                file.change = Some('D');
            }
            file.path = if value == "/dev/null" {
                file.old_path.clone()
            } else {
                path(value)
            };
            continue;
        }
        if raw.starts_with("new file mode ") {
            file.change = Some('A');
            continue;
        }
        if raw.starts_with("deleted file mode ") {
            file.change = Some('D');
            continue;
        }
        if let Some(value) = raw.strip_prefix("rename from ") {
            file.old_path = value.into();
            continue;
        }
        if let Some(value) = raw.strip_prefix("rename to ") {
            file.path = value.into();
            continue;
        }
        if in_hunk && matches!(raw.as_bytes().first(), Some(b' ' | b'+' | b'-')) {
            let kind = match raw.as_bytes()[0] {
                b'+' => DiffRowKind::Added,
                b'-' => DiffRowKind::Removed,
                _ => DiffRowKind::Context,
            };
            file.rows.push(DiffRow {
                kind,
                text: text.start + 1..text.end,
                old_line: (kind != DiffRowKind::Added).then_some(old_line),
                new_line: (kind != DiffRowKind::Removed).then_some(new_line),
            });
            if kind != DiffRowKind::Added {
                file.last_line = file.last_line.max(old_line);
                old_line = old_line.saturating_add(1);
                old_left = old_left.saturating_sub(1);
            }
            if kind != DiffRowKind::Removed {
                file.last_line = file.last_line.max(new_line);
                new_line = new_line.saturating_add(1);
                new_left = new_left.saturating_sub(1);
            }
            if kind == DiffRowKind::Added {
                file.additions += 1;
            }
            if kind == DiffRowKind::Removed {
                file.deletions += 1;
            }
            continue;
        }
        if !raw.is_empty()
            && ![
                "index ",
                "new file mode ",
                "deleted file mode ",
                "similarity index ",
            ]
            .iter()
            .any(|prefix| raw.starts_with(prefix))
        {
            file.rows.push(DiffRow {
                kind: DiffRowKind::Note,
                text,
                old_line: None,
                new_line: None,
            });
        }
    }
    flush(&mut files, &mut file);
    files
}
