use std::path::Path;

use agena_domain::text::truncate_utf8_prefix;
use agena_lsp::DiagnosticReport;
use agena_lsp::lsp_types::{
    Diagnostic, DiagnosticSeverity, NumberOrString, Position, Range, SymbolKind, Uri,
};
use serde::{Deserialize, Serialize};

use super::ToolExecutor;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
/// Origin metadata identifying the LSP server and workspace root that produced a result.
pub struct LspSource {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub server: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub source_revision: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub document_version: Option<i32>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub position_encoding: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
/// Resolved target file location returned by an LSP navigation query.
pub struct LspTarget {
    pub uri: String,
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub range: Option<Range>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selection_range: Option<Range>,
}

impl LspTarget {
    pub(super) fn new(
        executor: &ToolExecutor,
        approved_document: &Path,
        uri: &Uri,
        range: Option<Range>,
        selection_range: Option<Range>,
    ) -> Option<Self> {
        let url = url::Url::parse(uri.as_str()).ok()?;
        let path = if url.scheme() == "file" {
            let path = url.to_file_path().ok()?;
            let actual = crate::canonicalize_mutation_path(&path);
            let permissions = executor.sandbox_permission_snapshot();
            use agena_domain::{AccessKind, PermissionDecision};
            let lexical = permissions.authorize_path_access(AccessKind::Read, &path);
            let resolved = permissions.authorize_path_access(AccessKind::Read, &actual);
            if matches!(lexical, PermissionDecision::Deny { .. })
                || matches!(resolved, PermissionDecision::Deny { .. })
            {
                return None;
            }
            let allowed = (matches!(lexical, PermissionDecision::Allow)
                && matches!(resolved, PermissionDecision::Allow))
                || (actual == approved_document
                    && executor
                        .authorize_sandbox_paths(std::slice::from_ref(&actual), &[])
                        .is_ok());
            if !allowed {
                return None;
            }
            executor.display_path(&path)
        } else {
            uri.to_string()
        };
        Some(Self {
            uri: uri.to_string(),
            path,
            range,
            selection_range,
        })
    }

    pub(super) fn label(&self) -> String {
        let Some(range) = self.selection_range.or(self.range) else {
            return self.path.clone();
        };
        let file_path = url::Url::parse(&self.uri)
            .ok()
            .and_then(|uri| uri.to_file_path().ok());
        let path = file_path.as_deref().map(Path::to_string_lossy);
        position_label(path.as_deref().unwrap_or(&self.path), range.start)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
/// Aggregated locations result returned by definition, reference, or implementation queries.
pub struct LspLocationsResult {
    pub locations: Vec<String>,
    pub targets: Vec<LspTarget>,
    pub total_locations: usize,
    pub truncated: bool,
    #[serde(flatten)]
    pub source: LspSource,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
/// Hover documentation result returned by an LSP `textDocument/hover` query.
pub struct LspHoverResult {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub contents: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub range: Option<Range>,
    pub truncated: bool,
    #[serde(flatten)]
    pub source: LspSource,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
/// Single language-server diagnostic entry with source range, severity, and message.
pub struct LspDiagnostic {
    pub range: Range,
    pub severity: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<NumberOrString>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
/// Diagnostic collection returned for a file by an LSP diagnostics query.
pub struct LspDiagnosticResult {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub file: String,
    pub entries: Vec<String>,
    pub diagnostics: Vec<LspDiagnostic>,
    pub total_diagnostics: usize,
    pub truncated: bool,
    pub state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reported_version: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(flatten)]
    pub source: LspSource,
}

impl LspDiagnosticResult {
    pub(super) fn from_report(
        file: String,
        report: DiagnosticReport,
        source: LspSource,
        budget: usize,
    ) -> Self {
        let mut result = Self {
            file,
            state: report.state.into(),
            total_diagnostics: report.total,
            truncated: report.truncated,
            reported_version: report.reported_version,
            source,
            ..Self::default()
        };
        let mut remaining = budget;
        for diagnostic in report.diagnostics {
            let mut item = LspDiagnostic::from(diagnostic);
            let message = truncate_utf8_prefix(&item.message, budget / 4);
            if message.truncated {
                item.message.truncate(message.retained_bytes);
                result.truncated = true;
            }
            let label = format!(
                "{} [{}] {}",
                position_label(&result.file, item.range.start),
                item.severity,
                item.message,
            );
            if !take_budget(&mut remaining, &item) {
                result.truncated = true;
                break;
            }
            result.diagnostics.push(item);
            result.entries.push(label);
        }
        result
    }
}

impl From<Diagnostic> for LspDiagnostic {
    fn from(diagnostic: Diagnostic) -> Self {
        let severity = match diagnostic.severity {
            Some(DiagnosticSeverity::ERROR) => "error",
            Some(DiagnosticSeverity::WARNING) => "warning",
            Some(DiagnosticSeverity::INFORMATION) => "info",
            Some(DiagnosticSeverity::HINT) => "hint",
            _ => "note",
        };
        Self {
            range: diagnostic.range,
            severity: severity.into(),
            message: diagnostic.message.trim().to_owned(),
            code: diagnostic.code,
            source: diagnostic.source,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
/// Document or workspace symbol entry returned by an LSP symbol query.
pub struct LspSymbol {
    pub name: String,
    pub kind: SymbolKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub container: Option<String>,
    #[serde(flatten)]
    pub target: LspTarget,
}

pub(super) fn position_label(path: &str, position: Position) -> String {
    format!(
        "{}:{}:{}",
        path,
        u64::from(position.line) + 1,
        u64::from(position.character) + 1
    )
}

pub(in crate::tool) fn preview(text: &str, bytes: usize) -> &str {
    truncate_utf8_prefix(text, bytes).text
}

pub(super) fn take_budget(remaining: &mut usize, item: &impl Serialize) -> bool {
    let bytes = serde_json::to_vec(item)
        .expect("LSP display values serialize")
        .len();
    if let Some(next) = remaining.checked_sub(bytes) {
        *remaining = next;
        true
    } else {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tool::human_view::BuiltinHumanRenderer;
    use agena_domain::{RawOutput, ViewBlock};
    use agena_tool::{RenderContext, ToolHumanRenderer};

    #[test]
    fn current_diagnostics_omitted_by_the_budget_are_not_reported_as_clean() {
        let diagnostic = Diagnostic {
            message: "界".repeat(100),
            code: Some(NumberOrString::String("long-code".repeat(100))),
            ..Diagnostic::default()
        };
        let result = LspDiagnosticResult::from_report(
            "sample.rs".into(),
            DiagnosticReport {
                expected_version: 1,
                reported_version: Some(1),
                state: "current",
                diagnostics: vec![diagnostic],
                total: 1,
                truncated: false,
            },
            LspSource::default(),
            128,
        );
        assert!(result.entries.is_empty());
        assert!(result.diagnostics.is_empty());
        assert_eq!(result.total_diagnostics, 1);
        assert!(result.truncated);

        let raw = RawOutput {
            payload: Some(serde_json::to_value(result).unwrap()),
            ..Default::default()
        };
        let blocks = BuiltinHumanRenderer::new("lsp.diagnostics")
            .render_human(&RenderContext::default(), &raw)
            .unwrap();
        let text = blocks
            .iter()
            .filter_map(ViewBlock::text_value)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("Diagnostics truncated. Showing 0 of 1."));
        assert!(!text.contains("No diagnostics"));
    }
}
