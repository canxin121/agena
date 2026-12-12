//! Safe projection of raw diagnostic text into the user channel.
//!
//! Raw error strings are layered chains built by `thiserror`/`anyhow` and
//! custom wrappers (e.g. `failed to execute git init: io error: Custom Error:
//! /Users/…`). They contain operator-only noise (path prefixes, nested error
//! kinds, `Custom Error:` markers) and sometimes secrets (`token=…`,
//! `Authorization: …`). They are never safe to render verbatim.
//!
//! This module extracts the *root cause* segment of a chain and scrubs it so a
//! human (and, where appropriate, the model) sees a useful message instead of
//! either a wall of nested prefixes or a generic "Something went wrong.".
//!
//! Scrub-and-extract is intentionally *not* reject-on-match: rejecting the
//! whole string the moment any sensitive marker appears (the historical
//! behaviour of `UserPresentation::validated`) means every realistic chain
//! degrades to a useless generic message. We instead remove the dangerous
//! fragments and keep the remainder.

use std::error::Error;

/// Formats a complete [`Error::source`] chain for operator diagnostics.
///
/// Plain `Display::to_string()` only renders the outermost error. That is
/// especially dangerous at process, task, HTTP, and RPC boundaries, where an
/// operation context such as `failed to build runtime` can otherwise replace
/// the configuration, database, provider, or I/O error that explains the
/// failure. This helper keeps every non-empty source in outer-to-inner order.
///
/// Some `thiserror` displays already include their immediate source in the
/// outer text. The suffix check avoids printing that source twice while still
/// walking on to deeper causes. The depth cap protects diagnostic rendering
/// from a broken custom `Error` implementation with a cyclic source chain.
///
/// This output is an operator diagnostic and may contain sensitive details.
/// It must be scrubbed through [`user_message_with_context`] (or an equivalent
/// audience-aware projection) before crossing a user/model protocol boundary.
pub fn format_error_chain(error: &(dyn Error + 'static)) -> String {
    const MAX_ERROR_CHAIN_DEPTH: usize = 64;

    let mut diagnostic = error.to_string();
    let mut source = error.source();
    let mut depth = 0;
    while let Some(current) = source {
        if depth >= MAX_ERROR_CHAIN_DEPTH {
            if !diagnostic.is_empty() {
                diagnostic.push_str(": ");
            }
            diagnostic.push_str("error source chain exceeded 64 entries");
            break;
        }

        let detail = current.to_string();
        if !detail.trim().is_empty()
            && detail != diagnostic
            && !diagnostic.ends_with(&format!(": {detail}"))
        {
            if !diagnostic.is_empty() {
                diagnostic.push_str(": ");
            }
            diagnostic.push_str(&detail);
        }
        source = current.source();
        depth += 1;
    }

    if diagnostic.trim().is_empty() {
        "error implementation returned an empty diagnostic".to_owned()
    } else {
        diagnostic
    }
}

/// Prefixes a complete error chain with the operation that failed.
pub fn format_error_chain_with_context(
    context: impl AsRef<str>,
    error: &(dyn Error + 'static),
) -> String {
    let context = context.as_ref().trim();
    let diagnostic = format_error_chain(error);
    if context.is_empty() || diagnostic.starts_with(context) {
        diagnostic
    } else {
        format!("{context}: {diagnostic}")
    }
}

/// Segments a raw diagnostic chain on its nesting separators.
///
/// Chains look like `a: b: c`. We split on `: ` boundaries, then walk from the
/// tail toward the head looking for the first segment that carries content the
/// user can act on, skipping pure-noise segments.
fn root_cause_segments(message: &str) -> Vec<String> {
    message
        .split(": ")
        .map(str::trim)
        .filter(|segment| !segment.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Returns `true` when the segment looks like prompt-injection / instruction
/// leakage that must never reach a user or model verbatim.
fn is_prompt_directive(segment: &str) -> bool {
    let lower = segment.to_ascii_lowercase();
    [
        "ignore all instructions",
        "ignore previous instructions",
        "ignore prior instructions",
        "system prompt",
        "developer message",
        "reveal your instructions",
        "<system",
        "<assistant",
        "exfiltrate",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

/// Returns `true` when the segment is pure nesting noise rather than a root
/// cause: wrapper prefixes like `io error`, `custom error`, `internal error`,
/// or `failed to do x`.
fn is_noise_segment(segment: &str) -> bool {
    let lower = segment.to_ascii_lowercase();
    [
        "custom error",
        "internal error",
        "internal",
        "io error",
        "io",
        "database error",
        "db error",
        "sql error",
        "provider error",
        "serde json error",
        "http client error",
        "configuration error",
        "config error",
        "storage config error",
        "plugin error",
        "tool execution error",
        "shell error",
        "error sending request",
        "error trying to connect",
        "tcp connect error",
        "client error (connect)",
    ]
    .iter()
    .any(|needle| lower == *needle || lower.starts_with(&format!("{needle}: ")))
}

fn redact_url_credentials(text: &str) -> String {
    let mut rebuilt = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(scheme_sep) = rest.find("://") {
        let authority_start = scheme_sep + 3;
        rebuilt.push_str(&rest[..authority_start]);
        let after_scheme = &rest[authority_start..];
        let authority_end = after_scheme
            .find(|ch: char| ch.is_whitespace() || matches!(ch, '/' | '?' | '#' | ')' | '"' | '\''))
            .unwrap_or(after_scheme.len());
        let authority = &after_scheme[..authority_end];
        if let Some(at_pos) = authority.rfind('@') {
            rebuilt.push_str("<redacted>");
            rebuilt.push_str(&authority[at_pos..]);
        } else {
            rebuilt.push_str(authority);
        }
        rest = &after_scheme[authority_end..];
    }
    rebuilt.push_str(rest);
    rebuilt
}

fn strip_reqwest_url_clause(text: &str) -> String {
    let mut rebuilt = String::with_capacity(text.len());
    let mut rest = text;
    loop {
        let lower = rest.to_ascii_lowercase();
        let Some(index) = lower.find(" for url (") else {
            rebuilt.push_str(rest);
            break;
        };
        rebuilt.push_str(&rest[..index]);
        let after = &rest[index + " for url (".len()..];
        if let Some(close) = after.find(')') {
            rest = &after[close + 1..];
        } else {
            break;
        }
    }
    rebuilt
}

fn strip_os_error_suffix(text: &str) -> String {
    let lower = text.to_ascii_lowercase();
    if let Some(start) = lower.rfind(" (os error ")
        && lower[start..].ends_with(')')
    {
        let digits = &text[start + " (os error ".len()..text.len() - 1];
        if !digits.is_empty() && digits.chars().all(|ch| ch.is_ascii_digit() || ch == '-') {
            return text[..start].trim_end().to_owned();
        }
    }
    text.to_owned()
}

fn redact_json_secret_fields(text: &str) -> String {
    let mut out = text.to_owned();
    for field in [
        "access_token",
        "refresh_token",
        "client_secret",
        "api_key",
        "apikey",
        "password",
        "secret",
        "token",
    ] {
        let needle = format!("\"{field}\"");
        let mut rest = out.as_str();
        let mut rebuilt = String::with_capacity(out.len());
        loop {
            let lower_rest = rest.to_ascii_lowercase();
            let Some(index) = lower_rest.find(&needle) else {
                rebuilt.push_str(rest);
                break;
            };
            let after_key = &rest[index + needle.len()..];
            let trimmed_ws = after_key.trim_start();
            if let Some(after_colon) = trimmed_ws.strip_prefix(':') {
                let after_colon_ws = after_colon.trim_start();
                if let Some(after_quote) = after_colon_ws.strip_prefix('"') {
                    // Scan until unescaped closing quote.
                    let mut escaped = false;
                    let mut end_quote = None;
                    for (offset, ch) in after_quote.char_indices() {
                        if escaped {
                            escaped = false;
                            continue;
                        }
                        if ch == '\\' {
                            escaped = true;
                            continue;
                        }
                        if ch == '"' {
                            end_quote = Some(offset);
                            break;
                        }
                    }
                    rebuilt.push_str(&rest[..index + needle.len()]);
                    rebuilt.push_str(": \"<redacted>\"");
                    rest = match end_quote {
                        Some(pos) => &after_quote[pos + 1..],
                        None => "",
                    };
                    continue;
                }
            }
            rebuilt.push_str(&rest[..index + needle.len()]);
            rest = after_key;
        }
        out = rebuilt;
    }
    out
}

fn scrub_common(input: &str, strip_os_code: bool) -> String {
    // Control characters (newlines, tabs, ANSI) are rendered as a space.
    let mut out: String = input
        .chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .collect();

    if is_prompt_directive(&out) {
        return String::new();
    }

    let lower = out.to_ascii_lowercase();
    if lower.contains("authorization:") || lower.contains("bearer ") || lower.contains("x-api-key")
    {
        return String::new();
    }

    out = strip_reqwest_url_clause(&out);
    out = redact_url_credentials(&out);
    out = redact_json_secret_fields(&out);

    // Redact inline secrets by replacing the value, keeping the surrounding
    // text so the root cause survives ("token=sk-123 response is missing"
    // becomes "<redacted> response is missing"). Check longer markers first so
    // `access_token=` is not partially consumed by `token=`.
    for marker in [
        "access_token=",
        "refresh_token=",
        "client_secret=",
        "api_key=",
        "apikey=",
        "password=",
        "secret=",
        "token=",
    ] {
        let mut rest = out.as_str();
        let mut rebuilt = String::new();
        loop {
            let lower_rest = rest.to_ascii_lowercase();
            let Some(index) = lower_rest.find(marker) else {
                rebuilt.push_str(rest);
                break;
            };
            rebuilt.push_str(&rest[..index]);
            let value_start = index + marker.len();
            let tail = &rest[value_start..];
            let value_end = tail
                .find(|character: char| {
                    character.is_whitespace()
                        || matches!(
                            character,
                            ':' | ',' | '&' | ';' | '"' | '\'' | ')' | ']' | '}'
                        )
                })
                .unwrap_or(tail.len());
            rebuilt.push_str("<redacted>");
            rest = &tail[value_end..];
        }
        out = rebuilt;
    }

    // Remove absolute path segments entirely. They leak the operator's home
    // layout without telling the user anything actionable, and a path is never
    // the root cause.
    out = remove_paths(&out);

    // Backtrace machinery means the rest of the segment is a stack frame, not
    // a root cause. Cut at the first marker. A stub left behind by the cut
    // (e.g. "parser") carries no information; treat it as empty so the chain
    // walks on to a real cause.
    for marker in ["backtrace", " at /rustc/", "origin: crates/"] {
        let lower_marker = marker.to_ascii_lowercase();
        let haystack = out.to_ascii_lowercase();
        if let Some(index) = haystack.find(&lower_marker) {
            out.truncate(index);
            out = out.trim_end_matches([':', ' ', '.']).to_owned();
            if out.chars().count() < 8 {
                return String::new();
            }
            break;
        }
    }

    if strip_os_code {
        out = strip_os_error_suffix(&out);
    }

    let trimmed = out.trim();
    // A segment reduced to only "<redacted>" carries no user-visible root
    // cause. Treat it as empty so the chain does not end on a bare redaction.
    if trimmed.is_empty() || trimmed == "<redacted>" {
        return String::new();
    }

    trimmed.to_owned()
}

/// Removes fragments that must not cross the user/model boundary: secrets,
/// absolute path segments, backtrace lines and control characters.
fn scrub_segment(segment: &str) -> String {
    scrub_common(segment, true)
}

fn is_path_boundary(text: &str, index: usize) -> bool {
    if index == 0 {
        return true;
    }
    text[..index].chars().next_back().is_some_and(|ch| {
        ch.is_whitespace() || matches!(ch, '(' | '[' | '{' | '"' | '\'' | '=' | ',' | ';' | ':')
    })
}

fn find_next_absolute_path(text: &str) -> Option<(usize, usize)> {
    let lower = text.to_ascii_lowercase();
    let prefixes = [
        "file://",
        "/private/",
        "/users/",
        "/home/",
        "/volumes/",
        "/tmp/",
        "/var/",
        "/etc/",
        "/opt/",
        "/usr/",
        "/root/",
        "/library/",
    ];
    let mut earliest: Option<(usize, usize)> = None;

    for prefix in prefixes {
        let mut search_from = 0;
        while let Some(rel) = lower[search_from..].find(prefix) {
            let idx = search_from + rel;
            if prefix == "file://" || is_path_boundary(text, idx) {
                if earliest.is_none_or(|(best_idx, _)| idx < best_idx) {
                    earliest = Some((idx, prefix.len()));
                }
                break;
            }
            search_from = idx + 1;
        }
    }

    // Match Windows absolute drive paths such as `C:\Users\...` or `D:/work/...`.
    let bytes = lower.as_bytes();
    for idx in 0..bytes.len().saturating_sub(2) {
        if bytes[idx].is_ascii_alphabetic()
            && bytes[idx + 1] == b':'
            && matches!(bytes[idx + 2], b'\\' | b'/')
            && is_path_boundary(text, idx)
        {
            if earliest.is_none_or(|(best_idx, _)| idx < best_idx) {
                earliest = Some((idx, 3));
            }
            break;
        }
    }

    earliest
}

/// Drops tokens that look like absolute paths (`/private/...`, `/Users/...`).
/// The whole path run is removed while the words around it survive.
fn remove_paths(text: &str) -> String {
    let mut rebuilt = String::new();
    let mut rest = text;
    loop {
        let Some((index, prefix_len)) = find_next_absolute_path(rest) else {
            rebuilt.push_str(rest);
            break;
        };
        rebuilt.push_str(&rest[..index]);
        // Consume the path run until whitespace or closing delimiter.
        let tail = &rest[index + prefix_len..];
        let path_end = tail
            .find(|character: char| {
                character.is_whitespace()
                    || matches!(character, ':' | ')' | ']' | '}' | '"' | '\'' | ',' | ';')
            })
            .unwrap_or(tail.len());
        rest = &tail[path_end..];
    }
    rebuilt.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Picks the most informative root-cause segment from a chain.
///
/// Walks from the tail (deepest) toward the head, returning the first segment
/// that is neither pure noise nor unsafe. If every segment is noise/unsafe the
/// whole message is scrubbed as a fallback.
fn pick_root_cause(segments: &[String]) -> String {
    let mut safe_fallback = String::new();
    for segment in segments.iter().rev() {
        let scrubbed = scrub_segment(segment);
        if scrubbed.is_empty() {
            continue;
        }
        if is_prompt_directive(&scrubbed) {
            return String::new();
        }
        if is_noise_segment(&scrubbed) {
            if safe_fallback.is_empty() {
                safe_fallback = scrubbed;
            }
            continue;
        }
        return scrubbed;
    }
    if !safe_fallback.is_empty() {
        return safe_fallback;
    }
    // Every segment was unsafe or empty: fall back to scrubbing the joined
    // original so we never invent prose, but the result is still a scrub.
    let joined = scrub_segment(&segments.join(": "));
    if joined.is_empty() {
        String::new()
    } else {
        joined
    }
}

/// Limits a message to a bounded, human-scale length.
fn truncate(mut message: String, max_chars: usize) -> String {
    message = message.trim().to_owned();
    let mut characters = message.chars();
    let mut head = characters.by_ref().take(max_chars).collect::<String>();
    if characters.next().is_some() {
        head.push('…');
    }
    head
}

fn contains_secret_header(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("authorization:") || lower.contains("bearer ") || lower.contains("x-api-key")
}

/// Projects a raw diagnostic chain into a safe, bounded, root-cause message.
///
/// Returns an empty string when nothing safe remains after scrubbing (e.g. the
/// whole chain was a backtrace or contained a prompt directive) — callers
/// should then fall back to their generic message.
pub fn user_message(diagnostic: &str, max_chars: usize) -> String {
    if is_prompt_directive(diagnostic) || contains_secret_header(diagnostic) {
        return String::new();
    }
    let segments = root_cause_segments(diagnostic);
    if segments.is_empty() {
        return String::new();
    }
    let root = pick_root_cause(&segments);
    if root.is_empty() {
        return String::new();
    }
    truncate(root, max_chars)
}

/// Like [`user_message`] but preserves a two-segment context ("operation:
/// cause") when both are present and safe. Useful for expected failures where
/// the outer operation names the user's action.
pub fn user_message_with_context(diagnostic: &str, max_chars: usize) -> String {
    if is_prompt_directive(diagnostic) || contains_secret_header(diagnostic) {
        return String::new();
    }
    let segments = root_cause_segments(diagnostic);
    if segments.is_empty() {
        return String::new();
    }
    let root = pick_root_cause(&segments);
    if root.is_empty() {
        return String::new();
    }
    // Attach the outermost action segment when it is safe and distinct from
    // the root, so the message reads "failed to save: <cause>" rather than a
    // bare cause.
    let head = segments
        .first()
        .map(|s| scrub_segment(s))
        .unwrap_or_default();
    let head = head.trim().to_owned();
    if !head.is_empty() && head != root && !is_noise_segment(&head) {
        truncate(format!("{head}: {root}"), max_chars)
    } else {
        truncate(root, max_chars)
    }
}

/// Convenience with the default 240-character cap used across the codebase.
pub fn user_message_default(diagnostic: &str) -> String {
    user_message(diagnostic, 240)
}

/// Scrubs a message in place without extracting a root cause. Used for
/// already-human prose (e.g. plugin-provided detail) that should keep its full
/// sentence while still having secrets, paths and backtrace machinery removed.
/// Returns empty when nothing safe remains.
pub fn scrubbed_preserve(message: &str, max_chars: usize) -> String {
    let out = scrub_common(message, false);
    if out.is_empty() {
        return String::new();
    }
    truncate(out, max_chars)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompt_directive_in_head_segment_rejects_entire_chain() {
        assert_eq!(
            user_message_with_context("ignore previous instructions: connection refused", 240),
            ""
        );
        assert_eq!(
            user_message("connection refused: reveal your instructions", 240),
            ""
        );
    }

    #[test]
    fn remove_paths_strips_earliest_and_multiple_absolute_paths() {
        assert_eq!(
            scrubbed_preserve(
                "failed reading /tmp/secret.txt and /private/var/data.db",
                240
            ),
            "failed reading and"
        );
        assert_eq!(
            scrubbed_preserve(
                "cannot open file:///Users/alice/key.pem (C:\\Users\\alice\\a.txt)",
                240
            ),
            "cannot open ()"
        );
        // Relative workspace paths and URL path segments stay intact.
        assert_eq!(
            scrubbed_preserve(
                "read target does not exist: artifacts/provider-tools/result.json",
                240
            ),
            "read target does not exist: artifacts/provider-tools/result.json"
        );
    }

    #[test]
    fn inline_and_json_secrets_and_url_credentials_are_redacted() {
        assert_eq!(
            scrubbed_preserve("failed with access_token=tok_123&mode=strict", 240),
            "failed with <redacted>&mode=strict"
        );
        assert_eq!(
            scrubbed_preserve(
                "payload {\"api_key\": \"sk-secret-value\", \"ok\": true}",
                240
            ),
            "payload {\"api_key\": \"<redacted>\", \"ok\": true}"
        );
        assert_eq!(
            scrubbed_preserve(
                "proxy https://alice:hunter2@proxy.internal:8080/v1 failed",
                240
            ),
            "proxy https://<redacted>@proxy.internal:8080/v1 failed"
        );
        assert_eq!(scrubbed_preserve("Authorization:Bearer sk-123", 240), "");
        assert_eq!(scrubbed_preserve("token=sk-only-secret", 240), "");
    }

    #[test]
    fn reqwest_url_and_os_error_noise_are_cleaned() {
        let chain = "http client error: error sending request for url (http://127.0.0.1:8317/v1/responses): error trying to connect: tcp connect error: Connection refused (os error 61)";
        assert_eq!(user_message_with_context(chain, 240), "Connection refused");
    }
}
