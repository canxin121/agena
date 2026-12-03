use std::fmt::Write as _;

use agena_domain::text::{MarkerPlacement, truncate_utf8_with_marker};
use agena_skills::{SkillDiagnostic, SkillInstallCandidate, SkillValidation};

use super::*;

const DOCUMENT_BYTES: usize = 16 * 1024;
const DOCUMENT_JSON_BYTES: usize = 24 * 1024;
const CATALOG_BYTES: usize = 32 * 1024;
const FILE_BYTES: usize = 16 * 1024;
const DIAGNOSTIC_BYTES: usize = 8 * 1024;
const DIAGNOSTIC_ROWS: usize = 16;

pub(super) fn catalog(catalog: SkillCatalog, input: ListInput) -> SdkResult<ToolInvokeOutput> {
    let query = input.query.as_deref().unwrap_or_default();
    let query = query[..query.floor_char_boundary(query.len().min(4096))].to_lowercase();
    let skills = catalog
        .skills
        .into_iter()
        .filter(|skill| {
            input.scope.is_none_or(|scope| scope == skill.scope)
                && (input.include_inactive || (skill.enabled && skill.valid && !skill.shadowed))
                && (query.is_empty()
                    || format!("{} {}", skill.name, skill.description)
                        .to_lowercase()
                        .contains(&query))
        })
        .collect::<Vec<_>>();
    let total = skills.len();
    let limit = input.limit.unwrap_or(100).clamp(1, 200);
    let rows = page_rows(
        skills.into_iter().map(compact_summary),
        input.offset,
        limit,
        CATALOG_BYTES,
    );
    let diagnostics_total = catalog.diagnostics.len();
    let diagnostics = page_rows(
        catalog.diagnostics.into_iter().map(compact_diagnostic),
        input.diagnostics_offset,
        DIAGNOSTIC_ROWS,
        DIAGNOSTIC_BYTES,
    );
    let roots = page_rows(
        catalog.roots.into_iter().map(|mut root| {
            root.path = clipped(&root.path, 2048);
            root
        }),
        input.roots_offset,
        32,
        DIAGNOSTIC_BYTES,
    );

    let mut body = String::new();
    for row in &rows.items {
        let mut statuses = Vec::new();
        if !row.enabled {
            statuses.push("disabled");
        }
        if !row.valid {
            statuses.push("invalid");
        }
        if row.shadowed {
            statuses.push("shadowed");
        }
        let scope = match row.scope {
            SkillScope::Global => "global",
            SkillScope::Workspace => "workspace",
        };
        let _ = write!(body, "- {} · {scope}", row.name);
        if !statuses.is_empty() {
            let _ = write!(body, " · {}", statuses.join(", "));
        }
        let _ = writeln!(body, " · {}\n  {}", row.id, clipped(&row.description, 240));
    }
    if rows.items.is_empty() {
        body.push_str("No skills on this page.\n");
    }
    for diagnostic in &diagnostics.items {
        let _ = writeln!(body, "- {} · {}", diagnostic.path, diagnostic.message);
    }
    continuation(&mut body, "skills", "offset", &rows);
    continuation(&mut body, "diagnostics", "diagnostics_offset", &diagnostics);
    continuation(&mut body, "roots", "roots_offset", &roots);
    let payload = json!({
        "skills": rows.items, "total": total, "offset": input.offset, "limit": limit,
        "next_offset": rows.next, "diagnostics": diagnostics.items,
        "total_diagnostics": diagnostics_total, "diagnostics_offset": input.diagnostics_offset,
        "next_diagnostics_offset": diagnostics.next,
        "roots": roots.items, "roots_offset": input.roots_offset, "next_roots_offset": roots.next,
        "oversized_rows": rows.omitted + diagnostics.omitted + roots.omitted,
    });
    Ok(render(
        "Skill library",
        format!("{} of {total} skills", rows.items.len()),
        body,
        payload,
        false,
    ))
}

pub(super) fn detail(
    mut detail: SkillDetail,
    input: &GetInput,
    base_uri: Option<&str>,
) -> SdkResult<ToolInvokeOutput> {
    let document_size = detail.document.len();
    let offset = input.document_offset;
    if !detail.document.is_char_boundary(offset) {
        return Err(PluginError::invalid_params(
            "document_offset must be a UTF-8 boundary within the skill document",
        ));
    }
    let tail = &detail.document[offset..];
    let mut end = 0;
    let mut json_bytes = 0;
    for ch in tail.chars() {
        let next_end = end + ch.len_utf8();
        let cost = match ch {
            '"' | '\\' | '\n' | '\r' | '\t' | '\u{0008}' | '\u{000c}' => 2,
            ch if ch < ' ' => 6,
            ch => ch.len_utf8(),
        };
        if next_end > DOCUMENT_BYTES || json_bytes + cost > DOCUMENT_JSON_BYTES {
            break;
        }
        end = next_end;
        json_bytes += cost;
    }
    let next_document_offset = (offset + end < document_size).then_some(offset + end);
    detail.document = tail[..end].to_owned();
    let file_count = detail.files.len();
    let files = page_rows(
        std::mem::take(&mut detail.files).into_iter(),
        input.files_offset,
        48,
        FILE_BYTES,
    );
    let diagnostics_total = detail.summary.diagnostics.len();
    let diagnostics = page_rows(
        std::mem::take(&mut detail.summary.diagnostics)
            .into_iter()
            .map(|line| clipped(&line, 768)),
        input.diagnostics_offset,
        DIAGNOSTIC_ROWS,
        DIAGNOSTIC_BYTES,
    );
    detail.summary = compact_summary(detail.summary);
    let metadata_truncated = detail.metadata.as_ref().is_some_and(|metadata| {
        serde_json::to_vec(metadata).is_ok_and(|encoded| encoded.len() > 4096)
    });
    if metadata_truncated {
        detail.metadata = None;
    }
    let mut body = if let Some(uri) = base_uri {
        format!("Skill base URI {uri}\nLoad supporting files with skills.read_resource.\n\n")
    } else if !detail.summary.path.starts_with("plugin://") {
        let directory = Path::new(&detail.summary.path)
            .parent()
            .and_then(Path::to_str)
            .unwrap_or(&detail.summary.path);
        format!("Skill directory {directory}\nResolve relative references from this directory.\n\n")
    } else {
        String::new()
    };
    body.push_str(&detail.document);
    if let Some(next) = next_document_offset {
        let _ = writeln!(
            body,
            "\nContinue the instructions with document_offset={next}."
        );
    }
    if !files.items.is_empty() {
        body.push_str("\n\nResources\n");
        for file in &files.items {
            let _ = writeln!(body, "- {} ({} bytes)", file.path, file.size);
        }
    }
    if !diagnostics.items.is_empty() {
        body.push_str("\nDiagnostics\n");
        for line in &diagnostics.items {
            let _ = writeln!(body, "- {line}");
        }
    }
    continuation(&mut body, "resources", "files_offset", &files);
    continuation(&mut body, "diagnostics", "diagnostics_offset", &diagnostics);

    let title = format!("Skill · {}", detail.summary.name);
    let summary = if next_document_offset.is_some() || offset != 0 {
        format!(
            "Instructions · bytes {offset}–{} of {document_size}",
            offset + end
        )
    } else {
        format!("{file_count} supporting files")
    };
    detail.files = files.items;
    detail.summary.diagnostics = diagnostics.items;
    let mut payload = value(detail)?;
    payload["document_offset"] = json!(offset);
    payload["next_document_offset"] = json!(next_document_offset);
    payload["total_document_bytes"] = json!(document_size);
    payload["files_offset"] = json!(input.files_offset);
    payload["next_files_offset"] = json!(files.next);
    payload["total_files"] = json!(file_count);
    payload["diagnostics_offset"] = json!(input.diagnostics_offset);
    payload["next_diagnostics_offset"] = json!(diagnostics.next);
    payload["total_diagnostics"] = json!(diagnostics_total);
    payload["metadata_truncated"] = json!(metadata_truncated);
    payload["oversized_rows"] = json!(files.omitted + diagnostics.omitted);
    Ok(render(title, summary, body, payload, false))
}

pub(super) fn resource(resource: SkillResource) -> SdkResult<ToolInvokeOutput> {
    let payload = value(&resource)?;
    Ok(render(
        format!("Skill resource · {}", resource.path),
        format!("{} bytes", resource.content.len()),
        resource.content,
        payload,
        false,
    ))
}

pub(super) fn mutation(title: &str, payload: impl Serialize) -> SdkResult<ToolInvokeOutput> {
    let payload = value(payload)?;
    if let Some(installed) = payload["installed"].as_array() {
        let mut body = String::new();
        for skill in installed.iter().take(32) {
            let _ = writeln!(body, "- {} · {}", field(skill, "name"), field(skill, "id"));
        }
        if installed.len() > 32 {
            let _ = writeln!(
                body,
                "{} more installed skills in the receipt.",
                installed.len() - 32
            );
        }
        return Ok(render(
            title,
            format!("{} packages", installed.len()),
            body,
            payload,
            true,
        ));
    }
    let label = payload["name"]
        .as_str()
        .or_else(|| payload["path"].as_str())
        .or_else(|| payload["id"].as_str())
        .unwrap_or_default();
    let mut body = clipped(label, 1024);
    if let Some(id) = payload["id"].as_str().filter(|id| *id != label) {
        let _ = write!(body, "\nID {id}");
    }
    if let Some(revision) = payload["revision"].as_str() {
        let _ = write!(body, "\nRevision {revision}");
    }
    if let Some(enabled) = payload["enabled"].as_bool() {
        let _ = write!(body, "\n{}", if enabled { "Enabled" } else { "Disabled" });
    }
    Ok(render(title, clipped(label, 256), body, payload, true))
}

pub(super) fn validation(validation: SkillValidation) -> SdkResult<ToolInvokeOutput> {
    let summary = if validation.valid {
        "Valid SKILL.md"
    } else {
        "Validation failed"
    };
    let body = validation
        .errors
        .iter()
        .chain(&validation.warnings)
        .take(DIAGNOSTIC_ROWS)
        .map(|line| clipped(line, 768))
        .collect::<Vec<_>>()
        .join("\n");
    Ok(render(
        "Skill validation",
        summary,
        body,
        value(validation)?,
        false,
    ))
}

pub(super) fn preview(preview: SkillInstallPreview) -> SdkResult<ToolInvokeOutput> {
    let mut body = format!("Source revision {}\n", preview.revision);
    for candidate in preview.candidates.iter().take(48) {
        let SkillInstallCandidate {
            name,
            path,
            valid,
            conflict,
            ..
        } = candidate;
        let status = if !valid {
            "invalid"
        } else if *conflict {
            "existing destination"
        } else {
            "ready"
        };
        let _ = writeln!(
            body,
            "- {} · {} · {status}",
            clipped(name, 256),
            clipped(path, 512)
        );
    }
    if preview.candidates.len() > 48 {
        let _ = writeln!(
            body,
            "{} more candidates in the preview.",
            preview.candidates.len() - 48
        );
    }
    let summary = format!("{} candidates", preview.candidates.len());
    let mut payload = value(&preview)?;
    payload["source_revision"] = json!(preview.revision);
    Ok(render(
        "Skill installation preview",
        summary,
        body,
        payload,
        false,
    ))
}

struct Page<T> {
    items: Vec<T>,
    next: Option<usize>,
    omitted: usize,
}

fn page_rows<T: Serialize>(
    rows: impl Iterator<Item = T>,
    offset: usize,
    limit: usize,
    budget: usize,
) -> Page<T> {
    let mut page = Page {
        items: Vec::new(),
        next: None,
        omitted: 0,
    };
    let mut remaining = budget;
    for (index, row) in rows.enumerate().skip(offset) {
        let size = serde_json::to_vec(&row).map_or(usize::MAX, |bytes| bytes.len() + 1);
        if page.items.len() == limit || (size > remaining && !page.items.is_empty()) {
            page.next = Some(index);
            break;
        }
        if size > budget {
            page.omitted += 1;
            continue;
        }
        remaining -= size;
        page.items.push(row);
    }
    page
}

fn continuation<T>(body: &mut String, label: &str, field: &str, page: &Page<T>) {
    if let Some(next) = page.next {
        let _ = writeln!(body, "Continue {label} with {field}={next}.");
    }
    if page.omitted > 0 {
        let _ = writeln!(
            body,
            "{} {label} rows exceeded the display budget.",
            page.omitted
        );
    }
}

fn compact_summary(mut summary: SkillSummary) -> SkillSummary {
    summary.name = clipped(&summary.name, 256);
    summary.description = clipped(&summary.description, 1024);
    summary.path = clipped(&summary.path, 4096);
    summary.diagnostics.truncate(2);
    for diagnostic in &mut summary.diagnostics {
        *diagnostic = clipped(diagnostic, 384);
    }
    summary
}

fn compact_diagnostic(mut diagnostic: SkillDiagnostic) -> SkillDiagnostic {
    diagnostic.path = clipped(&diagnostic.path, 768);
    diagnostic.message = clipped(&diagnostic.message, 1024);
    diagnostic
}

fn clipped(text: &str, bytes: usize) -> String {
    truncate_utf8_with_marker(text, bytes, "…", MarkerPlacement::InsideBudget).text
}

fn field<'a>(value: &'a Value, name: &str) -> &'a str {
    value[name].as_str().unwrap_or_default()
}

fn value(value: impl Serialize) -> SdkResult<Value> {
    serde_json::to_value(value).map_err(|error| PluginError::internal_error(&error))
}

fn render(
    title: impl Into<String>,
    summary: impl Into<String>,
    body: String,
    payload: Value,
    changed: bool,
) -> ToolInvokeOutput {
    let metadata = if changed {
        BTreeMap::from([("agena.effect".to_owned(), "skill_catalog".to_owned())])
    } else {
        BTreeMap::new()
    };
    ToolInvokeOutput::from_parts(title, summary, body, Some(payload), metadata, Vec::new())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detail_pages_document_files_and_diagnostics_independently() {
        let document = "界".repeat(DOCUMENT_BYTES);
        let detail = SkillDetail {
            summary: SkillSummary {
                id: "skill-fixture".into(),
                name: "fixture".into(),
                description: "Fixture skill".into(),
                scope: SkillScope::Workspace,
                path: "fixture/SKILL.md".into(),
                editable: true,
                enabled: true,
                valid: false,
                shadowed: false,
                revision: "revision".into(),
                source: None,
                diagnostics: (0..40).map(|i| format!("Diagnostic {i}")).collect(),
                mcp: None,
            },
            document: document.clone(),
            metadata: None,
            files: (0..60)
                .map(|i| agena_skills::SkillFile {
                    path: format!("reference-{i}.txt"),
                    size: 1,
                })
                .collect(),
        };
        let mut input = GetInput {
            id: "skill-fixture".into(),
            document_offset: 0,
            files_offset: 0,
            diagnostics_offset: 0,
        };
        let page = super::detail(detail.clone(), &input, None)
            .unwrap()
            .payload
            .unwrap();
        input.document_offset = page["next_document_offset"].as_u64().unwrap() as usize;
        input.files_offset = page["next_files_offset"].as_u64().unwrap() as usize;
        input.diagnostics_offset = page["next_diagnostics_offset"].as_u64().unwrap() as usize;
        assert!(input.document_offset <= DOCUMENT_BYTES);
        assert!(document.is_char_boundary(input.document_offset));
        assert_eq!(input.files_offset, 48);
        assert_eq!(input.diagnostics_offset, DIAGNOSTIC_ROWS);
        let resumed = super::detail(detail, &input, None)
            .unwrap()
            .payload
            .unwrap();
        assert_eq!(resumed["files"][0]["path"], "reference-48.txt");
        assert_eq!(resumed["diagnostics"][0], "Diagnostic 16");
    }
}
