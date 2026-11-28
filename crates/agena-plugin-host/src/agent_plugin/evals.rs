//! Discover and run Claude Code `evals/` suites against Agena's prompt evaluator.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

use agena_plugin_sdk::{
    ApplicableSessions, HostClient, PluginError, Result, SessionKind, ToolContract, ToolDefinition,
    ToolDocs, ToolInvokeInput, ToolInvokeOutput, ToolTag,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{MAX_COMPONENT_ENTRIES, Manifest, package_path, read_package_bytes};

pub(super) const TOOL_NAME: &str = "eval";
const MAX_EVAL_FILE_BYTES: u64 = 2 * 1024 * 1024;
const DEFAULT_MAX_CASES: usize = 50;
const HARD_MAX_CASES: usize = 200;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvalCase {
    pub id: String,
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub contains: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub not_contains: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub regex: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_chars: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvalSuite {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub source: String,
    pub cases: Vec<EvalCase>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawEvalCase {
    #[serde(default)]
    id: Option<String>,
    #[serde(alias = "input", alias = "query")]
    prompt: String,
    #[serde(default)]
    system: Option<String>,
    #[serde(default, alias = "expectedOutput", alias = "expected_output")]
    expected: Option<String>,
    #[serde(default, alias = "mustContain", alias = "must_contain")]
    contains: Vec<String>,
    #[serde(default, alias = "not_contains", alias = "mustNotContain", alias = "must_not_contain")]
    not_contains: Vec<String>,
    #[serde(default, alias = "pattern")]
    regex: Option<String>,
    #[serde(default, alias = "max_chars")]
    max_chars: Option<usize>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawEvalSuiteObject {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default, alias = "evals", alias = "tests")]
    cases: Vec<RawEvalCase>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct EvalToolInput {
    action: String,
    #[serde(default)]
    suite: Option<String>,
    #[serde(default, alias = "case_id")]
    case_id: Option<String>,
    #[serde(default, alias = "max_cases")]
    max_cases: Option<usize>,
}

pub(super) fn discover(
    root: &Path,
    manifest: &Manifest,
    watch_paths: &mut BTreeSet<PathBuf>,
    diagnostics: &mut Vec<String>,
) -> BTreeMap<String, EvalSuite> {
    let mut suites = BTreeMap::new();
    let mut seen_paths = BTreeSet::new();

    if let Ok(default_dir) = package_path(root, Path::new("evals")) {
        watch_paths.insert(default_dir.clone());
        if default_dir.is_dir() {
            discover_path(
                root,
                &default_dir,
                watch_paths,
                &mut seen_paths,
                &mut suites,
                diagnostics,
            );
        }
    }

    for source_value in [
        manifest.document.get("evals"),
        manifest
            .document
            .get("experimental")
            .and_then(|value| value.get("evals")),
    ]
    .into_iter()
    .flatten()
    {
        discover_manifest_value(
            root,
            source_value,
            watch_paths,
            &mut seen_paths,
            &mut suites,
            diagnostics,
        );
    }

    suites
}

fn discover_manifest_value(
    root: &Path,
    value: &Value,
    watch_paths: &mut BTreeSet<PathBuf>,
    seen_paths: &mut BTreeSet<PathBuf>,
    suites: &mut BTreeMap<String, EvalSuite>,
    diagnostics: &mut Vec<String>,
) {
    match value {
        Value::String(relative) => match package_path(root, Path::new(relative)) {
            Ok(path) => {
                watch_paths.insert(path.clone());
                discover_path(root, &path, watch_paths, seen_paths, suites, diagnostics);
            }
            Err(error) => diagnostics.push(format!("evals: {error}")),
        },
        Value::Array(items) => {
            for item in items {
                discover_manifest_value(root, item, watch_paths, seen_paths, suites, diagnostics);
            }
        }
        Value::Object(_) => {
            if let Ok(raw) = serde_json::from_value::<RawEvalSuiteObject>(value.clone())
                && !raw.cases.is_empty()
            {
                let name = raw
                    .name
                    .filter(|name| !name.trim().is_empty())
                    .unwrap_or_else(|| "default".into());
                if let Some(suite) = build_suite(name, raw.description, "manifest.evals".into(), raw.cases, diagnostics) {
                    suites.entry(suite.name.clone()).or_insert(suite);
                }
            }
        }
        _ => diagnostics.push("evals: expected path string, array, or suite object".into()),
    }
}

fn discover_path(
    root: &Path,
    path: &Path,
    watch_paths: &mut BTreeSet<PathBuf>,
    seen_paths: &mut BTreeSet<PathBuf>,
    suites: &mut BTreeMap<String, EvalSuite>,
    diagnostics: &mut Vec<String>,
) {
    if !seen_paths.insert(path.to_path_buf()) {
        return;
    }
    if path.is_dir() {
        let mut stack = vec![path.to_path_buf()];
        let mut visited_entries = 0usize;
        while let Some(dir) = stack.pop() {
            watch_paths.insert(dir.clone());
            let entries = match std::fs::read_dir(&dir) {
                Ok(entries) => {
                    let mut paths = Vec::new();
                    for entry in entries.flatten() {
                        let candidate = entry.path();
                        let relative = candidate.strip_prefix(root).unwrap_or(&candidate);
                        match package_path(root, relative) {
                            Ok(safe) => paths.push(safe),
                            Err(error) => diagnostics.push(error),
                        }
                    }
                    paths.sort();
                    paths
                }
                Err(error) => {
                    diagnostics.push(format!("evals directory {}: {error}", dir.display()));
                    continue;
                }
            };
            for entry in entries {
                visited_entries += 1;
                if visited_entries > MAX_COMPONENT_ENTRIES {
                    diagnostics.push("evals: entry limit exceeded".into());
                    return;
                }
                if entry.is_dir() {
                    stack.push(entry);
                } else if is_eval_file(&entry) {
                    watch_paths.insert(entry.clone());
                    load_eval_file(root, &entry, suites, diagnostics);
                }
            }
        }
    } else if path.is_file() && is_eval_file(path) {
        load_eval_file(root, path, suites, diagnostics);
    }
}

fn is_eval_file(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "json" | "jsonl" | "yaml" | "yml"
            )
        })
}

fn load_eval_file(
    root: &Path,
    path: &Path,
    suites: &mut BTreeMap<String, EvalSuite>,
    diagnostics: &mut Vec<String>,
) {
    let relative = path
        .strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/");
    let default_name = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .filter(|stem| !stem.trim().is_empty())
        .unwrap_or("suite")
        .to_owned();
    let relative_path = path.strip_prefix(root).unwrap_or(path);
    let bytes = match read_package_bytes(root, relative_path, MAX_EVAL_FILE_BYTES) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return,
        Err(error) => {
            diagnostics.push(format!("{relative}: {error}"));
            return;
        }
    };
    let ext = path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if ext == "jsonl" {
        let Ok(text) = std::str::from_utf8(&bytes) else {
            diagnostics.push(format!("{relative}: eval JSONL must be valid UTF-8"));
            return;
        };
        let mut raw_cases = Vec::new();
        for (line_no, line) in text.lines().enumerate() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            match serde_json::from_str::<RawEvalCase>(trimmed) {
                Ok(case) => raw_cases.push(case),
                Err(error) => {
                    diagnostics.push(format!("{relative}:{}: invalid eval case: {error}", line_no + 1));
                }
            }
        }
        if let Some(suite) = build_suite(default_name, None, relative, raw_cases, diagnostics) {
            suites.entry(suite.name.clone()).or_insert(suite);
        }
        return;
    }

    let document: Value = if ext == "json" {
        match serde_json::from_slice(&bytes) {
            Ok(value) => value,
            Err(error) => {
                diagnostics.push(format!("{relative}: invalid eval JSON: {error}"));
                return;
            }
        }
    } else {
        match serde_yaml::from_slice::<Value>(&bytes) {
            Ok(value) => value,
            Err(error) => {
                diagnostics.push(format!("{relative}: invalid eval YAML: {error}"));
                return;
            }
        }
    };

    match document {
        Value::Array(_) => match serde_json::from_value::<Vec<RawEvalCase>>(document) {
            Ok(cases) => {
                if let Some(suite) = build_suite(default_name, None, relative, cases, diagnostics) {
                    suites.entry(suite.name.clone()).or_insert(suite);
                }
            }
            Err(error) => diagnostics.push(format!("{relative}: invalid eval cases array: {error}")),
        },
        Value::Object(_) => match serde_json::from_value::<RawEvalSuiteObject>(document) {
            Ok(raw) => {
                let name = raw
                    .name
                    .filter(|name| !name.trim().is_empty())
                    .unwrap_or(default_name);
                if let Some(suite) = build_suite(name, raw.description, relative, raw.cases, diagnostics) {
                    suites.entry(suite.name.clone()).or_insert(suite);
                }
            }
            Err(error) => diagnostics.push(format!("{relative}: invalid eval suite object: {error}")),
        },
        _ => diagnostics.push(format!("{relative}: eval file must contain an object or array")),
    }
}

fn build_suite(
    name: String,
    description: Option<String>,
    source: String,
    raw_cases: Vec<RawEvalCase>,
    diagnostics: &mut Vec<String>,
) -> Option<EvalSuite> {
    let mut cases = Vec::new();
    for (index, raw) in raw_cases.into_iter().enumerate() {
        let id = raw
            .id
            .map(|id| id.trim().to_owned())
            .filter(|id| !id.is_empty())
            .unwrap_or_else(|| format!("case-{}", index + 1));
        if raw.prompt.trim().is_empty() {
            diagnostics.push(format!("{source} ({id}): eval prompt must not be empty"));
            continue;
        }
        if let Some(pattern) = &raw.regex
            && let Err(error) = regex::Regex::new(pattern)
        {
            diagnostics.push(format!("{source} ({id}): invalid regex {pattern:?}: {error}"));
            continue;
        }
        cases.push(EvalCase {
            id,
            prompt: raw.prompt,
            system: raw.system.filter(|s| !s.trim().is_empty()),
            expected: raw.expected,
            contains: raw.contains,
            not_contains: raw.not_contains,
            regex: raw.regex,
            max_chars: raw.max_chars,
        });
    }
    if cases.is_empty() {
        return None;
    }
    Some(EvalSuite {
        name,
        description: description.filter(|d| !d.trim().is_empty()),
        source,
        cases,
    })
}

pub(super) fn tool(suites: &BTreeMap<String, EvalSuite>) -> ToolDefinition {
    let suite_names: Vec<&String> = suites.keys().collect();
    let help = suites
        .values()
        .map(|suite| {
            let desc = suite.description.as_deref().unwrap_or(&suite.source);
            format!("- {} ({} cases): {}", suite.name, suite.cases.len(), desc)
        })
        .collect::<Vec<_>>()
        .join("\n");
    ToolDefinition {
        name: TOOL_NAME.into(),
        contract: ToolContract {
            input_schema: json!({
                "type": "object",
                "required": ["action"],
                "additionalProperties": false,
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["list", "run"],
                        "description": "List discovered eval suites or run assertions against Agena's prompt evaluator."
                    },
                    "suite": {
                        "type": "string",
                        "enum": suite_names,
                        "description": "Suite name to run. Omit to run all discovered suites."
                    },
                    "caseId": {
                        "type": "string",
                        "description": "Optional case identifier filter when action is 'run'."
                    },
                    "maxCases": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": HARD_MAX_CASES,
                        "description": "Maximum number of cases to execute in one invocation."
                    }
                }
            }),
            output_schema: Value::Null,
        },
        docs: ToolDocs {
            summary: Some("List or run imported Claude Code eval suites.".into()),
            help: Some(help),
            ..Default::default()
        },
        runtime: Default::default(),
        tags: vec![ToolTag::Agent, ToolTag::Execute],
        applies_to: ApplicableSessions::only(SessionKind::Project),
    }
}

pub(super) async fn invoke(
    suites: &BTreeMap<String, EvalSuite>,
    host: &dyn HostClient,
    input: ToolInvokeInput,
) -> Result<ToolInvokeOutput> {
    if input.context().is_global() || input.session_id <= 0 {
        return Err(PluginError::invalid_params(
            "eval suites require a project session",
        ));
    }
    let request: EvalToolInput = serde_json::from_value(input.input)
        .map_err(|error| PluginError::invalid_params_error(&error))?;
    match request.action.as_str() {
        "list" => {
            let payload = json!({
                "suites": suites.values().map(|suite| json!({
                    "name": suite.name,
                    "description": suite.description,
                    "source": suite.source,
                    "caseCount": suite.cases.len(),
                    "caseIds": suite.cases.iter().map(|c| &c.id).collect::<Vec<_>>(),
                })).collect::<Vec<_>>()
            });
            let text = serde_json::to_string_pretty(&payload)
                .map_err(|error| PluginError::internal_error(&error))?;
            let mut output = ToolInvokeOutput::text(text);
            output.payload = Some(payload);
            Ok(output)
        }
        "run" => {
            let selected: Vec<&EvalSuite> = match request.suite.as_deref() {
                Some(name) => {
                    let suite = suites
                        .get(name)
                        .ok_or_else(|| PluginError::invalid_params(format!("unknown eval suite {name:?}")))?;
                    vec![suite]
                }
                None => suites.values().collect(),
            };
            let max_cases = request
                .max_cases
                .unwrap_or(DEFAULT_MAX_CASES)
                .clamp(1, HARD_MAX_CASES);
            let mut executed = 0usize;
            let mut total_passed = 0usize;
            let mut total_failed = 0usize;
            let mut suite_reports = Vec::new();
            for suite in selected {
                let mut case_reports = Vec::new();
                let mut suite_passed = 0usize;
                let mut suite_failed = 0usize;
                for case in &suite.cases {
                    if let Some(target_case) = request.case_id.as_deref()
                        && case.id != target_case
                    {
                        continue;
                    }
                    if executed >= max_cases {
                        break;
                    }
                    executed += 1;
                    let prompt = match &case.system {
                        Some(system) => format!("{system}\n\n{}", case.prompt),
                        None => case.prompt.clone(),
                    };
                    let output = host.evaluate_imported_plugin_prompt(prompt).await?;
                    let failures = evaluate_case(case, &output);
                    let passed = failures.is_empty();
                    if passed {
                        suite_passed += 1;
                        total_passed += 1;
                    } else {
                        suite_failed += 1;
                        total_failed += 1;
                    }
                    let preview_end = output.floor_char_boundary(output.len().min(512));
                    case_reports.push(json!({
                        "id": case.id,
                        "passed": passed,
                        "failures": failures,
                        "outputPreview": &output[..preview_end],
                    }));
                }
                suite_reports.push(json!({
                    "suite": suite.name,
                    "passed": suite_passed,
                    "failed": suite_failed,
                    "total": suite_passed + suite_failed,
                    "cases": case_reports,
                }));
            }
            let payload = json!({
                "passed": total_passed,
                "failed": total_failed,
                "total": total_passed + total_failed,
                "suites": suite_reports,
            });
            let text = serde_json::to_string_pretty(&payload)
                .map_err(|error| PluginError::internal_error(&error))?;
            let mut output = ToolInvokeOutput::text(text);
            output.payload = Some(payload);
            Ok(output)
        }
        other => Err(PluginError::invalid_params(format!(
            "unsupported eval action {other:?}; expected 'list' or 'run'"
        ))),
    }
}

pub(crate) fn evaluate_case(case: &EvalCase, output: &str) -> Vec<String> {
    let mut failures = Vec::new();
    if let Some(expected) = &case.expected
        && output.trim() != expected.trim()
    {
        failures.push(format!(
            "expected exact output {:?}, got {:?}",
            expected.trim(),
            output.trim()
        ));
    }
    for needle in &case.contains {
        if !output.contains(needle) {
            failures.push(format!("output did not contain {needle:?}"));
        }
    }
    for forbidden in &case.not_contains {
        if output.contains(forbidden) {
            failures.push(format!("output contained forbidden substring {forbidden:?}"));
        }
    }
    if let Some(pattern) = &case.regex {
        match regex::Regex::new(pattern) {
            Ok(re) => {
                if !re.is_match(output) {
                    failures.push(format!("output did not match regex {pattern:?}"));
                }
            }
            Err(error) => failures.push(format!("invalid regex {pattern:?}: {error}")),
        }
    }
    if let Some(limit) = case.max_chars {
        let len = output.chars().count();
        if len > limit {
            failures.push(format!("output length {len} exceeded max_chars {limit}"));
        }
    }
    failures
}
