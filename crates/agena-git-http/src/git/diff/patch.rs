use agena_domain::text::truncate_utf8_prefix_line_boundary;
use axum::{
    Json,
    extract::{Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

use super::super::exec::{GitCommandCapture, MAX_GIT_STREAM_BYTES, run_git_capture};
use super::super::{
    DirectoryQuery, abs_path, git_command_transport_error_response, git_strict_patch_validation,
    is_safe_repo_rel_path, map_git_failure, require_locked_directory, run_git, run_git_with_input,
};
use super::unified::{
    UnifiedDiffMeta, parse_unified_diff_meta, patch_paths_are_safe, validate_unified_patch_hunks,
};

#[derive(Debug, Deserialize)]
/// Query for a git diff.
pub struct GitDiffQuery {
    pub directory: Option<String>,
    pub path: Option<String>,
    #[serde(rename = "oldPath")]
    pub old_path: Option<String>,
    pub staged: Option<String>,
    #[serde(rename = "contextLines")]
    pub context_lines: Option<String>,
    #[serde(rename = "includeMeta")]
    pub include_meta: Option<String>,
    /// Optional preview budget; full Git editors retain the existing behavior.
    #[serde(rename = "maxBytes")]
    pub max_bytes: Option<usize>,
}

pub async fn git_diff(Query(q): Query<GitDiffQuery>) -> Response {
    let Some(dir_raw) = q.directory.as_deref() else {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "directory parameter is required"})),
        )
            .into_response();
    };
    let dir = match abs_path(dir_raw) {
        Ok(dir) => dir,
        Err(response) => return *response,
    };
    let Some(path) = q
        .path
        .as_deref()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    else {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "path parameter is required"})),
        )
            .into_response();
    };

    if !is_safe_repo_rel_path(path)
        || q.old_path
            .as_deref()
            .is_some_and(|p| !is_safe_repo_rel_path(p))
    {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "Invalid path", "code": "invalid_path"})),
        )
            .into_response();
    }

    let staged = q.staged.as_deref().map(|v| v == "true").unwrap_or(false);
    let context = q
        .context_lines
        .as_deref()
        .and_then(|v| v.parse::<i32>().ok())
        .unwrap_or(3)
        .clamp(0, 500) as u32;

    // Use the git CLI for patch output so the result is a valid unified diff.
    // (libgit2's line callbacks do not include +/-/space prefixes in `content()`.)
    let mut untracked = false;
    if !staged {
        let (c, o, error) = match run_git(
            &dir,
            &["ls-files", "--others", "--exclude-standard", "--", path],
        )
        .await
        {
            Ok(result) => result,
            Err(error) => {
                return git_command_transport_error_response(
                    "check whether Git diff target is untracked",
                    &error,
                    Some("git_diff_track_check_process_failed"),
                );
            }
        };
        if c == 0 {
            let listed = o
                .lines()
                .map(|l| l.trim())
                .any(|l| !l.is_empty() && l == path);
            untracked = listed;
        } else if let Some(response) = map_git_failure(c, &o, &error) {
            return response;
        }
    }

    let mut args: Vec<String> = Vec::new();
    args.push("diff".into());
    if staged {
        args.push("--cached".into());
    }
    args.push(format!("-U{}", context));
    if untracked {
        // `git diff` does not show content for untracked files; use --no-index to render
        // a patch against /dev/null.
        args.push("--no-index".into());
        args.push("--".into());
        args.push("/dev/null".into());
        args.push(path.to_string());
    } else {
        args.push("--".into());
        if let Some(old_path) = &q.old_path {
            args.push(old_path.clone());
        }
        args.push(path.to_string());
    }
    let args_ref: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
    let capture = match run_git_capture(&dir, &args_ref).await {
        Ok(result) => result,
        Err(error) => {
            return git_command_transport_error_response(
                "render Git file diff",
                &error,
                Some("git_diff_process_failed"),
            );
        }
    };

    // `git diff --no-index` returns 1 when differences exist. Treat that as success.
    let code = capture.code;
    let ok = code == 0 || (untracked && code == 1);
    if !ok {
        if let Some(resp) = map_git_failure(code, &capture.stdout, &capture.stderr) {
            return resp;
        }
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": capture.stderr.trim(), "code": "git_diff_failed"})),
        )
            .into_response();
    }

    let include_meta = q
        .include_meta
        .as_deref()
        .map(|value| {
            matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        })
        .unwrap_or(false);

    diff_response(&capture, q.max_bytes, include_meta)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct GitDiffResponse<'a> {
    diff: &'a str,
    truncated: bool,
    total_bytes: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    meta: Option<UnifiedDiffMeta>,
}

pub(in crate::git) fn preview_git_diff_capture(
    capture: &GitCommandCapture,
    max_bytes: Option<usize>,
) -> (&str, bool) {
    let mut limit = max_bytes.map_or(usize::MAX, |max| max.clamp(1024, MAX_GIT_STREAM_BYTES));
    if capture.stdout_truncated
        && let Some(last_newline) = capture.stdout.rfind('\n')
    {
        // The retained stream can end in the middle of a patch line.
        limit = limit.min(last_newline + 1);
    }
    let preview = truncate_utf8_prefix_line_boundary(&capture.stdout, limit, true);
    (preview.text, capture.stdout_truncated || preview.truncated)
}

pub(in crate::git) fn diff_response(
    capture: &GitCommandCapture,
    max_bytes: Option<usize>,
    include_meta: bool,
) -> Response {
    let (diff, truncated) = preview_git_diff_capture(capture, max_bytes);
    let meta = include_meta.then(|| {
        let mut parsed = parse_unified_diff_meta(diff);
        if truncated && let Some(last) = parsed.hunks.last_mut() {
            // A truncated diff can clip a hunk body or a trailing no-newline marker.
            last.patch_ready = false;
            last.patch.clear();
        }
        parsed
    });
    Json(GitDiffResponse {
        diff,
        truncated,
        total_bytes: capture.stdout_observed_bytes,
        meta,
    })
    .into_response()
}

#[cfg(test)]
mod diff_preview_tests {
    use super::*;

    async fn diff_json(response: Response) -> serde_json::Value {
        let bytes = axum::body::to_bytes(response.into_body(), 16 * 1024)
            .await
            .unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    #[tokio::test]
    async fn diff_reports_capture_and_preview_truncation_in_both_response_shapes() {
        let complete_line = format!("+{}\n", "界".repeat(320));
        let diff = format!("{complete_line}+{}🙂\n", "x".repeat(59));
        let mut capture = GitCommandCapture {
            code: 0,
            stdout_observed_bytes: diff.len(),
            stdout: diff,
            stderr: String::new(),
            stdout_truncated: false,
            stderr_truncated: false,
            stderr_observed_bytes: 0,
        };
        for include_meta in [false, true] {
            let full = diff_json(diff_response(&capture, None, include_meta)).await;
            assert_eq!(full["truncated"], false);
            assert_eq!(full["diff"], capture.stdout);
            assert_eq!(full.get("meta").is_some(), include_meta);

            let preview = diff_json(diff_response(&capture, Some(1024), include_meta)).await;
            assert_eq!(preview["truncated"], true);
            assert_eq!(preview["totalBytes"], capture.stdout_observed_bytes);
            assert_eq!(preview["diff"], complete_line);
        }

        capture.stdout_observed_bytes = MAX_GIT_STREAM_BYTES + 57;
        capture.stdout_truncated = true;
        capture.stdout.truncate(complete_line.len() + 3);
        for include_meta in [false, true] {
            let preview = diff_json(diff_response(&capture, None, include_meta)).await;
            assert_eq!(preview["truncated"], true);
            assert_eq!(preview["totalBytes"], MAX_GIT_STREAM_BYTES + 57);
            assert_eq!(preview["diff"], complete_line);
        }
    }

    #[tokio::test]
    async fn truncated_diff_marks_clipped_hunk_as_not_patch_ready() {
        let header =
            "diff --git a/demo.txt b/demo.txt\n--- a/demo.txt\n+++ b/demo.txt\n@@ -1,2 +1,2 @@\n";
        let first_line = format!("-{}\n", "a".repeat(950));
        let second_line = format!("+{}\n", "b".repeat(200));
        let diff = format!("{header}{first_line}{second_line}");
        let capture = GitCommandCapture {
            code: 0,
            stdout_observed_bytes: diff.len(),
            stdout: diff,
            stderr: String::new(),
            stdout_truncated: false,
            stderr_truncated: false,
            stderr_observed_bytes: 0,
        };
        let preview = diff_json(diff_response(&capture, Some(1024), true)).await;
        assert_eq!(preview["truncated"], true);
        let hunk = &preview["meta"]["hunks"][0];
        assert_eq!(hunk["patchReady"], false);
        assert_eq!(hunk["patch"], "");
    }
}

#[derive(Debug, Deserialize)]
/// Body of a patch application request.
pub struct GitApplyPatchBody {
    pub patch: Option<String>,
    pub mode: Option<String>,
    // Optional granularity hint from the client: "file" | "hunk" | "selected"
    pub target: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PatchTarget {
    File,
    Hunk,
    Selected,
}

#[derive(Debug, Clone, Copy)]
struct PatchMode {
    cached: bool,
    reverse: bool,
    three_way: bool,
    default_target: Option<PatchTarget>,
    strict_hunk_validation: bool,
}

fn parse_patch_target(value: Option<&str>) -> Result<Option<PatchTarget>, &'static str> {
    let Some(raw) = value.map(|v| v.trim()).filter(|v| !v.is_empty()) else {
        return Ok(None);
    };
    let t = raw.to_ascii_lowercase();
    let parsed = match t.as_str() {
        "file" => PatchTarget::File,
        "hunk" => PatchTarget::Hunk,
        "selected" | "range" | "selection" => PatchTarget::Selected,
        _ => return Err("invalid_patch_target"),
    };
    Ok(Some(parsed))
}

fn parse_patch_mode(mode: &str) -> Option<PatchMode> {
    let normalized = mode.trim().to_ascii_lowercase().replace('_', "-");
    match normalized.as_str() {
        "stage" => Some(PatchMode {
            cached: true,
            reverse: false,
            three_way: false,
            default_target: None,
            strict_hunk_validation: true,
        }),
        "stage-hunk" => Some(PatchMode {
            cached: true,
            reverse: false,
            three_way: false,
            default_target: Some(PatchTarget::Hunk),
            strict_hunk_validation: true,
        }),
        "stage-selected" | "stage-selection" | "stage-range" => Some(PatchMode {
            cached: true,
            reverse: false,
            three_way: false,
            default_target: Some(PatchTarget::Selected),
            strict_hunk_validation: true,
        }),
        "unstage" => Some(PatchMode {
            cached: true,
            reverse: true,
            three_way: false,
            default_target: None,
            strict_hunk_validation: true,
        }),
        "unstage-hunk" => Some(PatchMode {
            cached: true,
            reverse: true,
            three_way: false,
            default_target: Some(PatchTarget::Hunk),
            strict_hunk_validation: true,
        }),
        "unstage-selected" | "unstage-selection" | "unstage-range" => Some(PatchMode {
            cached: true,
            reverse: true,
            three_way: false,
            default_target: Some(PatchTarget::Selected),
            strict_hunk_validation: true,
        }),
        "discard" => Some(PatchMode {
            cached: false,
            reverse: true,
            three_way: false,
            default_target: None,
            strict_hunk_validation: true,
        }),
        "discard-hunk" => Some(PatchMode {
            cached: false,
            reverse: true,
            three_way: false,
            default_target: Some(PatchTarget::Hunk),
            strict_hunk_validation: true,
        }),
        "discard-selected" | "discard-selection" | "discard-range" => Some(PatchMode {
            cached: false,
            reverse: true,
            three_way: false,
            default_target: Some(PatchTarget::Selected),
            strict_hunk_validation: true,
        }),
        "apply" => Some(PatchMode {
            cached: false,
            reverse: false,
            three_way: false,
            default_target: None,
            strict_hunk_validation: false,
        }),
        "apply-3way" | "apply-three-way" | "apply3way" => Some(PatchMode {
            cached: false,
            reverse: false,
            three_way: true,
            default_target: None,
            strict_hunk_validation: false,
        }),
        _ => None,
    }
}

fn invalid_patch_response(
    code: &'static str,
    error: &'static str,
    hint: Option<&'static str>,
) -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(serde_json::json!({
            "error": error,
            "code": code,
            "hint": hint,
            "category": "validation",
        })),
    )
        .into_response()
}

pub async fn git_apply_patch<S: crate::GitHttpState + 'static>(
    State(state): State<Arc<S>>,
    Query(q): Query<DirectoryQuery>,
    Json(body): Json<GitApplyPatchBody>,
) -> Response {
    let (dir, _guard) = match require_locked_directory(&q).await {
        Ok(value) => value,
        Err(resp) => return resp,
    };

    let Some(raw) = body
        .patch
        .as_deref()
        .map(|s| s.trim_end())
        .filter(|s| !s.is_empty())
    else {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "patch is required", "code": "missing_patch"})),
        )
            .into_response();
    };

    const MAX_PATCH_BYTES: usize = 1024 * 1024;
    if raw.len() > MAX_PATCH_BYTES {
        return (
            StatusCode::PAYLOAD_TOO_LARGE,
            Json(serde_json::json!({"error": "Patch too large", "code": "patch_too_large"})),
        )
            .into_response();
    }

    if !patch_paths_are_safe(raw) {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "Invalid patch paths", "code": "invalid_patch"})),
        )
            .into_response();
    }

    let mode_raw = body.mode.as_deref().unwrap_or("stage").trim().to_string();
    let Some(mode) = parse_patch_mode(&mode_raw) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "Invalid mode", "code": "invalid_mode"})),
        )
            .into_response();
    };

    let explicit_target = match parse_patch_target(body.target.as_deref()) {
        Ok(v) => v,
        Err(error_code) => {
            return invalid_patch_response(
                error_code,
                "Invalid patch target",
                Some("Use one of: file, hunk, selected."),
            );
        }
    };
    let target = if let Some(default_target) = mode.default_target {
        if let Some(explicit) = explicit_target
            && explicit != default_target
        {
            return invalid_patch_response(
                "patch_mode_target_mismatch",
                "Patch mode and target are inconsistent",
                Some("Use a matching mode/target pair (for example stage-selected + selected)."),
            );
        }
        default_target
    } else {
        explicit_target.unwrap_or(PatchTarget::File)
    };

    if mode.strict_hunk_validation && git_strict_patch_validation(&state).await {
        let summary = match validate_unified_patch_hunks(raw) {
            Ok(s) => s,
            Err("invalid_patch_hunk_counts") => {
                return invalid_patch_response(
                    "invalid_patch_hunk_counts",
                    "Patch hunk headers do not match patch content",
                    Some("Refresh the diff and retry; stale patches can fail after file changes."),
                );
            }
            Err("invalid_patch_hunk_line") => {
                return invalid_patch_response(
                    "invalid_patch_hunk_line",
                    "Patch contains invalid hunk lines",
                    Some("Only unified diff lines (+, -, and context) are allowed inside hunks."),
                );
            }
            Err(code) => {
                return invalid_patch_response(
                    code,
                    "Patch is not a valid unified diff",
                    Some("Generate the patch from the current diff and retry."),
                );
            }
        };

        if summary.files != 1 {
            return invalid_patch_response(
                "patch_requires_single_file",
                "Patch must target exactly one file",
                Some("Split multi-file patches into one request per file."),
            );
        }
        if matches!(target, PatchTarget::Hunk | PatchTarget::Selected) && summary.hunks != 1 {
            return invalid_patch_response(
                "patch_requires_single_hunk",
                "Patch must target exactly one hunk",
                Some("Split multi-hunk patches into separate requests."),
            );
        }
    }

    let mut args: Vec<&str> = vec!["apply", "--whitespace=nowarn"];
    if mode.cached {
        args.push("--cached");
    }
    if mode.reverse {
        args.push("--reverse");
    }
    if mode.three_way {
        args.push("--3way");
    }

    let patch = if raw.ends_with('\n') {
        raw.to_string()
    } else {
        format!("{}\n", raw)
    };

    let (code, out, err) = match run_git_with_input(&dir, &args, &patch).await {
        Ok(result) => result,
        Err(error) => {
            return git_command_transport_error_response(
                "apply Git patch",
                &error,
                Some("git_apply_process_failed"),
            );
        }
    };
    if code != 0 {
        if let Some(resp) = map_git_failure(code, &out, &err) {
            return resp;
        }
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": err.trim(), "code": "git_apply_failed"})),
        )
            .into_response();
    }

    Json(serde_json::json!({"success": true})).into_response()
}
