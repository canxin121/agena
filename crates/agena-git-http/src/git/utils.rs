use std::borrow::Cow;
use std::path::Component;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use agena_domain::text::truncate_utf8_prefix;
use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use tokio::process::Command;

use crate::git2_utils;

#[derive(Debug, Clone, Copy)]
pub(crate) struct GitFailureDetails {
    pub code: &'static str,
    pub category: &'static str,
    pub retryable: bool,
}

fn truncate_for_payload(s: &str, max: usize) -> String {
    let prefix = truncate_utf8_prefix(s.trim(), max);
    if prefix.truncated {
        format!("{}\n...(truncated)", prefix.text)
    } else {
        prefix.text.to_owned()
    }
}

fn redact_git_output(s: &str) -> Cow<'_, str> {
    let mut redacted = String::new();
    let mut copied_through = 0;
    for (scheme_end, _) in s.match_indices("://") {
        let start = scheme_end + 3;
        if start < copied_through {
            continue;
        }
        let rest = &s[start..];
        let authority_end = rest
            .find(|ch: char| ch.is_whitespace() || matches!(ch, '/' | '?' | '#'))
            .unwrap_or(rest.len());
        let authority = &rest[..authority_end];
        let has_url_suffix = matches!(rest.as_bytes().get(authority_end), Some(b'/' | b'?' | b'#'));
        let credentials_end = authority.rfind('@').or_else(|| {
            // A capture can end before the @ in user:password@host.
            (!has_url_suffix && authority.contains(':')).then_some(authority_end)
        });
        if let Some(end) = credentials_end {
            redacted.push_str(&s[copied_through..start]);
            redacted.push_str("***");
            copied_through = start + end;
        }
    }
    if redacted.is_empty() {
        Cow::Borrowed(s)
    } else {
        redacted.push_str(&s[copied_through..]);
        Cow::Owned(redacted)
    }
}

pub(crate) fn redacted_git_payload(s: &str, max: usize) -> String {
    truncate_for_payload(&redact_git_output(s), max)
}

fn is_not_git_repo(stderr: &str, stdout: &str) -> bool {
    let combined = format!("{}\n{}", stdout, stderr).to_ascii_lowercase();
    combined.contains("not a git repository")
        || combined.contains("must be run in a work tree")
        || combined.contains("this operation must be run in a work tree")
}

fn extract_dubious_repo_path(stderr: &str, stdout: &str) -> Option<String> {
    let combined = format!("{}\n{}", stdout, stderr);
    let marker = "detected dubious ownership in repository at '";
    let start = combined.find(marker)? + marker.len();
    let rest = &combined[start..];
    let end = rest.find('\'')?;
    let path = rest[..end].trim();
    if path.is_empty() {
        None
    } else {
        Some(path.to_string())
    }
}

pub(crate) fn git_not_repo_response() -> Response {
    (
        StatusCode::CONFLICT,
        Json(serde_json::json!({
            "error": "Not a git repository",
            "code": "not_git_repo"
        })),
    )
        .into_response()
}

pub(crate) fn git2_open_error_response(e: git2_utils::Git2OpenError) -> Response {
    match e {
        git2_utils::Git2OpenError::NotARepository => git_not_repo_response(),
        other => {
            let diagnostic = other.message();
            tracing::error!(
                error_code = other.code(),
                diagnostic,
                "libgit2 repository operation failed"
            );
            let public = agena_failure::diagnostic::user_message_with_context(&diagnostic, 400);
            let public = if public.is_empty() {
                "Git repository operation failed".to_owned()
            } else {
                public
            };
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": public, "code": other.code()})),
            )
                .into_response()
        }
    }
}

pub(crate) fn git_io_error_response(
    context: &str,
    error: &std::io::Error,
    code: &'static str,
) -> Response {
    let diagnostic = agena_failure::diagnostic::format_error_chain_with_context(context, error);
    tracing::error!(
        operation = context,
        error_code = code,
        diagnostic = %diagnostic,
        "Git filesystem operation failed"
    );
    let public = agena_failure::diagnostic::user_message_with_context(&diagnostic, 400);
    let public = if public.is_empty() {
        "Git filesystem operation failed".to_owned()
    } else {
        public
    };
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(serde_json::json!({"error": public, "code": code})),
    )
        .into_response()
}

pub(crate) fn git_task_error_response(context: &str, error: &tokio::task::JoinError) -> Response {
    let diagnostic = agena_failure::diagnostic::format_error_chain_with_context(context, error);
    tracing::error!(
        operation = context,
        diagnostic = %diagnostic,
        "Git background worker task failed"
    );
    let public = agena_failure::diagnostic::user_message_with_context(&diagnostic, 400);
    let public = if public.is_empty() {
        "Git background operation failed".to_owned()
    } else {
        public
    };
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(serde_json::json!({"error": public, "code": "git2_task_failed"})),
    )
        .into_response()
}

pub(crate) fn map_git_failure(code: i32, stdout: &str, stderr: &str) -> Option<Response> {
    if code == 0 {
        return None;
    }
    if is_not_git_repo(stderr, stdout) {
        return Some(git_not_repo_response());
    }

    let out = redacted_git_payload(stdout, 16_000);
    let err = redacted_git_payload(stderr, 16_000);
    let combined = format!("{}\n{}", out, err).to_ascii_lowercase();

    let mut status = StatusCode::INTERNAL_SERVER_ERROR;
    let mut kind = "git_failed";
    let mut msg = if !err.is_empty() {
        err.clone()
    } else if !out.is_empty() {
        out.clone()
    } else {
        "Git command failed".to_string()
    };
    let mut hint: Option<&'static str> = None;
    let mut unsafe_path: Option<String> = None;
    let mut category = "unknown";
    let mut retryable = false;

    if code == 124 {
        status = StatusCode::REQUEST_TIMEOUT;
        kind = "git_timeout";
        msg = "Git command timed out".to_string();
        category = "timeout";
        retryable = true;
        hint = Some(
            "If this needs a password/passphrase prompt, use the interactive Git terminal modal.",
        );
    }

    // Common UX-focused classifications.
    if combined.contains("nothing to commit") {
        status = StatusCode::BAD_REQUEST;
        kind = "nothing_to_commit";
        msg = "Nothing to commit".to_string();
        category = "validation";
    } else if combined.contains("patch failed")
        || combined.contains("patch does not apply")
        || combined.contains("failed to apply")
    {
        status = StatusCode::CONFLICT;
        kind = "git_patch_conflict";
        msg = "Patch does not apply cleanly".to_string();
        category = "conflict";
        hint = Some("Refresh the diff and retry, or stage/discard the file directly.");
    } else if combined.contains("corrupt patch")
        || combined.contains("malformed patch")
        || combined.contains("unrecognized input") && combined.contains("patch")
    {
        status = StatusCode::BAD_REQUEST;
        kind = "git_patch_invalid";
        msg = "Patch format is invalid".to_string();
        category = "validation";
        hint = Some("Regenerate the patch from the current diff and retry.");
    } else if combined.contains("another git process seems to be running")
        || combined.contains("index.lock")
        || combined.contains("unable to create '") && combined.contains(".lock")
    {
        status = StatusCode::CONFLICT;
        kind = "git_lock";
        msg = "Repository is locked by another git process".to_string();
        category = "conflict";
        retryable = true;
        hint =
            Some("Close other git clients/IDEs and retry. If it persists, remove .git/index.lock.");
    } else if combined.contains("merge_head")
        || combined.contains("you have not concluded your merge")
        || combined.contains("merging is not possible")
        || combined.contains("unmerged files")
    {
        status = StatusCode::CONFLICT;
        kind = "merge_in_progress";
        msg = "Merge in progress / conflicts present".to_string();
        category = "conflict";
        hint = Some("Resolve conflicts and commit, or abort the merge in a terminal.");
    } else if combined.contains("waiting for your editor to close")
        || combined.contains("terminal is dumb")
        || (combined.contains("error") && combined.contains("editor"))
        || combined.contains("could not launch editor")
        || combined.contains("please supply the message")
    {
        status = StatusCode::BAD_REQUEST;
        kind = "git_interactive_required";
        msg = "This operation requires an interactive editor/terminal".to_string();
        category = "interactive";
        hint = Some(
            "Use the Terminal action to complete this operation (e.g. to edit a commit message). You can also configure GIT_EDITOR globally.",
        );
    } else if combined.contains("hook")
        && (combined.contains("pre-commit")
            || combined.contains("commit-msg")
            || combined.contains("prepare-commit-msg")
            || combined.contains("post-commit")
            || combined.contains("pre-push"))
        && (combined.contains("failed")
            || combined.contains("exit code")
            || combined.contains("returned")
            || combined.contains("hook declined")
            || combined.contains("aborted"))
    {
        status = StatusCode::BAD_REQUEST;
        kind = "git_hook_failed";
        msg = "Git hook failed".to_string();
        category = "validation";
        hint = Some(
            "Check hook output in the UI, fix the issue, then retry. You can also run the commit in the Terminal.",
        );
    } else if (combined.contains("ssh-keygen") && combined.contains("enter passphrase"))
        || (combined.contains("load key") && combined.contains("enter passphrase"))
        || combined.contains("signing failed: agent refused operation")
        || (combined.contains("error")
            && combined.contains("signing")
            && combined.contains("key")
            && combined.contains("passphrase"))
    {
        status = StatusCode::BAD_REQUEST;
        kind = "git_signing_interactive_required";
        msg = "Commit signing requires interactive authentication".to_string();
        category = "interactive";
        hint = Some(
            "Use the Terminal to enter your key passphrase, or configure ssh-agent/gpg-agent so signing can proceed non-interactively.",
        );
    } else if combined.contains("gpg failed to sign the data")
        || combined.contains("error: gpg failed to sign")
        || (combined.contains("signing") && combined.contains("failed"))
    {
        status = StatusCode::BAD_REQUEST;
        kind = "gpg_sign_failed";
        msg = "GPG signing failed".to_string();
        category = "auth";
        hint = Some("Enter your GPG key passphrase in the UI and retry the commit.");
    } else if combined.contains("no pinentry")
        || combined.contains("pinentry") && combined.contains("not found")
        || combined.contains("inappropriate ioctl for device")
    {
        status = StatusCode::BAD_REQUEST;
        kind = "gpg_pinentry";
        msg = "GPG pinentry is unavailable in server mode".to_string();
        category = "interactive";
        hint = Some(
            "Enter your GPG key passphrase in the UI so the server can preset it into gpg-agent.",
        );
    } else if combined.contains("no secret key") {
        status = StatusCode::BAD_REQUEST;
        kind = "gpg_no_secret_key";
        msg = "GPG signing key not available".to_string();
        category = "auth";
        hint = Some("Configure user.signingkey and ensure the secret key exists on this machine.");
    } else if combined.contains("authentication failed")
        || combined.contains("http basic: access denied")
        || combined.contains("could not read username")
        || combined.contains("could not read password")
        || combined.contains("terminal prompts disabled")
        || combined.contains("fatal: could not") && combined.contains("username")
        || combined.contains("fatal: could not") && combined.contains("password")
        || combined.contains("support for password authentication was removed")
        || (combined.contains("remote:") && combined.contains("password authentication"))
        || (combined.contains("remote:") && combined.contains("invalid username or password"))
        || (combined.contains("remote:") && combined.contains("two-factor"))
    {
        status = StatusCode::UNAUTHORIZED;
        kind = "git_auth_required";
        msg = "Authentication required".to_string();
        category = "auth";
        hint = Some(
            "Use SSH or a token (PAT) for HTTPS. For GitHub, enter a token as the password with username 'x-access-token'.",
        );
    } else if combined.contains("saml")
        || (combined.contains("sso") && combined.contains("organization"))
        || combined.contains("resource protected")
        || combined.contains("must authorize")
        || (combined.contains("remote:") && combined.contains("sso"))
    {
        status = StatusCode::FORBIDDEN;
        kind = "git_auth_sso_required";
        msg = "Additional authorization required (SSO)".to_string();
        category = "auth";
        hint = Some(
            "Your organization enforces SSO. Authorize your token in the browser or run the operation in a terminal after completing SSO.",
        );
    } else if combined.contains("permission denied (publickey") {
        status = StatusCode::UNAUTHORIZED;
        kind = "git_ssh_auth_failed";
        msg = "SSH authentication failed".to_string();
        category = "auth";
        hint = Some("Ensure your SSH key is loaded and the remote allows this key.");
    } else if combined.contains("could not resolve host")
        || combined.contains("failed to connect")
        || combined.contains("connection timed out")
        || combined.contains("network is unreachable")
        || combined.contains("name or service not known")
    {
        status = StatusCode::BAD_GATEWAY;
        kind = "git_network_error";
        msg = "Network error while contacting remote".to_string();
        category = "network";
        retryable = true;
        hint = Some(
            "Check your network/VPN/proxy and retry. If authentication uses SSO, you may need to run the operation in a terminal.",
        );
    } else if combined.contains("ssl certificate problem")
        || combined.contains("server certificate verification failed")
        || (combined.contains("certificate")
            && combined.contains("verify")
            && combined.contains("failed"))
    {
        status = StatusCode::BAD_GATEWAY;
        kind = "git_tls_error";
        msg = "TLS/SSL certificate error".to_string();
        category = "network";
        hint = Some("Verify your system certificate store or corporate proxy configuration.");
    } else if combined.contains("has no upstream branch")
        || combined.contains("set the remote as upstream")
        || combined.contains("no upstream configured")
        || (combined.contains("set-upstream") && combined.contains("fatal"))
    {
        status = StatusCode::BAD_REQUEST;
        kind = "git_no_upstream";
        msg = "No upstream branch configured".to_string();
        category = "validation";
        hint = Some("Publish the branch (push with -u) or set an upstream in a terminal.");
    } else if combined.contains("no such remote")
        || (combined.contains("does not appear to be a git repository")
            && combined.contains("fatal"))
        || combined.contains("could not find remote ref")
    {
        status = StatusCode::BAD_REQUEST;
        kind = "git_remote_not_found";
        msg = "Remote not found".to_string();
        category = "not_found";
        hint = Some(
            "Check that the remote exists (e.g. origin) and that the repository has remotes configured.",
        );
    } else if combined.contains("non-fast-forward")
        || (combined.contains("rejected") && combined.contains("fetch first"))
        || (combined.contains("rejected") && combined.contains("non-fast-forward"))
        || (combined.contains("failed to push") && combined.contains("updates were rejected"))
    {
        status = StatusCode::CONFLICT;
        kind = "git_push_rejected";
        msg = "Push rejected by remote".to_string();
        category = "conflict";
        hint = Some("Pull/rebase to incorporate remote changes, then retry push.");
    } else if combined.contains("repository not found") {
        status = StatusCode::NOT_FOUND;
        kind = "git_repo_not_found";
        msg = "Remote repository not found".to_string();
        category = "not_found";
    } else if combined.contains("detected dubious ownership in repository at")
        || (combined.contains("safe.directory") && combined.contains("git config --global"))
    {
        status = StatusCode::FORBIDDEN;
        kind = "git_unsafe_repository";
        msg = "Repository is not trusted on this machine".to_string();
        category = "safety";
        hint = Some(
            "Mark this repository as safe (git config --global --add safe.directory <path>) and retry.",
        );
        unsafe_path = extract_dubious_repo_path(stderr, stdout)
            .map(|path| redact_git_output(&path).into_owned());
    }

    Some(
        (
            status,
            Json(serde_json::json!({
                "error": msg,
                "code": kind,
                "exitCode": code,
                "stdout": out,
                "stderr": err,
                "hint": hint,
                "path": unsafe_path,
                "category": category,
                "retryable": retryable,
            })),
        )
            .into_response(),
    )
}

pub(crate) fn classify_git_failure(
    code: i32,
    stdout: &str,
    stderr: &str,
) -> Option<GitFailureDetails> {
    if code == 0 {
        return None;
    }
    if is_not_git_repo(stderr, stdout) {
        return Some(GitFailureDetails {
            code: "not_git_repo",
            category: "not_found",
            retryable: false,
        });
    }

    let out = redacted_git_payload(stdout, 16_000);
    let err = redacted_git_payload(stderr, 16_000);
    let combined = format!("{}\n{}", out, err).to_ascii_lowercase();

    if code == 124 {
        return Some(GitFailureDetails {
            code: "git_timeout",
            category: "timeout",
            retryable: true,
        });
    }

    let (code, category, retryable) = if combined.contains("nothing to commit") {
        ("nothing_to_commit", "validation", false)
    } else if combined.contains("patch failed")
        || combined.contains("patch does not apply")
        || combined.contains("failed to apply")
    {
        ("git_patch_conflict", "conflict", false)
    } else if combined.contains("corrupt patch")
        || combined.contains("malformed patch")
        || combined.contains("unrecognized input") && combined.contains("patch")
    {
        ("git_patch_invalid", "validation", false)
    } else if combined.contains("another git process seems to be running")
        || combined.contains("index.lock")
        || combined.contains("unable to create '") && combined.contains(".lock")
    {
        ("git_lock", "conflict", true)
    } else if combined.contains("merge_head")
        || combined.contains("you have not concluded your merge")
        || combined.contains("merging is not possible")
        || combined.contains("unmerged files")
    {
        ("merge_in_progress", "conflict", false)
    } else if combined.contains("waiting for your editor to close")
        || combined.contains("terminal is dumb")
        || (combined.contains("error") && combined.contains("editor"))
        || combined.contains("could not launch editor")
        || combined.contains("please supply the message")
    {
        ("git_interactive_required", "interactive", false)
    } else if combined.contains("hook")
        && (combined.contains("pre-commit")
            || combined.contains("commit-msg")
            || combined.contains("prepare-commit-msg")
            || combined.contains("post-commit")
            || combined.contains("pre-push"))
        && (combined.contains("failed")
            || combined.contains("exit code")
            || combined.contains("returned")
            || combined.contains("hook declined")
            || combined.contains("aborted"))
    {
        ("git_hook_failed", "validation", false)
    } else if (combined.contains("ssh-keygen") && combined.contains("enter passphrase"))
        || (combined.contains("load key") && combined.contains("enter passphrase"))
        || combined.contains("signing failed: agent refused operation")
        || (combined.contains("error")
            && combined.contains("signing")
            && combined.contains("key")
            && combined.contains("passphrase"))
    {
        ("git_signing_interactive_required", "interactive", false)
    } else if combined.contains("gpg failed to sign the data")
        || combined.contains("error: gpg failed to sign")
        || (combined.contains("signing") && combined.contains("failed"))
    {
        ("gpg_sign_failed", "auth", false)
    } else if combined.contains("no pinentry")
        || combined.contains("pinentry") && combined.contains("not found")
        || combined.contains("inappropriate ioctl for device")
    {
        ("gpg_pinentry", "interactive", false)
    } else if combined.contains("no secret key") {
        ("gpg_no_secret_key", "auth", false)
    } else if combined.contains("authentication failed")
        || combined.contains("http basic: access denied")
        || combined.contains("could not read username")
        || combined.contains("could not read password")
        || combined.contains("terminal prompts disabled")
        || combined.contains("fatal: could not") && combined.contains("username")
        || combined.contains("fatal: could not") && combined.contains("password")
        || combined.contains("support for password authentication was removed")
        || (combined.contains("remote:") && combined.contains("password authentication"))
        || (combined.contains("remote:") && combined.contains("invalid username or password"))
        || (combined.contains("remote:") && combined.contains("two-factor"))
    {
        ("git_auth_required", "auth", false)
    } else if combined.contains("saml")
        || (combined.contains("sso") && combined.contains("organization"))
        || combined.contains("resource protected")
        || combined.contains("must authorize")
        || (combined.contains("remote:") && combined.contains("sso"))
    {
        ("git_auth_sso_required", "auth", false)
    } else if combined.contains("permission denied (publickey") {
        ("git_ssh_auth_failed", "auth", false)
    } else if combined.contains("could not resolve host")
        || combined.contains("failed to connect")
        || combined.contains("connection timed out")
        || combined.contains("network is unreachable")
        || combined.contains("name or service not known")
    {
        ("git_network_error", "network", true)
    } else if combined.contains("ssl certificate problem")
        || combined.contains("server certificate verification failed")
        || (combined.contains("certificate")
            && combined.contains("verify")
            && combined.contains("failed"))
    {
        ("git_tls_error", "network", false)
    } else if combined.contains("has no upstream branch")
        || combined.contains("set the remote as upstream")
        || combined.contains("no upstream configured")
        || (combined.contains("set-upstream") && combined.contains("fatal"))
    {
        ("git_no_upstream", "validation", false)
    } else if combined.contains("no such remote")
        || (combined.contains("does not appear to be a git repository")
            && combined.contains("fatal"))
        || combined.contains("could not find remote ref")
    {
        ("git_remote_not_found", "not_found", false)
    } else if combined.contains("non-fast-forward")
        || (combined.contains("rejected") && combined.contains("fetch first"))
        || (combined.contains("rejected") && combined.contains("non-fast-forward"))
        || (combined.contains("failed to push") && combined.contains("updates were rejected"))
    {
        ("git_push_rejected", "conflict", false)
    } else if combined.contains("repository not found") {
        ("git_repo_not_found", "not_found", false)
    } else if combined.contains("detected dubious ownership in repository at")
        || (combined.contains("safe.directory") && combined.contains("git config --global"))
    {
        ("git_unsafe_repository", "safety", false)
    } else {
        ("git_failed", "unknown", false)
    };

    Some(GitFailureDetails {
        code,
        category,
        retryable,
    })
}

pub(crate) fn normalize_directory_path(value: &str) -> String {
    crate::path_utils::normalize_directory_path(value)
}

pub(crate) fn abs_path(value: &str) -> Result<PathBuf, Box<Response>> {
    let p = PathBuf::from(normalize_directory_path(value));
    if p.is_absolute() {
        Ok(p)
    } else {
        std::env::current_dir()
            .map(|directory| directory.join(p))
            .map_err(|error| {
                Box::new(git_io_error_response(
                    "resolve the current directory for a Git request",
                    &error,
                    "current_directory_failed",
                ))
            })
    }
}

pub(crate) fn is_safe_repo_rel_path(p: &str) -> bool {
    let p = p.trim();
    if p.is_empty() {
        return false;
    }
    let path = Path::new(p);
    if path.is_absolute() {
        return false;
    }
    for c in path.components() {
        match c {
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return false,
            _ => {}
        }
    }
    true
}

pub(crate) fn path_slash(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

pub(crate) fn rel_path_slash(base: &Path, child: &Path) -> String {
    if let Ok(r) = child.strip_prefix(base) {
        let s = path_slash(r);
        let trimmed = s.trim_matches('/');
        if trimmed.is_empty() {
            return ".".to_string();
        }
        return trimmed.to_string();
    }
    path_slash(child)
}

pub(crate) async fn git_config_get(
    directory: Option<&Path>,
    scope: &str,
    key: &str,
) -> Option<String> {
    let mut cmd = Command::new("git");
    cmd.arg("config");
    cmd.arg(scope);
    cmd.arg("--get");
    cmd.arg(key);
    if let Some(dir) = directory {
        cmd.current_dir(dir);
    }
    cmd.stdin(Stdio::null());
    cmd.stdout(Stdio::piped());
    cmd.stderr(Stdio::null());
    let out =
        match agena_process::output(cmd, std::time::Duration::from_secs(10), 1024 * 1024).await {
            Ok(output) => output,
            Err(error) => {
                tracing::warn!(
                    config_scope = scope,
                    config_key = key,
                    diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                        "read an optional Git configuration value",
                        &error,
                    ),
                    "optional Git configuration value is unavailable"
                );
                return None;
            }
        };
    if !out.status.success() {
        return None;
    }
    let v = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if v.is_empty() { None } else { Some(v) }
}

#[cfg(test)]
mod safety_tests {
    use super::*;

    #[test]
    fn git_error_truncation_handles_utf8_at_every_byte_boundary() {
        let message = "路径❄️文件名".repeat(12);
        for max in 0..message.len() {
            let shortened = truncate_for_payload(&message, max);
            let prefix = shortened
                .strip_suffix("\n...(truncated)")
                .expect("an over-budget message must be marked truncated");
            assert!(message.starts_with(prefix), "{shortened:?}");
            assert!(prefix.len() <= max);
        }
        assert_eq!(truncate_for_payload(&message, message.len()), message);
    }

    #[test]
    fn adjacent_git_urls_do_not_leak_the_second_credentials() {
        let message = "fatal: https://alice:token-one@a.invalid https://bob:token-two@b.invalid";
        let redacted = redact_git_output(message);
        assert!(
            !redacted.contains("token-one") && !redacted.contains("token-two"),
            "{redacted}"
        );
        assert!(redacted.contains("https://***@a.invalid"), "{redacted}");
        assert!(redacted.contains("https://***@b.invalid"), "{redacted}");
    }

    #[test]
    fn incomplete_url_credentials_are_redacted_without_changing_a_host_and_port() {
        for suffix in ["", " next diagnostic"] {
            let output = format!("clone https://host:8080/path@revision https://user:pass{suffix}");
            assert_eq!(
                redact_git_output(&output),
                format!("clone https://host:8080/path@revision https://***{suffix}")
            );
        }
    }

    #[tokio::test]
    async fn failure_payloads_redact_credentials_before_the_16000_byte_cutoff() {
        let url = "https://account:secret-token@host.invalid/path";
        let authority_end = url.find('@').unwrap();
        for cutoff in "https://".len()..=authority_end + 1 {
            let output = format!("{} {url}", "x".repeat(16_000 - cutoff - 1));
            let response = map_git_failure(1, &output, &output).unwrap();
            let bytes = axum::body::to_bytes(response.into_body(), 64 * 1024)
                .await
                .unwrap();
            let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            for key in ["error", "stdout", "stderr"] {
                let payload = body[key].as_str().unwrap();
                assert_eq!(payload.as_bytes().get(16_000 - cutoff), Some(&b'h'));
                assert!(
                    !payload.contains("account") && !payload.contains("secret"),
                    "{key} leaked credentials at cutoff {cutoff}"
                );
            }
        }
    }
}
