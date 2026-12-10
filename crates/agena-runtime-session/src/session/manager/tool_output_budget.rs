//! Inline text budget and artifact spillover for oversized tool outputs.
//!
//! When a tool returns a large plain-text output exceeding the inline budget,
//! the full raw output is persisted to a session-scoped artifact file and the
//! model-facing inline text is replaced with a bounded head+tail preview plus
//! the exact artifact file path so the model can read slices on demand.

use std::path::{Path, PathBuf};

use agena_domain::text::{truncate_utf8_prefix, truncate_utf8_suffix};

pub(crate) const DEFAULT_TOOL_OUTPUT_MAX_INLINE_BYTES: usize = 64 * 1024;
pub(crate) const TOOL_OUTPUT_MAX_INLINE_BYTES_ENV: &str = "AGENA_TOOL_OUTPUT_MAX_INLINE_BYTES";
const PREVIEW_HEAD_BYTES: usize = 3 * 1024;
const PREVIEW_TAIL_BYTES: usize = 2 * 1024;

pub(crate) fn configured_max_inline_bytes() -> usize {
    std::env::var(TOOL_OUTPUT_MAX_INLINE_BYTES_ENV)
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|&v| v >= 4 * 1024)
        .unwrap_or(DEFAULT_TOOL_OUTPUT_MAX_INLINE_BYTES)
}

fn sanitize_filename_component(raw: &str) -> String {
    let sanitized: String = raw
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                ch
            } else {
                '_'
            }
        })
        .take(64)
        .collect();
    if sanitized.is_empty() {
        "tool-output".to_owned()
    } else {
        sanitized
    }
}

fn build_preview(text: &str, head_bytes: usize, tail_bytes: usize) -> (String, String) {
    let head = truncate_utf8_prefix(text, head_bytes).text.to_owned();
    let tail = truncate_utf8_suffix(text, tail_bytes).text.to_owned();
    (head, tail)
}

/// Applies the inline text budget to `output_text`.
///
/// If `output_text.len() <= max_inline_bytes`, returns `None` (no change).
/// Otherwise writes the full raw text under `artifacts_dir` (best-effort) and
/// returns `(replacement_text, persisted_path)`.
pub(crate) async fn spill_oversized_text(
    artifacts_dir: &Path,
    tool_call_id: &str,
    tool_name: &str,
    output_text: &str,
    max_inline_bytes: usize,
) -> Option<(String, Option<PathBuf>)> {
    let original_bytes = output_text.len();
    if original_bytes <= max_inline_bytes {
        return None;
    }

    let file_name = format!(
        "tool-output-{}.txt",
        sanitize_filename_component(tool_call_id)
    );
    let target_path = artifacts_dir.join(file_name);
    let persisted = match tokio::fs::create_dir_all(artifacts_dir).await {
        Ok(()) => tokio::fs::write(&target_path, output_text.as_bytes())
            .await
            .ok()
            .map(|()| target_path),
        Err(_) => None,
    };

    let (head, tail) = build_preview(output_text, PREVIEW_HEAD_BYTES, PREVIEW_TAIL_BYTES);
    let replacement = match &persisted {
        Some(path) => format!(
            "[Tool `{tool_name}` output ({original_bytes} bytes) exceeded the inline budget ({max_inline_bytes} bytes). Full output saved to: {}]\n\n--- Head Preview ---\n{head}\n\n--- Tail Preview ---\n{tail}",
            path.display()
        ),
        None => format!(
            "[Tool `{tool_name}` output ({original_bytes} bytes) exceeded the inline budget ({max_inline_bytes} bytes); artifact persistence failed, showing head/tail preview]\n\n--- Head Preview ---\n{head}\n\n--- Tail Preview ---\n{tail}"
        ),
    };
    Some((replacement, persisted))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn leaves_small_outputs_untouched_and_spills_large_outputs_to_artifact() {
        let dir = tempfile::tempdir().unwrap();
        assert!(
            spill_oversized_text(dir.path(), "call-1", "shell.exec", "short output", 1024)
                .await
                .is_none()
        );

        let large = format!(
            "HEADER-START\n{}\nFOOTER-END",
            "x".repeat(20_000)
        );
        let (preview, saved_path) =
            spill_oversized_text(dir.path(), "call/42", "shell.exec", &large, 4096)
                .await
                .expect("expected spillover");
        let saved_path = saved_path.expect("expected artifact file to be written");
        assert!(saved_path.exists());
        assert_eq!(std::fs::read_to_string(&saved_path).unwrap(), large);
        assert!(preview.contains("HEADER-START"));
        assert!(preview.contains("FOOTER-END"));
        assert!(preview.contains(&saved_path.display().to_string()));
    }
}
