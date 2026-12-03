use std::collections::BTreeMap;
use std::path::PathBuf;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct SkillDiscoverySettings {
    /// Extra read-only skill directories relative to the project workspace.
    pub additional_roots: Vec<PathBuf>,
    /// Canonical skill names disabled by default in this catalog.
    pub disabled: Vec<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SkillScope {
    Global,
    #[default]
    Workspace,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SkillMetadata {
    pub name: String,
    pub description: String,
    pub license: Option<String>,
    pub compatibility: Option<String>,
    pub metadata: BTreeMap<String, String>,
    pub allowed_tools: Option<String>,
    pub aliases: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SkillSource {
    pub kind: String,
    pub location: String,
    #[serde(default)]
    pub reference: Option<String>,
    #[serde(default)]
    pub subpath: Option<String>,
    #[serde(default)]
    pub revision: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct McpSkillMetadata {
    pub server: String,
    pub uri: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub dynamic: bool,
    pub consented: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_count: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct McpSkillConsent {
    pub server: String,
    pub uri: String,
    pub name: String,
    pub version: String,
    pub granted_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct McpSkillConsentRequest {
    pub server: String,
    pub uri: String,
    pub version: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct McpSkillConsentRevokeResult {
    pub server: String,
    pub uri: String,
    pub revoked: bool,
}

pub fn mcp_skill_id(server: &str, uri: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(server.as_bytes());
    hasher.update([0]);
    hasher.update(uri.as_bytes());
    format!("mcp-{}", hex::encode(hasher.finalize()))
}

/// Merge remote MCP skill summaries into a local/plugin catalog.
/// Local and plugin-declared skills take precedence over MCP skills when names collide.
pub fn merge_mcp_skills(
    catalog: &mut SkillCatalog,
    mut mcp_skills: Vec<SkillSummary>,
    diagnostics: Vec<SkillDiagnostic>,
) {
    catalog.diagnostics.extend(diagnostics);
    if mcp_skills.is_empty() {
        return;
    }
    let active_local_names: std::collections::BTreeSet<String> = catalog
        .skills
        .iter()
        .filter(|skill| skill.enabled && skill.valid && !skill.shadowed)
        .map(|skill| skill.name.clone())
        .collect();
    mcp_skills.sort_by(|left, right| (&left.name, &left.path).cmp(&(&right.name, &right.path)));
    let mut seen_mcp = std::collections::BTreeSet::new();
    for skill in &mut mcp_skills {
        if !skill.enabled || !skill.valid {
            continue;
        }
        if active_local_names.contains(&skill.name) || !seen_mcp.insert(skill.name.clone()) {
            skill.shadowed = true;
        }
    }
    catalog.skills.extend(mcp_skills);
    catalog
        .skills
        .sort_by(|left, right| (&left.name, &left.path).cmp(&(&right.name, &right.path)));
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SkillSummary {
    pub id: String,
    pub name: String,
    pub description: String,
    pub scope: SkillScope,
    pub path: String,
    pub editable: bool,
    pub enabled: bool,
    pub valid: bool,
    pub shadowed: bool,
    pub revision: String,
    pub source: Option<SkillSource>,
    pub diagnostics: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp: Option<McpSkillMetadata>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SkillDiagnostic {
    pub path: String,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SkillRoot {
    pub path: String,
    pub scope: SkillScope,
    pub editable: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SkillCatalog {
    pub skills: Vec<SkillSummary>,
    pub diagnostics: Vec<SkillDiagnostic>,
    pub roots: Vec<SkillRoot>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SkillDetail {
    #[serde(flatten)]
    pub summary: SkillSummary,
    pub document: String,
    pub metadata: Option<SkillMetadata>,
    pub files: Vec<SkillFile>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SkillFile {
    pub path: String,
    pub size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SkillResource {
    pub path: String,
    pub content: String,
    pub revision: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SkillValidation {
    pub valid: bool,
    pub metadata: Option<SkillMetadata>,
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SkillInstallCandidate {
    pub path: String,
    pub name: String,
    pub description: String,
    pub valid: bool,
    pub diagnostics: Vec<String>,
    pub conflict: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SkillInstallPreview {
    pub revision: String,
    pub candidates: Vec<SkillInstallCandidate>,
}

impl SkillInstallPreview {
    /// Validate the complete selection before requesting destination access.
    pub fn select(&self, selected: &[String]) -> crate::Result<Vec<&SkillInstallCandidate>> {
        use crate::SkillError;
        use std::collections::BTreeSet;

        let candidates = if selected.is_empty() {
            self.candidates
                .iter()
                .filter(|candidate| candidate.valid)
                .collect::<Vec<_>>()
        } else {
            let available = self
                .candidates
                .iter()
                .map(|entry| (entry.path.as_str(), entry))
                .collect::<BTreeMap<_, _>>();
            let mut paths = BTreeSet::new();
            selected
                .iter()
                .map(|path| {
                    if !paths.insert(path.as_str()) {
                        return Err(SkillError::invalid(
                            "A skill candidate was selected more than once",
                        ));
                    }
                    let candidate = available.get(path.as_str()).ok_or_else(|| {
                        SkillError::invalid(format!("Unknown skill candidate '{path}'"))
                    })?;
                    if !candidate.valid {
                        return Err(SkillError::invalid(format!(
                            "Skill '{}' is invalid: {}",
                            candidate.name,
                            candidate.diagnostics.join("; ")
                        )));
                    }
                    Ok(*candidate)
                })
                .collect::<crate::Result<Vec<_>>>()?
        };
        if candidates.is_empty() {
            return Err(SkillError::invalid(
                "Source contains no valid selected skills",
            ));
        }
        let mut names = BTreeSet::new();
        for candidate in &candidates {
            if !names.insert(&candidate.name) {
                return Err(SkillError::conflict(format!(
                    "Source contains multiple skills named '{}'; select one",
                    candidate.name
                )));
            }
        }
        Ok(candidates)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SkillInstallResult {
    pub installed: Vec<SkillSummary>,
}

/// A trusted declaration supplied by an already loaded plugin manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DeclaredSkill {
    pub plugin_id: String,
    pub version: String,
    pub name: String,
    pub description: String,
    pub instructions: String,
    pub aliases: Vec<String>,
}
