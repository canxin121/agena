//! Working directories, workspace file transfers, and git endpoints.

use super::{AgenaClient, MAX_BINARY_RESPONSE_BYTES};
use crate::error::ClientError;

impl AgenaClient {
    /// Lists additional working directories registered for `session_id`.
    pub async fn list_working_directories(
        &self,
        session: i64,
    ) -> Result<Vec<std::path::PathBuf>, ClientError> {
        self.get_json(&format!("/api/v1/sessions/{session}/working-directories"))
            .await
    }

    /// Lists additional working directories (alias for session working-directory inspection).
    pub async fn working_directories(
        &self,
        session: i64,
    ) -> Result<agena_domain::SessionWorkingDirectoriesView, ClientError> {
        self.get_json(&format!(
            "/api/v1/sessions/{session}/working-directories?detailed=true"
        ))
        .await
    }

    /// Registers an additional working directory for `session_id` with default access.
    pub async fn register_working_directory(
        &self,
        session: i64,
        path: std::path::PathBuf,
    ) -> Result<agena_domain::SessionWorkingDirectoryRegistration, ClientError> {
        self.register_working_directory_with_access(
            session,
            path,
            agena_domain::SessionWorkingDirectoryAccess::Inherit,
        )
        .await
    }

    /// Registers an additional working directory for `session_id` with an explicit access mode.
    pub async fn register_working_directory_with_access(
        &self,
        session: i64,
        path: std::path::PathBuf,
        access: agena_domain::SessionWorkingDirectoryAccess,
    ) -> Result<agena_domain::SessionWorkingDirectoryRegistration, ClientError> {
        self.post_json(
            &format!("/api/v1/sessions/{session}/working-directories"),
            agena_domain::RegisterSessionWorkingDirectory { path, access },
        )
        .await
    }

    /// Removes a previously registered working directory from `session_id`.
    pub async fn remove_working_directory(
        &self,
        session: i64,
        path: std::path::PathBuf,
    ) -> Result<agena_domain::SessionWorkingDirectoryRemoval, ClientError> {
        let endpoint = self.endpoint(&format!("/api/v1/sessions/{session}/working-directories"));
        let body = serde_json::to_value(agena_domain::RemoveSessionWorkingDirectory { path })?;
        let response = self
            .send_request(reqwest::Method::DELETE, endpoint, Some(&body), None)
            .await?;
        self.parse_json(response).await
    }

    /// Read a server-owned workspace file tree.
    pub async fn workspace_file_tree(
        &self,
        workspace_id: i64,
        path: Option<&str>,
        depth: usize,
        limit: usize,
        respect_ignores: bool,
    ) -> Result<agena_api::resource::WorkspaceFileTreeResource, ClientError> {
        let mut url = self.endpoint(&format!("/api/v1/workspaces/{workspace_id}/files"));
        {
            let mut query = url.query_pairs_mut();
            if let Some(path) = path.filter(|path| !path.trim().is_empty()) {
                query.append_pair("path", path);
            }
            query.append_pair("depth", &depth.to_string());
            query.append_pair("limit", &limit.to_string());
            if respect_ignores {
                query.append_pair("respect_ignores", "true");
            }
        }
        let response = self
            .send_request(reqwest::Method::GET, url, None, None)
            .await?;
        self.parse_json(response).await
    }

    /// Upload one client-local file into the server-owned workspace's managed
    /// upload directory. The returned resource contains the server-managed path
    /// clients should preserve verbatim as a `WorkspacePath` reference.
    pub async fn upload_workspace_file(
        &self,
        workspace_id: i64,
        filename: &str,
        data_base64: &str,
        mime: Option<&str>,
    ) -> Result<agena_api::resource::WorkspaceFileUploadResource, ClientError> {
        self.post_json(
            &format!("/api/v1/workspaces/{workspace_id}/files"),
            serde_json::json!({
                "filename": filename,
                "data_base64": data_base64,
                "mime": mime,
            }),
        )
        .await
    }

    /// Uploads a binary or text file attachment into `session_id`.
    pub async fn upload_session_file(
        &self,
        session_id: i64,
        filename: &str,
        data_base64: &str,
        mime: Option<&str>,
    ) -> Result<agena_api::resource::WorkspaceFileUploadResource, ClientError> {
        self.post_json(
            &format!("/api/v1/sessions/{session_id}/attachments"),
            serde_json::json!({
                "filename": filename,
                "data_base64": data_base64,
                "mime": mime,
            }),
        )
        .await
    }

    /// Download bytes from the server-owned workspace. The returned filename
    /// is reduced to a client-safe final path component even if the remote
    /// server sends an unsafe Content-Disposition header.
    pub async fn download_workspace_file(
        &self,
        workspace_id: i64,
        path: &str,
    ) -> Result<(String, Vec<u8>), ClientError> {
        let mut url = self.endpoint(&format!("/api/v1/workspaces/{workspace_id}/download"));
        url.query_pairs_mut().append_pair("path", path);
        self.download_binary_file(url).await
    }

    /// Download a session-visible attachment. `path` may be a workspace file,
    /// generated artifact path, or opaque `agena:media:v1:` reference. The server
    /// checks the appropriate workspace/history membership before reading.
    pub async fn download_session_media_file(
        &self,
        session_id: i64,
        path: &str,
    ) -> Result<(String, Vec<u8>), ClientError> {
        self.download_session_media_file_with_limit(session_id, path, MAX_BINARY_RESPONSE_BYTES)
            .await
    }

    /// Download session-visible media with a caller-selected response-byte
    /// budget. The effective limit is the smaller of `max_bytes` and the
    /// client's 100 MiB hard limit. Both declared lengths and streamed chunks
    /// are checked before being accumulated; an oversized file is an error,
    /// never a successful truncated download.
    pub async fn download_session_media_file_with_limit(
        &self,
        session_id: i64,
        path: &str,
        max_bytes: usize,
    ) -> Result<(String, Vec<u8>), ClientError> {
        let mut url = self.endpoint(&format!("/api/v1/sessions/{session_id}/media"));
        url.query_pairs_mut().append_pair("path", path);
        self.download_binary_file_with_limit(url, max_bytes).await
    }

    async fn download_binary_file(&self, url: url::Url) -> Result<(String, Vec<u8>), ClientError> {
        self.download_binary_file_with_limit(url, MAX_BINARY_RESPONSE_BYTES)
            .await
    }

    async fn download_binary_file_with_limit(
        &self,
        url: url::Url,
        max_bytes: usize,
    ) -> Result<(String, Vec<u8>), ClientError> {
        let max_bytes = max_bytes.min(MAX_BINARY_RESPONSE_BYTES);
        let limit_error = || {
            ClientError::Protocol(if max_bytes == MAX_BINARY_RESPONSE_BYTES {
                "workspace download exceeds the 100 MiB client limit".to_owned()
            } else {
                format!("media download exceeds the {max_bytes} byte client limit")
            })
        };
        let mut response = self
            .send_request(reqwest::Method::GET, url, None, None)
            .await?;
        if !response.status().is_success() {
            let _: serde_json::Value = self.parse_json(response).await?;
            unreachable!("a non-success response cannot decode as success JSON");
        }
        if response
            .content_length()
            .is_some_and(|length| length > max_bytes as u64)
        {
            return Err(limit_error());
        }
        let filename = response
            .headers()
            .get(reqwest::header::CONTENT_DISPOSITION)
            .and_then(|value| value.to_str().ok())
            .and_then(download_filename)
            .unwrap_or_else(|| "workspace-file".to_owned());
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            if bytes.len().saturating_add(chunk.len()) > max_bytes {
                return Err(limit_error());
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok((filename, bytes))
    }

    /// Fetches the Git repository status for the default workspace.
    pub async fn git_status(&self) -> Result<agena_api::resource::GitStatusResource, ClientError> {
        self.get_json("/api/v1/git/status").await
    }

    /// Bounded workbench status shared by terminal and browser clients.
    pub async fn workspace_git_status(
        &self,
        directory: &str,
        offset: usize,
        summary: bool,
    ) -> Result<serde_json::Value, ClientError> {
        let mut url = self.endpoint("/api/v1/workbench/git/status");
        url.query_pairs_mut()
            .append_pair("directory", directory)
            .append_pair("offset", &offset.to_string())
            .append_pair("limit", "40")
            .append_pair("summary", if summary { "true" } else { "false" })
            .append_pair("includeDiffStats", "false");
        let response = self
            .send_request(reqwest::Method::GET, url, None, None)
            .await?;
        self.parse_json(response).await
    }

    /// One file only; untracked files and binary patches use server semantics.
    pub async fn workspace_git_diff(
        &self,
        directory: &str,
        path: &str,
        staged: bool,
        max_bytes: usize,
        old_path: Option<&str>,
    ) -> Result<serde_json::Value, ClientError> {
        let mut url = self.endpoint("/api/v1/workbench/git/diff");
        url.query_pairs_mut()
            .append_pair("directory", directory)
            .append_pair("path", path)
            .append_pair("staged", if staged { "true" } else { "false" })
            .append_pair("contextLines", "3")
            .append_pair("maxBytes", &max_bytes.to_string());
        if let Some(old_path) = old_path {
            url.query_pairs_mut().append_pair("oldPath", old_path);
        }
        let response = self
            .send_request(reqwest::Method::GET, url, None, None)
            .await?;
        self.parse_json(response).await
    }

    /// Creates a Git commit in the default workspace.
    pub async fn create_git_commit(
        &self,
        message: String,
    ) -> Result<agena_api::resource::GitCommitResource, ClientError> {
        self.create_git_commit_in_workspace(None, message).await
    }

    /// Creates a Git commit in a specific workspace by `workspace_id`.
    pub async fn create_git_commit_in_workspace(
        &self,
        workspace_id: Option<i64>,
        message: String,
    ) -> Result<agena_api::resource::GitCommitResource, ClientError> {
        self.post_json(
            "/api/v1/git/commits",
            serde_json::json!({ "workspace_id": workspace_id, "message": message }),
        )
        .await
    }

    /// Creates a Git pull request from the default workspace.
    pub async fn create_git_pull_request(
        &self,
        title: String,
        body: Option<String>,
        base: Option<String>,
        head: Option<String>,
    ) -> Result<agena_api::resource::GitPullRequestResource, ClientError> {
        self.create_git_pull_request_in_workspace(None, title, body, base, head)
            .await
    }

    /// Creates a Git pull request from a specific workspace by `workspace_id`.
    pub async fn create_git_pull_request_in_workspace(
        &self,
        workspace_id: Option<i64>,
        title: String,
        body: Option<String>,
        base: Option<String>,
        head: Option<String>,
    ) -> Result<agena_api::resource::GitPullRequestResource, ClientError> {
        self.post_json(
            "/api/v1/git/pull-requests",
            serde_json::json!({
                "workspace_id": workspace_id,
                "title": title,
                "body": body,
                "base": base,
                "head": head,
            }),
        )
        .await
    }
}

pub(super) fn sanitize_download_filename(value: &str) -> String {
    let name = agena_domain::safe_attachment_filename(value);
    if name.is_empty() {
        "workspace-file".into()
    } else {
        name
    }
}

// RFC 6266: prefer UTF-8 filename*; percent decoding is NOT form decoding
// (a literal '+' in a filename must not become a space).
pub(super) fn download_filename(value: &str) -> Option<String> {
    let mut fallback = None;
    for parameter in value.split(';').skip(1) {
        let Some((key, value)) = parameter.trim().split_once('=') else {
            continue;
        };
        let value = value.trim().trim_matches('"');
        if key.trim().eq_ignore_ascii_case("filename*") {
            let mut fields = value.splitn(3, '\'');
            let charset = fields.next().unwrap_or_default();
            let _language = fields.next();
            let Some(encoded) = fields.next() else {
                continue;
            };
            if !charset.eq_ignore_ascii_case("UTF-8") {
                continue;
            }
            let mut bytes = Vec::new();
            let mut input = encoded.as_bytes().iter().copied();
            let mut valid = true;
            while let Some(byte) = input.next() {
                if byte == b'%' {
                    let pair = input.next().zip(input.next()).and_then(|(a, b)| {
                        char::from(a)
                            .to_digit(16)
                            .zip(char::from(b).to_digit(16))
                            .map(|(a, b)| (a * 16 + b) as u8)
                    });
                    match pair {
                        Some(byte) => bytes.push(byte),
                        None => {
                            valid = false;
                            break;
                        }
                    }
                } else {
                    bytes.push(byte);
                }
            }
            if valid && let Ok(name) = String::from_utf8(bytes) {
                return Some(sanitize_download_filename(&name));
            }
        } else if key.trim().eq_ignore_ascii_case("filename") {
            fallback = Some(sanitize_download_filename(value));
        }
    }
    fallback
}
