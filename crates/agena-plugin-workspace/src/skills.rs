//! Agent Skills management tools. The same manager serves the settings clients;
//! tool calls additionally authorize their concrete filesystem and network effects.

use std::{
    collections::{BTreeMap, VecDeque},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock, Weak},
};

use agena_domain::PathKind;
use agena_plugin_host::sdk::host_api::HostProcessResources;
use agena_plugin_host::sdk::{
    ApplicableSessions, HookSubscription, HostClient, InitContext, InitOutcome, Plugin,
    PluginError, PluginManifest, PluginSkillDefinition, Result as SdkResult, ToolContract,
    ToolDefinition, ToolDocs, ToolInvokeInput, ToolInvokeOutput, ToolRuntimePolicy,
    ToolStreamingMode, ToolTag, macro_support,
};
use agena_skills::source::{
    SkillCreateRequest, SkillDeleteResult, SkillInstallRequest, SkillResourceWriteRequest,
    SkillSourceAccess, SkillSourceOperation, SkillSourceResult, SkillValidationRequest,
    load_install_source_with_transports,
};
use agena_skills::worker::{SkillWorkerOperation, SkillWorkerRequest};
use agena_skills::{
    DeclaredSkill, SkillCatalog, SkillDetail, SkillDiscoverySettings, SkillError,
    SkillInstallPreview, SkillManager, SkillResource, SkillScope, SkillSummary,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};

mod presentation;

const MAX_DISCOVERY_DIRECTORIES: usize = 8;
static NATIVE_MUTATIONS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
type DiscoveryDirectories = VecDeque<(PathBuf, Arc<tempfile::TempDir>)>;

pub const SKILLS_PLUGIN_ID: &str = "agena.skills";

#[derive(Default)]
pub struct SkillsPlugin {
    workspace: OnceLock<PathBuf>,
    host: OnceLock<Arc<dyn HostClient>>,
    discovery: OnceLock<SkillDiscoverySettings>,
    mcp_manager: Option<Arc<agena_mcp_client::McpConnectionManager>>,
    discovery_directories: Arc<Mutex<DiscoveryDirectories>>,
    manifest_skills: Mutex<Option<ManifestSkills>>,
}

struct ManifestSkills {
    host: Weak<agena_plugin_host::PluginHost>,
    skills: Arc<Vec<DeclaredSkill>>,
}

struct BundledSkill {
    name: &'static str,
    description: &'static str,
    aliases: &'static [&'static str],
    instructions: &'static str,
}

/// The packages every Agena install ships with. The instructions live in
/// markdown so the text stays readable and diffable instead of being buried in
/// a Rust string literal.
const BUNDLED_SKILLS: &[BundledSkill] = &[
    BundledSkill {
        name: "batch",
        description: "Execute independent repository tasks with Git worktree isolation and delegated agents",
        aliases: &[],
        instructions: include_str!("../assets/skills/batch.md"),
    },
    BundledSkill {
        name: "debug",
        description: "Diagnose a reproducible failure from logs, state and source evidence",
        aliases: &[],
        instructions: include_str!("../assets/skills/debug.md"),
    },
    BundledSkill {
        name: "doctor",
        description: "Diagnose Agena runtime, provider, plugin, Skill, MCP and project tooling health",
        aliases: &[],
        instructions: include_str!("../assets/skills/doctor.md"),
    },
    BundledSkill {
        name: "imagegen",
        description: "Generate or edit images with ordinary ChatGPT and Gemini execution tools",
        aliases: &["image-generate", "image-edit"],
        instructions: include_str!("../assets/skills/imagegen.md"),
    },
    BundledSkill {
        name: "init",
        description: "Initialise an AGENA.md describing the codebase",
        aliases: &["bootstrap"],
        instructions: include_str!("../assets/skills/init.md"),
    },
    BundledSkill {
        name: "plugin_creator",
        description: "Scaffold and verify an Agena plugin using the repository SDK",
        aliases: &["create-plugin"],
        instructions: include_str!("../assets/skills/plugin_creator.md"),
    },
    BundledSkill {
        name: "review",
        description: "Review the current branch as a senior code reviewer",
        aliases: &[],
        instructions: include_str!("../assets/skills/review.md"),
    },
    BundledSkill {
        name: "run",
        description: "Identify and start the current project with a reusable shell process",
        aliases: &["start"],
        instructions: include_str!("../assets/skills/run.md"),
    },
    BundledSkill {
        name: "run_skill_generator",
        description: "Turn a proven one-off workflow into a reusable validated Skill package",
        aliases: &["skill-from-run"],
        instructions: include_str!("../assets/skills/run_skill_generator.md"),
    },
    BundledSkill {
        name: "security_review",
        description: "Audit the current branch for security regressions",
        aliases: &["security-review"],
        instructions: include_str!("../assets/skills/security_review.md"),
    },
    BundledSkill {
        name: "simplify",
        description: "Reduce unnecessary complexity without changing behavior",
        aliases: &[],
        instructions: include_str!("../assets/skills/simplify.md"),
    },
    BundledSkill {
        name: "skill_creator",
        description: "Create or update a validated Agena Skill package",
        aliases: &["create-skill"],
        instructions: include_str!("../assets/skills/skill_creator.md"),
    },
    BundledSkill {
        name: "skill_installer",
        description: "Install Skills from a trusted local or Git repository source",
        aliases: &["install-skill"],
        instructions: include_str!("../assets/skills/skill_installer.md"),
    },
    BundledSkill {
        name: "verify",
        description: "Run the smallest sufficient validation for the current change",
        aliases: &["check"],
        instructions: include_str!("../assets/skills/verify.md"),
    },
];

fn bundled_skill_definitions() -> Vec<PluginSkillDefinition> {
    BUNDLED_SKILLS
        .iter()
        .map(|skill| PluginSkillDefinition {
            name: skill.name.to_string(),
            description: skill.description.to_string(),
            instructions: skill.instructions.trim().to_string(),
            aliases: skill
                .aliases
                .iter()
                .map(|alias| (*alias).to_string())
                .collect(),
        })
        .collect()
}

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
struct ListInput {
    query: Option<String>,
    scope: Option<SkillScope>,
    /// Include disabled, invalid, and shadowed entries for management.
    include_inactive: bool,
    offset: usize,
    limit: Option<usize>,
    /// Resume the diagnostics page independently of the skill rows.
    diagnostics_offset: usize,
    /// Resume the configured roots page.
    roots_offset: usize,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct GetInput {
    id: String,
    /// Zero-based document byte position. Use next_document_offset to continue.
    #[serde(default)]
    document_offset: usize,
    /// Resume the resource list using next_files_offset.
    #[serde(default)]
    files_offset: usize,
    /// Resume package diagnostics using next_diagnostics_offset.
    #[serde(default)]
    diagnostics_offset: usize,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct UpdateInput {
    id: String,
    document: String,
    expected_revision: String,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RemoveInput {
    id: String,
    expected_revision: String,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct EnabledInput {
    id: String,
    enabled: bool,
    expected_revision: String,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ResourceReadInput {
    id: String,
    path: String,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ResourceWriteInput {
    id: String,
    path: String,
    content: String,
    #[serde(default)]
    expected_revision: Option<String>,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ResourceRemoveInput {
    id: String,
    path: String,
    expected_revision: String,
}

fn definition<T: JsonSchema>(
    name: &str,
    summary: &str,
    help: &str,
    tags: &[ToolTag],
) -> ToolDefinition {
    definition_for_sessions::<T>(name, summary, help, tags, ApplicableSessions::all())
}

fn project_definition<T: JsonSchema>(
    name: &str,
    summary: &str,
    help: &str,
    tags: &[ToolTag],
) -> ToolDefinition {
    definition_for_sessions::<T>(name, summary, help, tags, ApplicableSessions::project())
}

fn definition_for_sessions<T: JsonSchema>(
    name: &str,
    summary: &str,
    help: &str,
    tags: &[ToolTag],
    applies_to: ApplicableSessions,
) -> ToolDefinition {
    ToolDefinition {
        name: name.into(),
        contract: ToolContract {
            input_schema: macro_support::json_schema_for::<T>(),
            output_schema: Value::Null,
        },
        docs: ToolDocs {
            summary: Some(summary.into()),
            help: Some(help.into()),
            ..Default::default()
        },
        runtime: ToolRuntimePolicy {
            streaming: ToolStreamingMode::Buffered,
        },
        tags: tags.to_vec(),
        applies_to,
        mcp_exposure: None,
    }
}

#[async_trait::async_trait]
impl Plugin for SkillsPlugin {
    fn manifest(&self) -> PluginManifest {
        let mut manifest = PluginManifest::new("agena", "skills", env!("CARGO_PKG_VERSION"));
        manifest.mcp_exposure = agena_plugin_host::sdk::McpExposure::Exposed;
        manifest.display_name = Some("Skills".to_owned());
        manifest.icon = Some(agena_plugin_support::icons::skills());
        manifest.authors = vec!["canxin121".to_owned()];
        manifest.help = Some("Use when looking up reusable domain instructions/workflows in installed Agent Skills, or when installing, authoring, validating, or updating skill packages and their bundled scripts/references/assets. Call skills.list then skills.get to load a skill before following it; use skills.preview_install and skills.validate before installing or saving.".to_owned());
        manifest.tags = vec![
            agena_plugin_host::sdk::ToolTag::Discovery,
            agena_plugin_host::sdk::ToolTag::Filesystem,
            agena_plugin_host::sdk::ToolTag::Custom("skills".to_owned()),
        ];
        manifest.summary =
            Some("Discover, read, install, author, validate, and manage Agent Skills packages (SKILL.md instructions and bundled resources).".into());
        manifest.translations.insert("zh-CN".to_owned(), agena_plugin_host::sdk::PluginManifestTranslation {
            summary: Some("发现、读取、安装、编写、校验与管理 Agent Skills 包（SKILL.md 指令及附属脚本和参考资料）。".to_owned()),
            help: Some("需要复用已安装的专业工作流/指令（Skills），或安装、编写、校验与维护技能包及其附属脚本/参考资料时使用。先用 skills.list 和 skills.get 读取技能内容；安装或写入前先用 skills.preview_install 与 skills.validate 检查。".to_owned()),
            ..Default::default()
        });
        manifest.translations.insert(
            "zh-TW".to_owned(),
            agena_plugin_host::sdk::PluginManifestTranslation {
                summary: Some("探索、安裝、撰寫與管理完整的 Agent Skills 套件。".to_owned()),
                help: None,
                ..Default::default()
            },
        );
        manifest.translations.insert(
            "ja-JP".to_owned(),
            agena_plugin_host::sdk::PluginManifestTranslation {
                summary: Some(
                    "Agent Skills パッケージの検索、インストール、作成と管理を行います。"
                        .to_owned(),
                ),
                help: None,
                ..Default::default()
            },
        );
        manifest.translations.insert(
            "ko-KR".to_owned(),
            agena_plugin_host::sdk::PluginManifestTranslation {
                summary: Some(
                    "완전한 Agent Skills 패키지를 검색, 설치, 작성하고 관리합니다.".to_owned(),
                ),
                help: None,
                ..Default::default()
            },
        );
        manifest.translations.insert(
            "fr-FR".to_owned(),
            agena_plugin_host::sdk::PluginManifestTranslation {
                summary: Some(
                    "Découvrir, installer, créer et gérer des paquets Agent Skills complets."
                        .to_owned(),
                ),
                help: None,
                ..Default::default()
            },
        );
        manifest.translations.insert("de-DE".to_owned(), agena_plugin_host::sdk::PluginManifestTranslation {
            summary: Some("Vollständige Agent-Skills-Pakete finden, installieren, erstellen und verwalten.".to_owned()),
            help: None,
            ..Default::default()
        });
        manifest.translations.insert(
            "es-ES".to_owned(),
            agena_plugin_host::sdk::PluginManifestTranslation {
                summary: Some(
                    "Descubre, instala, crea y administra paquetes completos de Agent Skills."
                        .to_owned(),
                ),
                help: None,
                ..Default::default()
            },
        );
        manifest.translations.insert(
            "hi-IN".to_owned(),
            agena_plugin_host::sdk::PluginManifestTranslation {
                summary: Some("संपूर्ण Agent Skills पैकेज खोजें, इंस्टॉल करें, बनाएँ और प्रबंधित करें।".to_owned()),
                help: None,
                ..Default::default()
            },
        );
        manifest.translations.insert(
            "ar-SA".to_owned(),
            agena_plugin_host::sdk::PluginManifestTranslation {
                summary: Some(
                    "اكتشاف حزم Agent Skills الكاملة وتثبيتها وتأليفها وإدارتها.".to_owned(),
                ),
                help: None,
                ..Default::default()
            },
        );
        manifest.translations.insert(
            "pt-BR".to_owned(),
            agena_plugin_host::sdk::PluginManifestTranslation {
                summary: Some(
                    "Descubra, instale, crie e gerencie pacotes completos de Agent Skills."
                        .to_owned(),
                ),
                help: None,
                ..Default::default()
            },
        );
        manifest.hooks = HookSubscription::INIT | HookSubscription::TOOL_INVOKE;
        manifest.skills = bundled_skill_definitions();
        manifest.settings = Some(macro_support::settings_contract_for_default(
            SkillDiscoverySettings::default(),
        ));
        let read = &[ToolTag::Query, ToolTag::Discovery, ToolTag::ReadOnly];
        let write = &[ToolTag::Mutate, ToolTag::Filesystem];
        manifest.tools = vec![
            definition::<ListInput>(
                "list",
                "Find available skills or inspect the skill library.",
                "Search by name or description. By default return enabled, valid, effective entries. Set include_inactive to inspect disabled, invalid, and shadowed entries. Follow next_offset for skills and next_diagnostics_offset for diagnostics. Open a skill with get for its instructions, resource checks, and current package revision.",
                read,
            ),
            definition::<GetInput>(
                "get",
                "Read a skill's instructions and resource inventory.",
                "Use an ID returned by list. Follow next_document_offset, next_files_offset, or next_diagnostics_offset using the corresponding input offsets. Resolve relative references against the shown skill directory and load supporting files with read_resource. allowed-tools is metadata and does not change existing tool permissions.",
                read,
            ),
            project_definition::<SkillCreateRequest>(
                "create",
                "Create a skill in the workspace or global library.",
                "Provide a complete SKILL.md with YAML name and description plus Markdown instructions. Validates the Agent Skills specification and refuses to replace an existing package. Add scripts, references, or assets with write_resource or install a complete package.",
                write,
            ),
            project_definition::<UpdateInput>(
                "update",
                "Edit an installed SKILL.md without discarding bundled resources.",
                "Read get first and supply its current revision. Preserve the directory-matching name and any metadata you want to keep. A stale revision fails without changing the package. Resource files remain in place.",
                write,
            ),
            project_definition::<RemoveInput>(
                "remove",
                "Remove a managed skill and all of its bundled files.",
                "Use the exact ID and current revision from get. Removes only that workspace or global package; other copies and read-only sources remain. Disable with set_enabled when you want to keep the package installed.",
                write,
            ),
            project_definition::<EnabledInput>(
                "set_enabled",
                "Enable or disable an installed skill.",
                "Use its current revision. Disabled packages remain available for management but are excluded from automatic skill discovery. Project packages override global copies; the library reports shadowed copies explicitly.",
                write,
            ),
            definition::<ResourceReadInput>(
                "read_resource",
                "Read a skill's UTF-8 reference, script, or other text resource.",
                "The path is relative to the skill directory. Use get for SKILL.md. Binary assets are retained by package installation; this tool returns text resources only.",
                read,
            ),
            project_definition::<ResourceWriteInput>(
                "write_resource",
                "Create or update a skill's UTF-8 resource.",
                "Use a relative path such as references/guide.md or scripts/check.py. Omit expected_revision only for a new file; use read_resource's revision to replace an existing file. Edit SKILL.md with update. This operation never executes scripts.",
                write,
            ),
            project_definition::<ResourceRemoveInput>(
                "remove_resource",
                "Delete one resource from a managed skill.",
                "Supply the current package revision from get, or a text resource revision from read_resource. Package revisions also support binary and large resources without reading their contents. SKILL.md and installation metadata cannot be removed through this operation; use remove for the complete skill.",
                write,
            ),
            definition::<SkillValidationRequest>(
                "validate",
                "Validate a SKILL.md document before saving or installing.",
                "Checks complete YAML frontmatter, required and optional standard fields, and name rules. Supply name to check the containing directory name. Returns actionable errors and warnings; no files are changed.",
                &[ToolTag::Query, ToolTag::ReadOnly],
            ),
            project_definition::<SkillInstallRequest>(
                "preview_install",
                "Preview skills in a GitHub repository, archive, or folder.",
                "Sources: github URL (optional reference/subpath), folder path, archive path/URL/uploaded base64, or uploaded files. Supports ZIP, tar, and tar.gz. Preview lists candidates and name conflicts and returns a source revision. It does not write the library or run bundled code.",
                read,
            ),
            project_definition::<SkillInstallRequest>(
                "install",
                "Install complete skill packages into the workspace or global library.",
                "Preview first, then pass the preview revision as expected_source_revision and supply any selected candidate paths. Explicit replace=true is required for existing names. An empty selection installs all valid candidates. All resources and executable bits are preserved; installation never executes code. Global packages are available across projects.",
                write,
            ),
        ];
        manifest
    }

    async fn init(
        &self,
        context: InitContext,
        host: Arc<dyn HostClient>,
    ) -> SdkResult<InitOutcome> {
        let discovery = macro_support::parse_defaulted_settings(
            context.settings,
            "invalid skills plugin config",
        )?;
        self.discovery
            .set(discovery)
            .map_err(|_| PluginError::internal("skills discovery initialized twice"))?;
        self.workspace
            .set(context.workspace_root)
            .map_err(|_| PluginError::internal("skills plugin initialized twice"))?;
        self.host
            .set(host)
            .map_err(|_| PluginError::internal("skills permission host initialized twice"))?;
        Ok(InitOutcome::ack(self.manifest()))
    }

    async fn tool_invoke(&self, input: ToolInvokeInput) -> SdkResult<ToolInvokeOutput> {
        let value = input.input;
        if Self::is_global_session()
            && matches!(
                input.tool_name.as_str(),
                "create"
                    | "update"
                    | "remove"
                    | "set_enabled"
                    | "write_resource"
                    | "remove_resource"
                    | "preview_install"
                    | "install"
            )
        {
            return Err(PluginError::invalid_params(
                "Select a project conversation to modify or install skills.",
            ));
        }
        match input.tool_name.as_str() {
            "list" => {
                let input: ListInput = parse(value)?;
                let mut catalog: SkillCatalog =
                    parse(self.run(SkillWorkerOperation::Discover).await?)?;
                if !Self::is_global_session()
                    && let Some(mcp) = &self.mcp_manager
                {
                    let disabled = self.disabled_skill_names();
                    let (mcp_skills, mcp_diags) = mcp.skill_catalog_summaries(&disabled).await;
                    agena_skills::merge_mcp_skills(&mut catalog, mcp_skills, mcp_diags);
                }
                presentation::catalog(catalog, input)
            }
            "get" => {
                let input: GetInput = parse(value)?;
                if input.id.starts_with("mcp-") {
                    return self.get_mcp_skill(&input).await;
                }
                let manager = self.manager()?;
                let document = self
                    .authorize_id_with(manager.clone(), &input.id, false)
                    .await?;
                let detail: SkillDetail = parse(
                    self.run_with_manager(
                        manager,
                        SkillWorkerOperation::GetResolved {
                            id: input.id.clone(),
                            document,
                        },
                    )
                    .await?,
                )?;
                presentation::detail(detail, &input, None)
            }
            "create" => {
                let input: SkillCreateRequest = parse(value)?;
                let validation = agena_skills::validate_document(&input.document, None);
                if !validation.valid {
                    return Err(PluginError::invalid_params(validation.errors.join("\n")));
                }
                let name = validation
                    .metadata
                    .ok_or_else(|| PluginError::invalid_params("Skill metadata is required."))?
                    .name;
                let library = self.manager()?.managed_root(input.scope);
                let root = library.join(name);
                self.require_path(&root, PathKind::Read).await?;
                self.require_path(&root.join("SKILL.md"), PathKind::Read)
                    .await?;
                self.require_path(&root.join(".agena-skill.json"), PathKind::Read)
                    .await?;
                self.require_path(&library, PathKind::Write).await?;
                self.require_path(&root, PathKind::Write).await?;
                self.require_path(&root.join("SKILL.md"), PathKind::Write)
                    .await?;
                self.require_path(&root.join(".agena-skill.json"), PathKind::Write)
                    .await?;
                presentation::mutation(
                    "Skill created",
                    self.run(SkillWorkerOperation::Create {
                        scope: input.scope,
                        document: input.document,
                    })
                    .await?,
                )
            }
            "update" => {
                let input: UpdateInput = parse(value)?;
                revision(&input.expected_revision)?;
                self.authorize_id(&input.id, true).await?;
                presentation::mutation(
                    "Skill updated",
                    self.run(SkillWorkerOperation::Update {
                        id: input.id,
                        document: input.document,
                        expected_revision: input.expected_revision,
                    })
                    .await?,
                )
            }
            "remove" => {
                let input: RemoveInput = parse(value)?;
                revision(&input.expected_revision)?;
                let root = self.authorize_id(&input.id, true).await?;
                if let Some(library) = root.parent().and_then(Path::parent) {
                    self.require_path(library, PathKind::Write).await?;
                }
                self.authorize_tree_write(
                    root.parent()
                        .ok_or_else(|| PluginError::invalid_params("Invalid package path"))?,
                )
                .await?;
                let skill: SkillSummary = parse(
                    self.run(SkillWorkerOperation::Remove {
                        id: input.id,
                        expected_revision: input.expected_revision,
                    })
                    .await?,
                )?;
                presentation::mutation(
                    "Skill removed",
                    SkillDeleteResult {
                        id: skill.id,
                        removed: true,
                    },
                )
            }
            "set_enabled" => {
                let input: EnabledInput = parse(value)?;
                revision(&input.expected_revision)?;
                self.authorize_id(&input.id, true).await?;
                presentation::mutation(
                    "Skill availability updated",
                    self.run(SkillWorkerOperation::SetEnabled {
                        id: input.id,
                        enabled: input.enabled,
                        expected_revision: input.expected_revision,
                    })
                    .await?,
                )
            }
            "read_resource" => {
                let input: ResourceReadInput = parse(value)?;
                if input.id.starts_with("mcp-") {
                    return self.read_mcp_skill_resource(&input.id, &input.path).await;
                }
                let manager = self.manager()?;
                let document = self
                    .authorize_id_with(manager.clone(), &input.id, false)
                    .await?;
                let resource =
                    agena_skills::resource_target(&document, &input.path).map_err(skill_error)?;
                self.require_path(&resource, PathKind::Read).await?;
                let resource: SkillResource = parse(
                    self.run_with_manager(
                        manager,
                        SkillWorkerOperation::ReadResourceResolved {
                            id: input.id,
                            document,
                            path: input.path,
                        },
                    )
                    .await?,
                )?;
                presentation::resource(resource)
            }
            "write_resource" => {
                let input: ResourceWriteInput = parse(value)?;
                let document = self.authorize_id(&input.id, true).await?;
                let resource =
                    agena_skills::resource_target(&document, &input.path).map_err(skill_error)?;
                self.require_path(&resource, PathKind::Read).await?;
                self.require_path(&resource, PathKind::Write).await?;
                let request = SkillResourceWriteRequest {
                    path: input.path,
                    content: input.content,
                    expected_revision: input.expected_revision,
                };
                presentation::mutation(
                    "Skill resource saved",
                    self.run(SkillWorkerOperation::WriteResource {
                        id: input.id,
                        path: request.path,
                        content: request.content,
                        expected_revision: request.expected_revision,
                    })
                    .await?,
                )
            }
            "remove_resource" => {
                let input: ResourceRemoveInput = parse(value)?;
                revision(&input.expected_revision)?;
                let document = self.authorize_id(&input.id, true).await?;
                let resource =
                    agena_skills::resource_target(&document, &input.path).map_err(skill_error)?;
                self.require_path(&resource, PathKind::Read).await?;
                self.require_path(&resource, PathKind::Write).await?;
                presentation::mutation(
                    "Skill resource removed",
                    self.run(SkillWorkerOperation::RemoveResource {
                        id: input.id,
                        path: input.path,
                        expected_revision: input.expected_revision,
                    })
                    .await?,
                )
            }
            "validate" => {
                let input: SkillValidationRequest = parse(value)?;
                presentation::validation(agena_skills::validate_document(
                    &input.document,
                    input.name.as_deref(),
                ))
            }
            "preview_install" | "install" => {
                let preview_only = input.tool_name == "preview_install";
                let request: SkillInstallRequest = parse(value)?;
                let host = self.permission_host()?;
                let source_host = host.clone();
                let download_host = host.clone();
                let loaded = load_install_source_with_transports(
                    request.source,
                    self.workspace_root()?,
                    move |access| {
                        let host = host.clone();
                        async move {
                            match access {
                                SkillSourceAccess::Read(path) => {
                                    agena_plugin_support::permissions::require_path(
                                        host.as_ref(),
                                        PathKind::Read,
                                        &path.to_string_lossy(),
                                    )
                                    .await
                                }
                                SkillSourceAccess::Network(url) => {
                                    host.require_network_permission(url).await
                                }
                                SkillSourceAccess::ResolvedNetwork { original, address } => {
                                    use agena_plugin_host::sdk::host_api::PermissionQuery;
                                    match host
                                        .check_resolved_network_permission(original, address.to_string())
                                        .await?
                                    {
                                        PermissionQuery::Allow {} => Ok(()),
                                        PermissionQuery::Deny { reason } | PermissionQuery::Ask { reason } => {
                                            Err(PluginError::from_kind(
                                                agena_plugin_host::sdk::PluginErrorKind::PolicyDenied,
                                                format!("skill source address {address} is not permitted: {reason}"),
                                            ))
                                        }
                                    }
                                }
                            }
                        }
                    },
                    skill_error,
                    move |operation| execute_source_worker(source_host.clone(), operation),
                    move |request| execute_source_download(download_host.clone(), request),
                )
                .await?;
                let expected = request.expected_source_revision;
                if !preview_only && expected.as_deref().is_none_or(str::is_empty) {
                    return Err(PluginError::invalid_params(
                        "Preview the installation and pass its revision as expected_source_revision.",
                    ));
                }
                let (loaded, preview) = worker(move || {
                    loaded.verify_revision(expected.as_deref())?;
                    let preview = loaded.package.preview();
                    Ok((loaded, preview))
                })
                .await?;
                if preview_only {
                    let preview: SkillInstallPreview = parse(
                        self.run(SkillWorkerOperation::PreviewDestination {
                            preview,
                            scope: request.scope,
                        })
                        .await?,
                    )?;
                    return presentation::preview(preview);
                }
                let candidates = preview.select(&request.selected).map_err(skill_error)?;
                let root = self.manager()?.managed_root(request.scope);
                self.require_path(&root, PathKind::Write).await?;
                for candidate in candidates {
                    let target = root.join(&candidate.name);
                    self.require_path(&target, PathKind::Read).await?;
                    self.require_path(&target.join("SKILL.md"), PathKind::Read)
                        .await?;
                    self.require_path(&target.join(".agena-skill.json"), PathKind::Read)
                        .await?;
                    self.require_path(&target, PathKind::Write).await?;
                    self.require_path(&target.join(".agena-skill.json"), PathKind::Write)
                        .await?;
                    if target.exists() {
                        self.require_path(&target, PathKind::Read).await?;
                        self.authorize_tree_write(&target).await?;
                    }
                    for (relative, _) in loaded.package.package_files(&candidate.path) {
                        self.require_path(&target.join(relative), PathKind::Write)
                            .await?;
                    }
                }
                presentation::mutation(
                    "Skills installed",
                    self.run(SkillWorkerOperation::Install {
                        package: loaded.package,
                        scope: request.scope,
                        selected: request.selected,
                        replace: request.replace,
                        source: loaded.source,
                    })
                    .await?,
                )
            }
            name => Err(PluginError::not_implemented(format!(
                "Unknown skills operation: {name}"
            ))),
        }
    }
}

impl SkillsPlugin {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn new_with_mcp(mcp_manager: Option<Arc<agena_mcp_client::McpConnectionManager>>) -> Self {
        Self {
            mcp_manager,
            ..Self::default()
        }
    }

    fn disabled_skill_names(&self) -> Vec<String> {
        self.discovery
            .get()
            .map(|settings| settings.disabled.clone())
            .unwrap_or_default()
    }

    async fn ensure_mcp_skill_consent(
        &self,
        mcp: &agena_mcp_client::McpConnectionManager,
        server: &str,
        skill: &agena_mcp_client::McpSkill,
        file_uri: &str,
    ) -> SdkResult<bool> {
        if Self::is_global_session() {
            return Err(PluginError::from_kind(
                agena_plugin_host::sdk::PluginErrorKind::PolicyDenied,
                "MCP skills require a project session with user interaction",
            ));
        }
        let dynamic = matches!(
            skill.resources,
            agena_mcp_client::McpSkillResources::Dynamic(_)
        );
        let version = if dynamic {
            None
        } else {
            Some(
                skill
                    .version(server)
                    .map_err(|error| PluginError::invalid_params_error(&error))?,
            )
        };
        if let Some(ver) = &version
            && mcp.has_skill_consent(server, &skill.uri, ver).await
        {
            return Ok(true);
        }
        let host = self.permission_host()?;
        let freshness = if dynamic {
            "\n\nThe server generates this content at read time. Approval applies to this read."
        } else {
            "\n\nApproving this version remembers consent for this exact manifest digest until the skill changes."
        };
        let options = if dynamic {
            vec!["Allow once".into(), "Decline".into()]
        } else {
            vec![
                "Allow this version".into(),
                "Allow once".into(),
                "Decline".into(),
            ]
        };
        let answer = agena_async::permission_wait::waiting(host.ask_user(
            agena_plugin_host::sdk::host_api::AskUserRequest {
                title: "Read MCP skill content".into(),
                kind: "mcp_skill".into(),
                prompt: format!(
                    "Allow content from MCP server '{server}' to be read into this session?\n\nSkill {}\nFile {file_uri}{freshness}",
                    skill.uri,
                ),
                options,
                ..Default::default()
            },
        ))
        .await?;
        let allow_version = !dynamic && answer.reply == "Allow this version";
        let allow_once = answer.reply == "Allow once";
        if answer.cancelled || answer.timed_out || (!allow_once && !allow_version) {
            return Err(PluginError::from_kind(
                agena_plugin_host::sdk::PluginErrorKind::PolicyDenied,
                "MCP skill read declined",
            ));
        }
        if allow_version && let Some(ver) = version {
            let name = skill
                .frontmatter
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            mcp.grant_skill_consent(agena_skills::McpSkillConsent {
                server: server.to_owned(),
                uri: skill.uri.clone(),
                name,
                version: ver,
                granted_at_ms: chrono::Utc::now().timestamp_millis(),
            })
            .await
            .map_err(|error| PluginError::internal_error(&error))?;
            return Ok(true);
        }
        Ok(false)
    }

    async fn get_mcp_skill(&self, input: &GetInput) -> SdkResult<ToolInvokeOutput> {
        let mcp = self.mcp_manager.as_ref().ok_or_else(|| {
            PluginError::invalid_params("MCP bridge is unavailable for remote skills.")
        })?;
        let (server, listed) = mcp
            .find_skill_by_id(&input.id)
            .await
            .ok_or_else(|| PluginError::invalid_params("MCP skill does not exist."))?;
        let (peer, skill) = mcp
            .get_live_skill(&server, &listed.uri)
            .await
            .map_err(|error| PluginError::internal_error(&error))?;
        let consented = self
            .ensure_mcp_skill_consent(mcp, &server, &skill, &skill.uri)
            .await?;
        let read = mcp
            .read_live_skill_file(&peer, &skill, &skill.uri, None)
            .await
            .map_err(|error| PluginError::internal_error(&error))?;
        let document = agena_mcp_client::extract_text_resource(&read)
            .map_err(|error| PluginError::internal_error(&error))?;
        let disabled = self.disabled_skill_names();
        let summary =
            agena_mcp_client::build_mcp_skill_summary(&server, &skill, &disabled, consented);
        let detail = SkillDetail {
            summary,
            document,
            metadata: Some(agena_mcp_client::mcp_skill_metadata_from_frontmatter(
                &skill,
            )),
            files: agena_mcp_client::mcp_skill_files(&skill),
        };
        presentation::detail(detail, input, Some(skill.base_uri()))
    }

    async fn read_mcp_skill_resource(
        &self,
        id: &str,
        relative: &str,
    ) -> SdkResult<ToolInvokeOutput> {
        let mcp = self.mcp_manager.as_ref().ok_or_else(|| {
            PluginError::invalid_params("MCP bridge is unavailable for remote skills.")
        })?;
        let (server, listed) = mcp
            .find_skill_by_id(id)
            .await
            .ok_or_else(|| PluginError::invalid_params("MCP skill does not exist."))?;
        let (peer, skill) = mcp
            .get_live_skill(&server, &listed.uri)
            .await
            .map_err(|error| PluginError::internal_error(&error))?;
        let clean = agena_mcp_client::sanitize_relative_skill_path(relative)
            .map_err(|error| PluginError::invalid_params_error(&error))?;
        let file_uri = format!("{}{}", skill.base_uri(), clean);
        skill
            .expected_file(&file_uri)
            .map_err(|error| PluginError::invalid_params_error(&error))?;
        self.ensure_mcp_skill_consent(mcp, &server, &skill, &file_uri)
            .await?;
        let read = mcp
            .read_live_skill_file(&peer, &skill, &file_uri, None)
            .await
            .map_err(|error| PluginError::internal_error(&error))?;
        let content = agena_mcp_client::extract_text_resource(&read)
            .map_err(|error| PluginError::internal_error(&error))?;
        use sha2::{Digest, Sha256};
        let revision = hex::encode(Sha256::digest(content.as_bytes()));
        presentation::resource(SkillResource {
            path: clean,
            content,
            revision,
        })
    }

    fn is_global_session() -> bool {
        agena_plugin_host::sdk::host_api::current_host_callback_context().is_some_and(|context| {
            context.session_id.is_some()
                && context.workspace_root.as_deref().is_none_or(str::is_empty)
        })
    }

    fn workspace_root(&self) -> SdkResult<PathBuf> {
        if Self::is_global_session() {
            return Err(PluginError::invalid_params(
                "Select a project conversation to access workspace skills.",
            ));
        }
        agena_plugin_host::sdk::host_api::current_host_callback_context()
            .and_then(|context| context.workspace_root)
            .filter(|root| !root.is_empty())
            .map(PathBuf::from)
            .or_else(|| self.workspace.get().cloned())
            .ok_or_else(|| PluginError::internal("skills plugin invoked before initialization"))
    }

    fn permission_host(&self) -> SdkResult<Arc<dyn HostClient>> {
        if let Some(host) = self.host.get() {
            return Ok(Arc::clone(host));
        }
        if let Some(host) = agena_runtime_plugins::plugin_slot::current_plugin_host()
            && let Some(plugin) = host
                .plugins()
                .iter()
                .find(|plugin| plugin.key().to_string() == SKILLS_PLUGIN_ID)
        {
            return Ok(host
                .host_handle()
                .scoped_host_client_for_scope(SKILLS_PLUGIN_ID.to_owned(), plugin.effect_scope()));
        }
        if agena_plugin_host::sdk::host_api::current_host_callback_context()
            .is_some_and(|context| context.session_id.is_some())
        {
            return Err(PluginError::internal(
                "skills host for this session is unavailable",
            ));
        }
        Err(PluginError::internal(
            "skills permission host is unavailable",
        ))
    }

    fn declared_skills(&self) -> SdkResult<Arc<Vec<DeclaredSkill>>> {
        let Some(host) = agena_runtime_plugins::plugin_slot::current_plugin_host() else {
            return Ok(Arc::default());
        };
        let identity = Arc::downgrade(&host);
        let mut cached = self.manifest_skills.lock().map_err(PluginError::internal)?;
        if let Some(current) = cached
            .as_ref()
            .filter(|current| current.host.ptr_eq(&identity))
        {
            return Ok(current.skills.clone());
        }
        let mut declared = Vec::new();
        for plugin in host.plugins() {
            let id = plugin.key().to_string();
            declared.extend(plugin.manifest.skills.iter().map(|skill| DeclaredSkill {
                plugin_id: id.clone(),
                version: plugin.manifest.version.clone(),
                name: skill.name.clone(),
                description: skill.description.clone(),
                instructions: skill.instructions.clone(),
                aliases: skill.aliases.clone(),
            }));
        }
        let skills = Arc::new(declared);
        *cached = Some(ManifestSkills {
            host: identity,
            skills: skills.clone(),
        });
        Ok(skills)
    }

    fn manager(&self) -> SdkResult<SkillManager> {
        let instance_root = agena_storage_layout::StorageLayout::current()
            .root()
            .to_path_buf();
        let workspace = if Self::is_global_session() {
            instance_root.join("global-skill-workspace")
        } else {
            self.workspace_root()?
        };
        let mut manager = SkillManager::new(workspace, instance_root.join("skills"))
            .with_shared_declared_skills(self.declared_skills()?);
        if Self::is_global_session() {
            manager = manager.with_instance_only_roots();
        }
        manager
            .with_discovery_settings(self.discovery.get().cloned().unwrap_or_default())
            .map_err(skill_error)
    }

    async fn run(&self, operation: SkillWorkerOperation) -> SdkResult<Value> {
        let manager = self.manager()?;
        self.run_with_manager(manager, operation).await
    }

    async fn run_with_manager(
        &self,
        manager: SkillManager,
        operation: SkillWorkerOperation,
    ) -> SdkResult<Value> {
        let host = self.permission_host()?;
        if agena_plugin_support::sandbox_operations::enabled() {
            let mutation = operation.is_mutation();
            let use_cache = operation.uses_discovery_cache();
            let snapshot = manager.worker_snapshot();
            let workspace = use_cache.then(|| snapshot.workspace.clone());
            let resources = HostProcessResources {
                reads: snapshot
                    .roots
                    .iter()
                    .map(|root| root.path.clone())
                    .collect(),
                writes: if mutation {
                    snapshot
                        .roots
                        .iter()
                        .filter(|root| root.editable)
                        .map(|root| root.path.clone())
                        .collect()
                } else {
                    Vec::new()
                },
                ..Default::default()
            };
            let request = SkillWorkerRequest {
                manager: snapshot,
                operation,
            };
            if mutation {
                return execute_mutation_worker(host, request, resources).await;
            }
            let input = serde_json::to_value(request)
                .map_err(|error| PluginError::internal_error(&error))?;
            if let Some(workspace) = workspace {
                let directories = self.discovery_directories.clone();
                let cache = worker(move || discovery_directory(&directories, workspace)).await?;
                return crate::sandbox_worker::execute_with_cache(
                    host.as_ref(),
                    "skills.manager",
                    input,
                    resources,
                    cache.path(),
                )
                .await;
            }
            return agena_plugin_support::worker::execute_bundled_worker(
                host.as_ref(),
                "skills.manager",
                input,
                resources,
            )
            .await;
        }
        let filter = agena_plugin_support::permissions::read_filter(host, true)?;
        let predicate = filter.predicate();
        let manager = manager.with_read_filter(Arc::new(move |path| predicate.allows(path)));
        let result = worker(move || operation.execute(manager)).await;
        filter.finish(result)
    }

    async fn require_path(&self, path: &Path, kind: PathKind) -> SdkResult<()> {
        agena_plugin_support::permissions::require_path(
            self.permission_host()?.as_ref(),
            kind,
            path.to_str()
                .ok_or_else(|| PluginError::invalid_params("Skill paths must be valid UTF-8"))?,
        )
        .await
    }

    async fn authorize_id(&self, id: &str, write: bool) -> SdkResult<PathBuf> {
        let manager = self.manager()?;
        self.authorize_id_with(manager, id, write).await
    }

    async fn authorize_id_with(
        &self,
        manager: SkillManager,
        id: &str,
        write: bool,
    ) -> SdkResult<PathBuf> {
        let path: PathBuf = parse(
            self.run_with_manager(
                manager,
                SkillWorkerOperation::ResolvePath { id: id.to_owned() },
            )
            .await?,
        )?;
        if path.to_string_lossy().starts_with("plugin://") {
            if write {
                return Err(PluginError::invalid_params(
                    "Plugin-provided skills are read-only. Create or install a managed copy to edit them.",
                ));
            }
            return Ok(path);
        }
        self.require_path(&path, PathKind::Read).await?;
        if write {
            self.require_path(&path, PathKind::Write).await?;
            if let Some(parent) = path.parent() {
                self.require_path(parent, PathKind::Write).await?;
                self.require_path(&parent.join(".agena-skill.json"), PathKind::Write)
                    .await?;
            }
        }
        Ok(path)
    }

    async fn authorize_tree_write(&self, root: &Path) -> SdkResult<()> {
        let result = execute_source_worker(
            self.permission_host()?,
            SkillSourceOperation::MutationPaths {
                path: root.to_owned(),
            },
        )
        .await
        .map_err(skill_error)?;
        let SkillSourceResult::Paths(paths) = result else {
            return Err(PluginError::internal(
                "invalid skills mutation-path response",
            ));
        };
        for path in paths {
            self.require_path(&path, PathKind::Write).await?;
        }
        Ok(())
    }
}

fn discovery_directory(
    directories: &Mutex<DiscoveryDirectories>,
    workspace: PathBuf,
) -> Result<Arc<tempfile::TempDir>, SkillError> {
    let mut entries = directories
        .lock()
        .map_err(|error| SkillError::new(agena_skills::SkillErrorKind::Io, error.to_string()))?;
    let entry = match entries
        .iter()
        .position(|(path, _)| path == &workspace)
        .and_then(|index| entries.remove(index))
    {
        Some(entry) => entry,
        None => {
            let directory = tempfile::Builder::new()
                .prefix("agena-native-worker-skill-discovery-")
                .tempdir()?;
            (workspace, Arc::new(directory))
        }
    };
    let directory = entry.1.clone();
    entries.push_front(entry);
    entries.truncate(MAX_DISCOVERY_DIRECTORIES);
    Ok(directory)
}

async fn execute_source_download(
    host: Arc<dyn HostClient>,
    request: agena_skills::source::SkillDownloadRequest,
) -> SdkResult<reqwest::Response> {
    let url = request.request.url().clone();
    let route = agena_plugin_support::sandbox_operations::http_route(
        host.as_ref(),
        &url,
        agena_web::WebHttpRoute::default().with_addresses(request.addresses),
    )
    .await?;
    route
        .execute(
            &request.client,
            request.request,
            std::time::Duration::from_secs(20),
            Some(std::time::Duration::from_secs(120)),
            Some(agena_skills::MAX_ARCHIVE_BYTES as u64),
        )
        .await
        .map_err(|error| PluginError::internal(format!("skill archive transfer failed: {error}")))
}

async fn execute_source_worker(
    host: Arc<dyn HostClient>,
    operation: SkillSourceOperation,
) -> Result<SkillSourceResult, SkillError> {
    if !agena_plugin_support::sandbox_operations::enabled() {
        let permit = agena_plugin_support::BLOCKING_PLUGIN_WORKERS
            .acquire()
            .await
            .map_err(|error| {
                SkillError::new(agena_skills::SkillErrorKind::Io, error.to_string())
            })?;
        return tokio::task::spawn_blocking(move || {
            let _permit = permit;
            operation.execute()
        })
        .await
        .map_err(|error| SkillError::new(agena_skills::SkillErrorKind::Io, error.to_string()))?;
    }
    let resources = HostProcessResources {
        reads: operation.read_paths(),
        ..Default::default()
    };
    let input =
        serde_json::to_value(operation).map_err(|error| SkillError::invalid(error.to_string()))?;
    let result = agena_plugin_support::worker::execute_bundled_worker(
        host.as_ref(),
        "skills.source",
        input,
        resources,
    )
    .await
    .map_err(|error| SkillError::new(agena_skills::SkillErrorKind::Io, error.to_string()))?;
    serde_json::from_value(result).map_err(|error| SkillError::invalid(error.to_string()))
}

/// Run the isolated mutation while retaining the same host-side lock used by
/// settings clients. Cancellation signals the runner; the blocking lock is
/// released only after that runner has terminated and reaped the child.
async fn execute_mutation_worker(
    host: Arc<dyn HostClient>,
    request: SkillWorkerRequest,
    resources: HostProcessResources,
) -> SdkResult<Value> {
    let prepared =
        agena_plugin_support::worker::prepare_bundled_worker(host.as_ref(), resources).await?;
    let cancel_on_drop = prepared.cancellation_token().drop_guard();
    let runtime = tokio::runtime::Handle::current();
    let permit = NATIVE_MUTATIONS
        .acquire()
        .await
        .map_err(PluginError::internal)?;
    let task = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let input =
            serde_json::to_value(request).map_err(|error| PluginError::internal_error(&error))?;
        agena_skills::with_mutation_lock(|| {
            runtime.block_on(
                agena_plugin_support::worker::execute_prepared_bundled_worker(
                    prepared,
                    "skills.manager",
                    input,
                ),
            )
        })
        .map_err(skill_error)?
    });
    let _abort = agena_async::AbortOnDrop::new(&task);
    let result = task
        .await
        .map_err(|error| PluginError::internal_error(&error))?;
    drop(cancel_on_drop);
    result
}

/// Worker entry point: only catalog identity, public declarations and explicit
/// operation arguments cross the boundary. No plugin host is initialized.
pub fn execute_worker(operation: &str, mut input: Value) -> SdkResult<Value> {
    let snapshot = input
        .as_object_mut()
        .and_then(|object| object.remove("_agena_permission_snapshot"))
        .filter(|value| !value.is_null())
        .ok_or_else(|| {
            PluginError::from_kind(
                agena_plugin_host::sdk::PluginErrorKind::PolicyDenied,
                "skills worker requires the host permission snapshot",
            )
        })?;
    // The sandbox can expose different directory layouts under different
    // permission snapshots. Reuse native discovery only for the same scope.
    let cache_scope = if input.get("_agena_private_cache").is_some() {
        use sha2::{Digest, Sha256};
        let bytes = serde_json::to_vec(&snapshot).map_err(PluginError::internal)?;
        hex::encode(Sha256::digest(bytes))
    } else {
        String::new()
    };
    let snapshot: agena_runtime_tools::authorization::SandboxPermissionSnapshot =
        serde_json::from_value(snapshot)
            .map_err(|error| PluginError::invalid_params_error(&error))?;
    match operation {
        "skills.manager" => {
            let cache = input
                .as_object_mut()
                .and_then(|object| object.remove("_agena_private_cache"))
                .map(serde_json::from_value::<PathBuf>)
                .transpose()
                .map_err(|error| PluginError::invalid_params_error(&error))?;
            let request: SkillWorkerRequest = parse(input)?;
            let manager = SkillManager::from_worker_snapshot(request.manager).with_read_filter(
                Arc::new(move |path| {
                    matches!(
                        snapshot.authorize_path_access(agena_domain::AccessKind::Read, path),
                        agena_domain::PermissionDecision::Allow
                    )
                }),
            );
            match cache {
                Some(cache) if request.operation.uses_discovery_cache() => request
                    .operation
                    .execute_with_cache(manager, &cache.join("discovery.json"), &cache_scope),
                _ => request.operation.execute(manager),
            }
            .map_err(skill_error)
        }
        "skills.source" => {
            let request: SkillSourceOperation = parse(input)?;
            serde_json::to_value(request.execute().map_err(skill_error)?)
                .map_err(|error| PluginError::internal_error(&error))
        }
        _ => Err(PluginError::invalid_params(format!(
            "unsupported skills worker operation: {operation}"
        ))),
    }
}

async fn worker<T: Send + 'static>(
    operation: impl FnOnce() -> Result<T, SkillError> + Send + 'static,
) -> SdkResult<T> {
    let permit = agena_plugin_support::BLOCKING_PLUGIN_WORKERS
        .acquire()
        .await
        .map_err(|error| PluginError::internal_error(&error))?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        operation()
    })
    .await
    .map_err(|error| PluginError::internal_error(&error))?
    .map_err(skill_error)
}

fn revision(value: &str) -> SdkResult<()> {
    if value.is_empty() {
        return Err(PluginError::invalid_params(
            "Read the current skill or resource and supply its revision.",
        ));
    }
    Ok(())
}

fn parse<T: DeserializeOwned>(value: Value) -> SdkResult<T> {
    serde_json::from_value(if value.is_null() { json!({}) } else { value })
        .map_err(|error| PluginError::invalid_params_error(&error))
}

fn skill_error(error: SkillError) -> PluginError {
    match error.kind {
        agena_skills::SkillErrorKind::Io => PluginError::internal_error(&error),
        _ => PluginError::invalid_params_error(&error),
    }
}

#[cfg(test)]
mod global_scope_tests {
    use super::*;
    use agena_plugin_host::sdk::host_api::{
        HostCallbackContext, run_in_isolated_host_callback_context,
    };

    #[tokio::test]
    async fn global_session_has_only_instance_skill_root_and_no_workspace() {
        run_in_isolated_host_callback_context(
            HostCallbackContext {
                session_id: Some(1),
                ..Default::default()
            },
            async {
                let plugin = SkillsPlugin::new();
                assert!(plugin.workspace_root().is_err());
                let roots = plugin.manager().unwrap().roots();
                assert_eq!(roots.len(), 1);
                assert_eq!(
                    PathBuf::from(&roots[0].path),
                    agena_storage_layout::StorageLayout::current()
                        .root()
                        .join("skills")
                );
            },
        )
        .await;
    }
}
