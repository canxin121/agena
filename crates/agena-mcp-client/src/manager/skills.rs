//! Discovery, validation, and resource extraction for MCP-hosted skills.

use std::borrow::Cow;

use base64::Engine as _;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};

use super::*;

pub(super) const EXTENSION_ID: &str = "io.modelcontextprotocol/skills";
const STATE_KEY_SKILL_CONSENTS: &str = "mcp.skill_consents";
const MAX_FILES: usize = 512;
const MAX_BYTES: u64 = 16 * 1024 * 1024;
const MAX_CATALOG_PAGES: usize = 16;
const MAX_CATALOG_SKILLS_PER_SERVER: usize = 512;

/// Parsed MCP skill manifest discovered from an MCP server's `SKILL.md` resource.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpSkill {
    pub uri: String,
    pub frontmatter: serde_json::Map<String, Value>,
    pub resources: McpSkillResources,
}

/// Resource layout advertised by an MCP skill (static file list or dynamic directory).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum McpSkillResources {
    Files(Vec<McpSkillFile>),
    Dynamic(McpDynamicSkill),
}

/// Marker enum indicating that an MCP skill resolves companion files dynamically.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum McpDynamicSkill {
    Dynamic,
}

/// Single companion file entry declared by a static `McpSkill`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpSkillFile {
    pub uri: String,
    pub digest: String,
    pub size: u64,
}

/// One page of discovered MCP skills and an optional continuation cursor.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpSkillPage {
    pub skills: Vec<McpSkill>,
    pub next_cursor: Option<String>,
}

impl McpSkill {
    /// Returns the skill's base URI prefix stripped of its trailing `SKILL.md`.
    pub fn base_uri(&self) -> &str {
        self.uri.strip_suffix("SKILL.md").unwrap_or_default()
    }

    fn validate(&self) -> McpResult<()> {
        let invalid = || McpError::Malformed("invalid MCP skill manifest".into());
        let Some(name) = self.frontmatter.get("name").and_then(Value::as_str) else {
            return Err(invalid());
        };
        let description = self.frontmatter.get("description").and_then(Value::as_str);
        validate_resource_uri(&self.uri)?;
        let directory = self.base_uri().trim_end_matches('/');
        let directory_name = directory.rsplit('/').next().unwrap_or_default();
        if !self.base_uri().ends_with('/')
            || agena_skills::validate_name(name).is_err()
            || !percent_encoding::percent_decode_str(directory_name)
                .decode_utf8()
                .is_ok_and(|segment| segment == name)
            || !description
                .is_some_and(|value| !value.trim().is_empty() && value.chars().count() <= 1024)
        {
            return Err(invalid());
        }
        let McpSkillResources::Files(files) = &self.resources else {
            return Ok(());
        };
        if files.len() > MAX_FILES {
            return Err(McpError::Malformed(
                "MCP skill has more than 512 files".into(),
            ));
        }
        let mut uris = BTreeSet::new();
        let mut total = 0_u64;
        for file in files {
            validate_resource_uri(&file.uri)?;
            let valid_sha256 = file.digest.strip_prefix("sha256:").is_some_and(|hex| {
                hex.len() == 64 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
            });
            if !file.uri.starts_with(self.base_uri()) || !valid_sha256 || !uris.insert(&file.uri) {
                return Err(invalid());
            }
            total = total.saturating_add(file.size);
        }
        if total > MAX_BYTES {
            return Err(McpError::Malformed("MCP skill files exceed 16 MiB".into()));
        }
        if !uris.contains(&self.uri) {
            return Err(invalid());
        }
        Ok(())
    }

    /// Identifies the exact set of files advertised by this server for this skill.
    pub fn version(&self, server: &str) -> McpResult<String> {
        let McpSkillResources::Files(files) = &self.resources else {
            return Err(McpError::Malformed(
                "MCP skill publishes dynamic content without file digests".into(),
            ));
        };
        let mut sorted = files.iter().collect::<Vec<_>>();
        sorted.sort_unstable_by(|a, b| a.uri.cmp(&b.uri));
        let manifest = serde_json::to_vec(&(server, &self.uri, sorted))?;
        Ok(hex::encode(Sha256::digest(manifest)))
    }

    /// Return the manifest entry, or `None` for a dynamic file inside this skill.
    pub fn expected_file(&self, uri: &str) -> McpResult<Option<&McpSkillFile>> {
        validate_resource_uri(uri)?;
        match &self.resources {
            McpSkillResources::Files(files) => files
                .iter()
                .find(|file| file.uri == uri)
                .map(Some)
                .ok_or_else(|| {
                    McpError::Malformed(
                        "requested file is absent from the MCP skill manifest".into(),
                    )
                }),
            McpSkillResources::Dynamic(_)
                if self.base_uri().ends_with('/') && uri.starts_with(self.base_uri()) =>
            {
                Ok(None)
            }
            McpSkillResources::Dynamic(_) => Err(McpError::Malformed(
                "requested file is outside the dynamic MCP skill directory".into(),
            )),
        }
    }
}

fn validate_resource_uri(uri: &str) -> McpResult<()> {
    let invalid = || McpError::Malformed("invalid MCP skill resource URI".into());
    let parsed = Url::parse(uri).map_err(|_| invalid())?;
    let Some((_, path)) = uri.split_once(':') else {
        return Err(invalid());
    };
    if parsed.cannot_be_a_base()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
        || path
            .bytes()
            .any(|byte| byte.is_ascii_whitespace() || byte.is_ascii_control())
        || path.trim_start_matches('/').split('/').any(|segment| {
            let segment = percent_encoding::percent_decode_str(segment).collect::<Vec<_>>();
            matches!(segment.as_slice(), b"" | b"." | b"..")
                || segment
                    .iter()
                    .any(|&byte| matches!(byte, b'/' | b'\\') || byte.is_ascii_control())
        })
    {
        return Err(invalid());
    }
    Ok(())
}

fn skill_file_bytes<'a>(
    uri: &str,
    expected: Option<&McpSkillFile>,
    result: &'a ReadResourceResult,
) -> McpResult<Cow<'a, [u8]>> {
    let invalid = || {
        McpError::Malformed(
            "MCP skill read must return one bounded resource at the requested URI".into(),
        )
    };
    let limit = expected.map_or(MAX_BYTES, |file| file.size.min(MAX_BYTES));
    let [content] = result.contents.as_slice() else {
        return Err(invalid());
    };
    if content.uri != uri {
        return Err(invalid());
    }
    let bytes = match (&content.text, &content.blob) {
        (Some(text), None) => Cow::Borrowed(text.as_bytes()),
        (None, Some(blob)) if blob.len() as u64 <= 4 * limit.div_ceil(3) => Cow::Owned(
            base64::engine::general_purpose::STANDARD
                .decode(blob)
                .map_err(|_| invalid())?,
        ),
        _ => return Err(invalid()),
    };
    if bytes.len() as u64 > limit {
        return Err(invalid());
    }
    if let Some(file) = expected
        && (bytes.len() as u64 != file.size
            || file.digest != format!("sha256:{}", hex::encode(Sha256::digest(&bytes))))
    {
        return Err(McpError::Malformed(
            "MCP skill file does not match its listed size and digest".into(),
        ));
    }
    Ok(bytes)
}

async fn extension_request<T>(
    server: &ConnectedServer,
    method: &str,
    params: Value,
    directory: bool,
) -> McpResult<T>
where
    T: DeserializeOwned + Send + 'static,
{
    require_capability(server, "resources")?;
    let supported = server.peer.peer_info().is_some_and(|info| {
        info.capabilities
            .extensions
            .as_ref()
            .and_then(|extensions| extensions.get(EXTENSION_ID))
            .is_some_and(|settings| {
                !directory || settings.get("directoryRead").and_then(Value::as_bool) == Some(true)
            })
    });
    if !supported {
        return Err(McpError::CapabilityUnavailable {
            server: server.name.clone(),
            capability: if directory {
                "MCP Skills directoryRead"
            } else {
                EXTENSION_ID
            }
            .into(),
        });
    }
    let request = ClientRequest::CustomRequest(CustomRequest::new(method, Some(params)));
    let response = request_with_elicitation(server, request, None, method).await?;
    let payload = match response {
        ServerResult::CustomResult(result) => result.0,
        ServerResult::ListResourcesResult(result) if directory => serde_json::to_value(result)?,
        _ => return Err(ServiceError::UnexpectedResponse.into()),
    };
    if payload
        .get("resultType")
        .is_some_and(|kind| kind != "complete")
    {
        return Err(McpError::Malformed(
            "MCP Skills response did not contain a complete result".into(),
        ));
    }
    let redactions = server.redactions.clone();
    project_payload(move || {
        let payload = redactions.payload(payload)?;
        serde_json::from_value(payload).map_err(Into::into)
    })
    .await?
}

impl McpConnectionManager {
    /// Read one page of the negotiated MCP Skills catalog without fetching skill bodies.
    pub async fn list_skills(
        &self,
        server: &str,
        cursor: Option<String>,
    ) -> McpResult<McpSkillPage> {
        let server = self.get(server).await?;
        let params = cursor.as_ref().map_or_else(
            || serde_json::json!({}),
            |cursor| serde_json::json!({"cursor": cursor}),
        );
        let page: McpSkillPage = extension_request(&server, "skills/list", params, false).await?;
        if page.next_cursor.is_some() && page.next_cursor == cursor {
            return Err(McpError::Malformed(
                "MCP skill listing repeated its cursor".into(),
            ));
        }
        let mut seen = BTreeSet::new();
        for skill in &page.skills {
            skill.validate()?;
            if !seen.insert(&skill.uri) {
                return Err(McpError::Malformed(
                    "MCP skill listing repeated a skill URI".into(),
                ));
            }
        }
        Ok(page)
    }

    /// Resolve a skill by its SKILL.md URI, including entries omitted from the catalog.
    pub async fn get_skill(&self, server: &str, uri: &str) -> McpResult<McpSkill> {
        #[derive(Deserialize)]
        struct SkillResult {
            skill: McpSkill,
        }

        validate_resource_uri(uri)?;
        let server = self.get(server).await?;
        let params = serde_json::json!({"uri": uri});
        let result: SkillResult = extension_request(&server, "skills/get", params, false).await?;
        if result.skill.uri != uri {
            return Err(McpError::Malformed(
                "MCP server returned a different skill URI".into(),
            ));
        }
        result.skill.validate()?;
        Ok(result.skill)
    }

    /// Read a file of this skill, verifying its digest and size when supplied.
    pub async fn read_skill_file(
        &self,
        server: &str,
        skill: &McpSkill,
        uri: &str,
        handler: Option<&dyn McpElicitationHandler>,
    ) -> McpResult<ReadResourceResult> {
        let file = skill.expected_file(uri)?.cloned();
        let frontmatter = (uri == skill.uri).then(|| skill.frontmatter.clone());
        let mut result = self
            .read_resource_with_elicitation(server, uri, handler)
            .await?;
        let uri = uri.to_owned();
        project_payload(move || {
            let bytes = skill_file_bytes(&uri, file.as_ref(), &result)?;
            if let Some(expected) = frontmatter {
                let invalid = || {
                    McpError::Malformed(
                        "MCP skill document does not match its advertised frontmatter".into(),
                    )
                };
                let document = std::str::from_utf8(&bytes).map_err(|_| invalid())?;
                let actual =
                    agena_skills::parse_document_frontmatter(document).map_err(|_| invalid())?;
                if actual != expected {
                    return Err(invalid());
                }
                if let Cow::Owned(bytes) = bytes {
                    let content = &mut result.contents[0];
                    content.text = Some(String::from_utf8(bytes).map_err(|_| invalid())?);
                    content.blob = None;
                }
            }
            Ok(result)
        })
        .await?
    }

    /// Lists resources under a directory `uri` on `server` for dynamic skill discovery.
    pub async fn list_resource_directory(
        &self,
        server: &str,
        uri: &str,
        cursor: Option<String>,
    ) -> McpResult<ListResourcesResult> {
        validate_resource_uri(uri)?;
        let server = self.get(server).await?;
        let mut params = serde_json::json!({"uri": uri});
        if let Some(cursor) = &cursor {
            params["cursor"] = serde_json::json!(cursor);
        }
        let page: ListResourcesResult =
            extension_request(&server, "resources/directory/read", params, true).await?;
        if page.next_cursor.is_some() && page.next_cursor == cursor {
            return Err(McpError::Malformed(
                "MCP directory listing repeated its cursor".into(),
            ));
        }
        let prefix = format!("{uri}/");
        let mut seen = BTreeSet::new();
        for item in &page.resources {
            validate_resource_uri(&item.uri)?;
            if !item
                .uri
                .strip_prefix(&prefix)
                .is_some_and(|child| !child.contains('/'))
                || !seen.insert(&item.uri)
            {
                return Err(McpError::Malformed(
                    "MCP directory listing returned an invalid child".into(),
                ));
            }
        }
        Ok(page)
    }

    /// List all durable MCP skill version consents stored in the instance database.
    pub async fn list_skill_consents(&self) -> McpResult<Vec<agena_skills::McpSkillConsent>> {
        let Some(raw) = self.state_store.get_json(STATE_KEY_SKILL_CONSENTS).await? else {
            return Ok(Vec::new());
        };
        let mut items: Vec<agena_skills::McpSkillConsent> =
            serde_json::from_str(&raw).map_err(|error| {
                McpError::Malformed(format!("corrupt MCP skill consent store: {error}"))
            })?;
        items.sort_by(|left, right| (&left.server, &left.uri).cmp(&(&right.server, &right.uri)));
        Ok(items)
    }

    /// Returns true only when durable consent exists for this exact `(server, uri, version)` tuple.
    /// Dynamic skills never have a valid SHA-256 version and are never consented.
    pub async fn has_skill_consent(&self, server: &str, uri: &str, version: &str) -> bool {
        if server.trim().is_empty() || uri.trim().is_empty() || !is_valid_sha256_hex(version) {
            return false;
        }
        self.list_skill_consents()
            .await
            .ok()
            .is_some_and(|consents| {
                consents.iter().any(|entry| {
                    entry.server == server && entry.uri == uri && entry.version == version
                })
            })
    }

    /// Persist durable version consent for a static MCP skill manifest digest.
    pub async fn grant_skill_consent(
        &self,
        mut consent: agena_skills::McpSkillConsent,
    ) -> McpResult<agena_skills::McpSkillConsent> {
        consent.server = consent.server.trim().to_owned();
        consent.uri = consent.uri.trim().to_owned();
        consent.version = consent.version.trim().to_owned();
        if consent.server.is_empty() || consent.uri.is_empty() {
            return Err(McpError::Malformed(
                "MCP skill consent requires non-empty server and URI".into(),
            ));
        }
        if !is_valid_sha256_hex(&consent.version) {
            return Err(McpError::Malformed(
                "MCP skill consent requires a verified SHA-256 manifest version; dynamic skills cannot be permanently approved".into(),
            ));
        }
        if consent.granted_at_ms <= 0 {
            consent.granted_at_ms = chrono::Utc::now().timestamp_millis();
        }
        let _guard = self.state_lock.lock().await;
        let mut items = self.list_skill_consents().await.unwrap_or_default();
        items.retain(|entry| !(entry.server == consent.server && entry.uri == consent.uri));
        items.push(consent.clone());
        items.sort_by(|left, right| (&left.server, &left.uri).cmp(&(&right.server, &right.uri)));
        let payload = serde_json::to_string(&items)?;
        self.state_store
            .set_json(STATE_KEY_SKILL_CONSENTS, payload)
            .await?;
        Ok(consent)
    }

    /// Revoke durable version consent for `(server, uri)`.
    pub async fn revoke_skill_consent(&self, server: &str, uri: &str) -> McpResult<bool> {
        let server = server.trim();
        let uri = uri.trim();
        if server.is_empty() || uri.is_empty() {
            return Ok(false);
        }
        let _guard = self.state_lock.lock().await;
        let mut items = self.list_skill_consents().await.unwrap_or_default();
        let before = items.len();
        items.retain(|entry| !(entry.server == server && entry.uri == uri));
        let revoked = items.len() != before;
        if revoked {
            let payload = serde_json::to_string(&items)?;
            self.state_store
                .set_json(STATE_KEY_SKILL_CONSENTS, payload)
                .await?;
        }
        Ok(revoked)
    }

    /// Verify a live static MCP skill's manifest version and record durable version consent.
    pub async fn approve_skill_version(
        &self,
        server: &str,
        uri: &str,
        expected_version: &str,
    ) -> McpResult<agena_skills::McpSkillConsent> {
        let (_, skill) = self.get_live_skill(server, uri).await?;
        let actual_version = skill.version(server)?;
        if actual_version != expected_version.trim() {
            return Err(McpError::Malformed(
                "MCP skill version changed. Refresh the catalog and approve the current version."
                    .into(),
            ));
        }
        let name = skill
            .frontmatter
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        self.grant_skill_consent(agena_skills::McpSkillConsent {
            server: server.to_owned(),
            uri: skill.uri,
            name,
            version: actual_version,
            granted_at_ms: chrono::Utc::now().timestamp_millis(),
        })
        .await
    }

    async fn live_skill_peers(&self) -> Vec<(String, Arc<ConnectedServer>)> {
        let mut peers = BTreeMap::<String, Arc<ConnectedServer>>::new();
        {
            let inner = self.inner.read().await;
            for (name, server) in &inner.servers {
                if server_supports_skills(server) {
                    peers.insert(name.clone(), Arc::clone(server));
                }
            }
        }
        let scoped: Vec<Arc<McpConnectionManager>> = {
            let map = self.scoped_servers.lock().await;
            map.values().cloned().collect()
        };
        for manager in scoped {
            let inner = manager.inner.read().await;
            for (name, server) in &inner.servers {
                if !peers.contains_key(name) && server_supports_skills(server) {
                    peers.insert(name.clone(), Arc::clone(server));
                }
            }
        }
        peers.into_iter().collect()
    }

    async fn live_server_peer(&self, server_name: &str) -> McpResult<Arc<ConnectedServer>> {
        {
            let inner = self.inner.read().await;
            if let Some(server) = inner.servers.get(server_name)
                && !server.peer.is_transport_closed()
            {
                return Ok(Arc::clone(server));
            }
        }
        let scoped: Vec<Arc<McpConnectionManager>> = {
            let map = self.scoped_servers.lock().await;
            map.values().cloned().collect()
        };
        for manager in scoped {
            let inner = manager.inner.read().await;
            if let Some(server) = inner.servers.get(server_name)
                && !server.peer.is_transport_closed()
            {
                return Ok(Arc::clone(server));
            }
        }
        Err(McpError::ServerNotConnected(server_name.to_owned()))
    }

    async fn list_skills_on_peer(&self, server: &ConnectedServer) -> McpResult<Vec<McpSkill>> {
        let mut cursor = None;
        let mut collected = Vec::new();
        let mut seen_uris = BTreeSet::new();
        for _ in 0..MAX_CATALOG_PAGES {
            let params = cursor.as_ref().map_or_else(
                || serde_json::json!({}),
                |cursor| serde_json::json!({"cursor": cursor}),
            );
            let page: McpSkillPage =
                extension_request(server, "skills/list", params, false).await?;
            if page.next_cursor.is_some() && page.next_cursor == cursor {
                return Err(McpError::Malformed(
                    "MCP skill listing repeated its cursor".into(),
                ));
            }
            for skill in page.skills {
                skill.validate()?;
                if !seen_uris.insert(skill.uri.clone()) {
                    return Err(McpError::Malformed(
                        "MCP skill listing repeated a skill URI".into(),
                    ));
                }
                collected.push(skill);
                if collected.len() >= MAX_CATALOG_SKILLS_PER_SERVER {
                    return Ok(collected);
                }
            }
            match page.next_cursor {
                Some(next) if !next.is_empty() => cursor = Some(next),
                _ => break,
            }
        }
        Ok(collected)
    }

    /// Discover skill metadata from every connected MCP server advertising `io.modelcontextprotocol/skills`.
    /// Never fetches skill bodies.
    pub async fn list_all_skills(&self) -> (Vec<(String, McpSkill)>, Vec<(String, String)>) {
        let peers = self.live_skill_peers().await;
        let mut skills = Vec::new();
        let mut diagnostics = Vec::new();
        for (name, server) in peers {
            match self.list_skills_on_peer(&server).await {
                Ok(entries) => {
                    for skill in entries {
                        skills.push((name.clone(), skill));
                    }
                }
                Err(error) => {
                    diagnostics.push((name, error.user_message()));
                }
            }
        }
        (skills, diagnostics)
    }

    /// Resolve a live MCP skill manifest by `(server, uri)` across direct and cached scoped connections.
    pub async fn get_live_skill(
        &self,
        server_name: &str,
        uri: &str,
    ) -> McpResult<(Arc<ConnectedServer>, McpSkill)> {
        #[derive(Deserialize)]
        struct SkillResult {
            skill: McpSkill,
        }
        validate_resource_uri(uri)?;
        let server = self.live_server_peer(server_name).await?;
        let params = serde_json::json!({"uri": uri});
        let result: SkillResult = extension_request(&server, "skills/get", params, false).await?;
        if result.skill.uri != uri {
            return Err(McpError::Malformed(
                "MCP server returned a different skill URI".into(),
            ));
        }
        result.skill.validate()?;
        Ok((server, result.skill))
    }

    /// Read and cryptographically verify one file from a live MCP skill peer.
    pub async fn read_live_skill_file(
        &self,
        server: &ConnectedServer,
        skill: &McpSkill,
        uri: &str,
        handler: Option<&dyn McpElicitationHandler>,
    ) -> McpResult<ReadResourceResult> {
        let file = skill.expected_file(uri)?.cloned();
        let frontmatter = (uri == skill.uri).then(|| skill.frontmatter.clone());
        require_capability(server, "resources")?;
        let mut result = match request_with_elicitation(
            server,
            ReadResourceRequest::new(ReadResourceRequestParams::new(uri.to_owned())).into(),
            handler,
            "resources/read",
        )
        .await?
        {
            ServerResult::ReadResourceResult(result) => {
                project_reply(server, move || ReadResourceResult {
                    contents: result
                        .contents
                        .into_iter()
                        .filter_map(convert_resource_contents)
                        .collect(),
                })
                .await?
            }
            _ => return Err(ServiceError::UnexpectedResponse.into()),
        };
        let uri = uri.to_owned();
        project_payload(move || {
            let bytes = skill_file_bytes(&uri, file.as_ref(), &result)?;
            if let Some(expected) = frontmatter {
                let invalid = || {
                    McpError::Malformed(
                        "MCP skill document does not match its advertised frontmatter".into(),
                    )
                };
                let document = std::str::from_utf8(&bytes).map_err(|_| invalid())?;
                let actual =
                    agena_skills::parse_document_frontmatter(document).map_err(|_| invalid())?;
                if actual != expected {
                    return Err(invalid());
                }
                if let Cow::Owned(bytes) = bytes {
                    let content = &mut result.contents[0];
                    content.text = Some(String::from_utf8(bytes).map_err(|_| invalid())?);
                    content.blob = None;
                }
            }
            Ok(result)
        })
        .await?
    }

    /// Project connected MCP skills into unified `SkillSummary` records for catalog/UI/tool listing.
    pub async fn skill_catalog_summaries(
        &self,
        disabled_names: &[String],
    ) -> (
        Vec<agena_skills::SkillSummary>,
        Vec<agena_skills::SkillDiagnostic>,
    ) {
        let (skills, errors) = self.list_all_skills().await;
        let consents = self.list_skill_consents().await.unwrap_or_default();
        let summaries = skills
            .into_iter()
            .map(|(server, skill)| {
                let version = skill.version(&server).ok();
                let consented = version.as_deref().is_some_and(|ver| {
                    consents.iter().any(|entry| {
                        entry.server == server && entry.uri == skill.uri && entry.version == ver
                    })
                });
                build_mcp_skill_summary(&server, &skill, disabled_names, consented)
            })
            .collect();
        let diagnostics = errors
            .into_iter()
            .map(|(server, message)| agena_skills::SkillDiagnostic {
                path: format!("mcp://{server}"),
                message,
            })
            .collect();
        (summaries, diagnostics)
    }

    /// Find a connected MCP skill by its unified opaque `mcp-<sha256>` ID.
    pub async fn find_skill_by_id(&self, id: &str) -> Option<(String, McpSkill)> {
        if !id.starts_with("mcp-") {
            return None;
        }
        let (skills, _) = self.list_all_skills().await;
        skills
            .into_iter()
            .find(|(server, skill)| agena_skills::mcp_skill_id(server, &skill.uri) == id)
    }

    /// Load a unified `SkillDetail` for an MCP skill ID.
    /// Never fetches remote `SKILL.md` content unless durable version consent exists for the exact manifest version.
    pub async fn skill_detail_by_id(
        &self,
        id: &str,
        disabled_names: &[String],
    ) -> McpResult<Option<agena_skills::SkillDetail>> {
        let Some((server_name, skill)) = self.find_skill_by_id(id).await else {
            return Ok(None);
        };
        let (peer, fresh_skill) = self.get_live_skill(&server_name, &skill.uri).await?;
        let version = fresh_skill.version(&server_name).ok();
        let consented = match &version {
            Some(ver) => {
                self.has_skill_consent(&server_name, &fresh_skill.uri, ver)
                    .await
            }
            None => false,
        };
        let summary =
            build_mcp_skill_summary(&server_name, &fresh_skill, disabled_names, consented);
        let files = mcp_skill_files(&fresh_skill);
        let document = if consented {
            let read = self
                .read_live_skill_file(&peer, &fresh_skill, &fresh_skill.uri, None)
                .await?;
            extract_text_resource(&read)?
        } else {
            String::new()
        };
        let metadata = Some(mcp_skill_metadata_from_frontmatter(&fresh_skill));
        Ok(Some(agena_skills::SkillDetail {
            summary,
            document,
            metadata,
            files,
        }))
    }

    /// Read one supporting UTF-8 resource from a consented static MCP skill by unified skill ID.
    pub async fn read_consented_skill_resource_by_id(
        &self,
        id: &str,
        relative_path: &str,
    ) -> McpResult<Option<agena_skills::SkillResource>> {
        let Some((server_name, skill)) = self.find_skill_by_id(id).await else {
            return Ok(None);
        };
        let (peer, fresh_skill) = self.get_live_skill(&server_name, &skill.uri).await?;
        let version = fresh_skill
            .version(&server_name)
            .map_err(|_| McpError::PermissionDenied)?;
        if !self
            .has_skill_consent(&server_name, &fresh_skill.uri, &version)
            .await
        {
            return Err(McpError::PermissionDenied);
        }
        let clean = sanitize_relative_skill_path(relative_path)?;
        let file_uri = format!("{}{}", fresh_skill.base_uri(), clean);
        let read = self
            .read_live_skill_file(&peer, &fresh_skill, &file_uri, None)
            .await?;
        let content = extract_text_resource(&read)?;
        let revision = hex::encode(Sha256::digest(content.as_bytes()));
        Ok(Some(agena_skills::SkillResource {
            path: clean,
            content,
            revision,
        }))
    }
}

fn is_valid_sha256_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn server_supports_skills(server: &ConnectedServer) -> bool {
    !server.peer.is_transport_closed()
        && server.peer.peer_info().is_some_and(|info| {
            info.capabilities.resources.is_some()
                && info
                    .capabilities
                    .extensions
                    .as_ref()
                    .and_then(|extensions| extensions.get(EXTENSION_ID))
                    .is_some()
        })
}

/// Projects an `McpSkill` into an `agena_skills::SkillSummary` with consent
/// and disabled status applied.
pub fn build_mcp_skill_summary(
    server: &str,
    skill: &McpSkill,
    disabled_names: &[String],
    consented: bool,
) -> agena_skills::SkillSummary {
    let name = skill
        .frontmatter
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let description = skill
        .frontmatter
        .get("description")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let (dynamic, file_count, version) = match &skill.resources {
        McpSkillResources::Files(files) => (false, Some(files.len()), skill.version(server).ok()),
        McpSkillResources::Dynamic(_) => (true, None, None),
    };
    let effective_consented = !dynamic && consented && version.is_some();
    let enabled = !disabled_names
        .iter()
        .any(|disabled| disabled.trim().eq_ignore_ascii_case(&name));
    agena_skills::SkillSummary {
        id: agena_skills::mcp_skill_id(server, &skill.uri),
        name,
        description,
        scope: agena_skills::SkillScope::Workspace,
        path: format!("mcp://{server}/{}", skill.uri),
        editable: false,
        enabled,
        valid: true,
        shadowed: false,
        revision: version.clone().unwrap_or_else(|| "dynamic".to_owned()),
        source: Some(agena_skills::SkillSource {
            kind: "mcp".to_owned(),
            location: server.to_owned(),
            reference: Some(skill.uri.clone()),
            subpath: None,
            revision: version.clone(),
        }),
        diagnostics: Vec::new(),
        mcp: Some(agena_skills::McpSkillMetadata {
            server: server.to_owned(),
            uri: skill.uri.clone(),
            version,
            dynamic,
            consented: effective_consented,
            file_count,
        }),
    }
}

/// Converts an `McpSkill`'s companion file entries into `agena_skills::SkillFile` records.
pub fn mcp_skill_files(skill: &McpSkill) -> Vec<agena_skills::SkillFile> {
    let base = skill.base_uri();
    match &skill.resources {
        McpSkillResources::Files(files) => {
            let mut out = files
                .iter()
                .filter_map(|file| {
                    let rel = file.uri.strip_prefix(base)?;
                    Some(agena_skills::SkillFile {
                        path: rel.to_owned(),
                        size: file.size,
                    })
                })
                .collect::<Vec<_>>();
            out.sort_by(|left, right| left.path.cmp(&right.path));
            out
        }
        McpSkillResources::Dynamic(_) => Vec::new(),
    }
}

/// Extracts `agena_skills::SkillMetadata` from an `McpSkill`'s parsed YAML frontmatter.
pub fn mcp_skill_metadata_from_frontmatter(skill: &McpSkill) -> agena_skills::SkillMetadata {
    let str_field = |key: &str| {
        skill
            .frontmatter
            .get(key)
            .and_then(Value::as_str)
            .map(ToOwned::to_owned)
    };
    let mut extra = BTreeMap::new();
    if let Some(obj) = skill.frontmatter.get("metadata").and_then(Value::as_object) {
        for (k, v) in obj {
            if let Some(s) = v.as_str() {
                extra.insert(k.clone(), s.to_owned());
            }
        }
    }
    agena_skills::SkillMetadata {
        name: str_field("name").unwrap_or_default(),
        description: str_field("description").unwrap_or_default(),
        license: str_field("license"),
        compatibility: str_field("compatibility"),
        metadata: extra,
        allowed_tools: str_field("allowed-tools"),
        aliases: skill
            .frontmatter
            .get("aliases")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(ToOwned::to_owned)
                    .collect()
            })
            .unwrap_or_default(),
    }
}

/// Extracts the single UTF-8 text payload from an MCP `ReadResourceResult`.
pub fn extract_text_resource(result: &ReadResourceResult) -> McpResult<String> {
    let [item] = result.contents.as_slice() else {
        return Err(McpError::Malformed(
            "MCP skill read must return a single resource item".into(),
        ));
    };
    if let Some(text) = &item.text {
        return Ok(text.clone());
    }
    if let Some(blob) = &item.blob {
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(blob)
            .map_err(|_| McpError::Malformed("invalid base64 in MCP skill resource".into()))?;
        return String::from_utf8(bytes)
            .map_err(|_| McpError::Malformed("MCP skill resource is not UTF-8 text".into()));
    }
    Err(McpError::Malformed("empty MCP skill resource".into()))
}

/// Validates and normalizes a relative skill resource path, rejecting traversal
/// segments, leading slashes, backslashes, and NUL bytes.
pub fn sanitize_relative_skill_path(path: &str) -> McpResult<String> {
    let trimmed = path.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('/')
        || trimmed.contains('\\')
        || trimmed.contains('\0')
        || trimmed.split('/').any(|seg| matches!(seg, "" | "." | ".."))
    {
        return Err(McpError::Malformed(
            "MCP skill resource path must be relative to the skill directory".into(),
        ));
    }
    Ok(trimmed.to_owned())
}

#[cfg(test)]
mod consent_tests {
    use super::*;
    use crate::InMemoryMcpStateStore;

    fn sample_skill(file_digest_suffix: &str) -> McpSkill {
        let mut frontmatter = serde_json::Map::new();
        frontmatter.insert("name".into(), Value::String("review-guide".into()));
        frontmatter.insert("description".into(), Value::String("Review guide".into()));
        McpSkill {
            uri: "skill://review-guide/SKILL.md".into(),
            frontmatter,
            resources: McpSkillResources::Files(vec![McpSkillFile {
                uri: "skill://review-guide/SKILL.md".into(),
                digest: format!("sha256:{}", file_digest_suffix.repeat(64)),
                size: 12,
            }]),
        }
    }

    #[tokio::test]
    async fn skill_consent_persists_across_managers_and_invalidates_on_version_change() {
        let store = Arc::new(InMemoryMcpStateStore::default());
        let first = McpConnectionManager::new("test", "1.0").with_state_store(store.clone());
        let skill_v1 = sample_skill("a");
        let v1 = skill_v1.version("srv").unwrap();
        assert!(!first.has_skill_consent("srv", &skill_v1.uri, &v1).await);

        let saved = first
            .grant_skill_consent(agena_skills::McpSkillConsent {
                server: "srv".into(),
                uri: skill_v1.uri.clone(),
                name: "review-guide".into(),
                version: v1.clone(),
                granted_at_ms: 0,
            })
            .await
            .unwrap();
        assert!(saved.granted_at_ms > 0);

        // Simulate a server restart with a brand new manager backed by the same durable store.
        let restarted = McpConnectionManager::new("test", "1.0").with_state_store(store.clone());
        assert!(restarted.has_skill_consent("srv", &skill_v1.uri, &v1).await);
        assert_eq!(restarted.list_skill_consents().await.unwrap().len(), 1);

        // Any manifest change produces a different SHA-256 version and automatically requires re-consent.
        let skill_v2 = sample_skill("b");
        let v2 = skill_v2.version("srv").unwrap();
        assert_ne!(v1, v2);
        assert!(!restarted.has_skill_consent("srv", &skill_v2.uri, &v2).await);

        // Dynamic/non-SHA256 versions are rejected.
        assert!(
            restarted
                .grant_skill_consent(agena_skills::McpSkillConsent {
                    server: "srv".into(),
                    uri: skill_v1.uri.clone(),
                    name: "review-guide".into(),
                    version: "dynamic".into(),
                    granted_at_ms: 1,
                })
                .await
                .is_err()
        );

        // Revocation persists across restart.
        assert!(
            restarted
                .revoke_skill_consent("srv", &skill_v1.uri)
                .await
                .unwrap()
        );
        let after_revoke = McpConnectionManager::new("test", "1.0").with_state_store(store);
        assert!(
            !after_revoke
                .has_skill_consent("srv", &skill_v1.uri, &v1)
                .await
        );
        assert!(after_revoke.list_skill_consents().await.unwrap().is_empty());
    }
}
