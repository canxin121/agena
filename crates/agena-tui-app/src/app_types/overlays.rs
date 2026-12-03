use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

use agena_api::management::provider::{
    AuthMethodDescriptor, CredentialId, ProviderAuthCredentialResource, ProviderAvailabilityStatus,
};
use agena_api::resource::ProviderAdapterModelsResource;
use agena_domain::{ModelRef, PermissionConfig, UserInputRequest};
use agena_domain::{PermissionMode, PermissionReplyKind, PermissionRequest, PermissionScope};

use agena_api::resource::ModelCatalogResponse;
use agena_provider::AgenaToolMode;
use agena_provider::draft::ProviderConfigDraft;
use agena_tui::model_catalog::ModelCatalogPresentation;
use agena_tui::permission_prompt::PermissionPromptAutoApproveStatus;
use agena_tui::permission_prompt::PermissionPromptPresentation;
use agena_tui_components::{
    ConfirmDialogState, DashboardSelectionState, EditorDialogState, InputDialogState,
    SectionedListState, SelectableListState, SelectionCursor,
};
pub(crate) use agena_tui_permission_studio::permission_rule_studio::PermissionRuleStudioItem;
use agena_tui_permission_studio::permission_rule_studio::PermissionRuleStudioPresentation;
use agena_tui_settings::{SettingsStudioPresentation, SettingsStudioSectionId};

use super::LineInputOverlay;
use agena_tui::user_input::UserInputPresentation;

#[derive(Debug, Clone)]
pub(crate) struct SettingsStudioOverlay {
    pub(crate) title: String,
    pub(crate) state: SettingsStudioPresentation<SettingsPickerAction>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PermissionStudioSource {
    GlobalConfig,
    WorkspaceConfig,
    Session { session_id: i64 },
    EffectiveSession { session_id: i64 },
}

#[derive(Debug, Clone)]
pub(crate) struct PermissionStudioOverlay {
    pub(crate) title: String,
    pub(crate) footer: String,
    pub(crate) source: PermissionStudioSource,
    pub(crate) title_context: String,
    pub(crate) editable: bool,
    pub(crate) permission: PermissionConfig,
    pub(crate) inherited_permission: agena_domain::PermissionConfig,
    pub(crate) network_rule: Option<PermissionStudioNetworkRuleDraft>,
    pub(crate) save_request: Option<uuid::Uuid>,
    pub(crate) page: PermissionStudioPage,
    pub(crate) state: SectionedListState<PermissionStudioSection>,
    pub(crate) editor: Option<PermissionStudioEditor>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct PermissionStudioLoadRequest {
    pub(crate) id: uuid::Uuid,
    pub(crate) origin_route: std::mem::Discriminant<crate::Route>,
    pub(crate) session_revision: u64,
}

#[derive(Debug, Clone)]
pub(crate) struct PermissionStudioItem {
    pub(crate) label: String,
    pub(crate) value: String,
    pub(crate) source: Option<PermissionStudioValueSource>,
    pub(crate) action: PermissionStudioAction,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PermissionStudioValueSource {
    Current,
    Default,
    Inherited,
    Effective,
}

#[derive(Debug, Clone)]
pub(crate) enum PermissionStudioAction {
    RememberedRules,
    CreateRule,
    EditMode(PermissionStudioModeTarget),
    EditNetworkPolicy,
    Network(PermissionStudioNetworkAction),
    AddToolCommandPattern,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PermissionStudioNetworkAction {
    Source,
    ListSource { deny: bool },
    Offline,
    Outbound,
    AddRule { deny: bool },
    EditRule { deny: bool, index: usize },
    Field(PermissionStudioNetworkField),
    ToggleRuleAction,
    SaveRule,
    CancelRule,
    DeleteRule,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PermissionStudioNetworkField {
    Target,
    Protocol,
    Ports,
    Except,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct PermissionStudioNetworkRuleDraft {
    pub(crate) policy: serde_json::Value,
    pub(crate) effective_policy: serde_json::Value,
    pub(crate) original: Option<(bool, usize)>,
    pub(crate) deny: bool,
    pub(crate) to: String,
    pub(crate) protocol: String,
    pub(crate) ports: String,
    pub(crate) except: String,
}

#[derive(Debug, Clone)]
pub(crate) struct PermissionStudioSection {
    pub(crate) id: PermissionStudioSectionId,
    pub(crate) label: String,
    pub(crate) items: Vec<PermissionStudioItem>,
}

pub(crate) use agena_tui_permission_studio::permission_studio::{
    PermissionStudioFocus, PermissionStudioPage, PermissionStudioSectionId,
};

pub(crate) type PermissionStudioEditor = EditorDialogState<PermissionStudioEditorAction>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PermissionStudioEditorAction {
    Text(PermissionStudioTextTarget),
    AddPathRule,
    EditNetworkPolicy,
    NetworkRuleField(PermissionStudioNetworkField),
    AddToolName,
    AddToolCommandPattern,
}

pub(crate) use agena_tui_permission_studio::PermissionStudioModeTarget;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PermissionStudioTextTarget {
    PathRulePattern { pattern: String },
    ToolNameKey { key: String },
    ToolRuleName { tool_name: String },
}

pub(crate) type SettingsValueEditOverlay = InputDialogState<SettingsFieldSpec>;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum PromptStudioScope {
    Global,
    Workspace,
    #[default]
    Session,
}

impl PromptStudioScope {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Global => "global",
            Self::Workspace => "workspace",
            Self::Session => "session",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct PromptStudioDraft {
    pub layer: agena_prompt_layers::PromptLayer,
    /// Shared saved prompts are managed separately; preserve them on layer edits.
    pub library: Vec<agena_prompt_layers::PromptFragment>,
    pub categories: Vec<String>,
    /// Model-scoped overlays are configuration-only and are preserved while
    /// this editor changes the top-level layer.
    pub models: Vec<serde_json::Value>,
}

#[derive(Debug, Clone)]
pub(crate) enum PromptStudioEditorAction {
    Add(agena_prompt_layers::FragmentId),
    Body(String),
    Title(String),
    Rename(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PromptStudioPickerAction {
    Browse,
    Order,
    Hide,
    Unhide,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct PromptStudioOverlay {
    pub session_id: i64,
    pub session_has_workspace: bool,
    pub scope: PromptStudioScope,
    pub builtins: Vec<agena_prompt_layers::BuiltinPrompt>,
    pub reusable: Vec<agena_prompt_layers::PromptFragment>,
    pub global: PromptStudioDraft,
    pub workspace: PromptStudioDraft,
    pub session: PromptStudioDraft,
    pub saved: [PromptStudioDraft; 3],
    pub global_revision: Option<String>,
    pub workspace_revision: Option<String>,
    pub saving: bool,
    pub selected: usize,
    pub picker: Option<PromptStudioPickerAction>,
    pub picker_selected: usize,
    pub editor: Option<EditorDialogState<PromptStudioEditorAction>>,
    pub status: String,
    pub preview: Option<agena_prompt_layers::PromptResolution>,
    pub preview_request: Option<uuid::Uuid>,
    pub preview_selected: usize,
    pub detail_open: bool,
    pub detail_scroll: std::cell::Cell<u16>,
}

impl PromptStudioOverlay {
    pub(crate) fn has_workspace(&self) -> bool {
        self.scope == PromptStudioScope::Workspace
            || (self.scope == PromptStudioScope::Session && self.session_has_workspace)
    }

    pub(crate) fn scope_index(&self) -> usize {
        match self.scope {
            PromptStudioScope::Global => 0,
            PromptStudioScope::Workspace => 1,
            PromptStudioScope::Session => 2,
        }
    }

    pub(crate) fn draft(&self) -> &PromptStudioDraft {
        match self.scope {
            PromptStudioScope::Global => &self.global,
            PromptStudioScope::Workspace => &self.workspace,
            PromptStudioScope::Session => &self.session,
        }
    }

    pub(crate) fn draft_mut(&mut self) -> &mut PromptStudioDraft {
        match self.scope {
            PromptStudioScope::Global => &mut self.global,
            PromptStudioScope::Workspace => &mut self.workspace,
            PromptStudioScope::Session => &mut self.session,
        }
    }
}

pub(crate) use agena_tui::choice::ChoicePickerItem as ChoiceItem;

#[derive(Debug, Clone)]
pub(crate) struct ChoiceOverlay {
    pub(crate) presentation: agena_tui::choice::ChoicePresentation,
    pub(crate) action: ChoiceOverlayAction,
}

#[derive(Debug, Clone)]
#[allow(clippy::large_enum_variant)]
pub(crate) enum ChoiceOverlayAction {
    NativeAgent(Box<crate::app_native_agent::NativeAgentMenu>),
    Exit,
    SessionProfile {
        session_id: i64,
    },
    BotAgentProfile,
    MessageQueue {
        session_id: i64,
    },
    QueuedMessage {
        session_id: i64,
        execution_id: agena_domain::ExecutionId,
    },
    StoppedMessageQueue {
        session_id: i64,
    },
    InsertContent {
        workspace_id: i64,
        draft_slot: crate::DraftSlot,
        request_id: uuid::Uuid,
        skills: Vec<agena_api::skills::SkillSummary>,
    },
    RewindMode {
        session_id: i64,
        at_message_id: i64,
        message_document: agena_domain::ComposerDocument,
        target: String,
    },
    ClearMode {
        session_id: i64,
    },
    SettingsField(SettingsFieldSpec),
    SettingsFieldSource {
        field: SettingsFieldSpec,
        local_value: Option<serde_json::Value>,
        model_editor: Option<agena_tui::model_chooser::SessionModelChooserPurpose>,
    },
    SessionModelMode {
        step: SessionModelModeStep,
        session_id: Option<i64>,
        model: Option<ModelRef>,
        explicit_local: bool,
    },
    ExternalAgentOptions {
        session_id: i64,
        agent: agena_domain::ExternalAgent,
        changes: Vec<agena_domain::ExternalAgentOptionChange>,
    },
    ExternalAgentWork {
        session_id: i64,
    },
    SessionModelModeSource {
        step: SessionModelModeStep,
        session_id: i64,
        model: Option<ModelRef>,
        selected: agena_domain::ExecutionSelection,
    },
    SessionModelSource {
        session_id: i64,
        model: Option<ModelRef>,
        selected: agena_domain::ExecutionSelection,
        local_value: agena_domain::ExecutionSelection,
    },
    ModelSelectionMode {
        explicit_local: bool,
        purpose: agena_tui::model_chooser::SessionModelChooserPurpose,
        model: ModelRef,
        step: SessionModelModeStep,
        thinking_mode: Option<String>,
        speed_mode: Option<String>,
        verbosity: Option<String>,
    },
    ProviderStudioField(ProviderStudioField),
    ProviderStudioCredentials,
    ProviderStudioAuthFormField(usize),
    ProviderStudioModelField(ProviderModelConfigField),
    PermissionRuleStudio(PermissionRuleStudioChoiceField),
    RememberedPermissionRules {
        source: PermissionStudioSource,
        workspace_id: Option<i64>,
        rules: Vec<agena_api::resource::PermissionRuleResource>,
    },
    PermissionStudioMode(PermissionStudioModeTarget),
    PermissionStudioSource(PermissionStudioModeTarget),
    PermissionStudioNetworkSource,
    PermissionStudioNetworkListSource {
        deny: bool,
    },
    PermissionStudioNetworkProtocol,
    PermissionStudioAddEntries(PermissionStudioCatalogKind),
    PermissionStudioAddEntriesMode {
        kind: PermissionStudioCatalogKind,
        entries: Vec<String>,
        add_custom_after: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PermissionStudioCatalogKind {
    ToolNames,
}

pub(crate) const PERMISSION_STUDIO_CUSTOM_ENTRY: &str = "__agena_permission_custom_entry__";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SessionModelModeStep {
    ThinkingMode,
    SpeedMode,
    Verbosity,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PermissionRuleStudioChoiceField {
    SubjectKind,
    PathAccessKind,
    Scope,
    Mode,
}

#[derive(Debug, Clone)]
pub(crate) struct SettingsFieldSpec {
    /// Set only by an explicit Local source choice for this editor instance.
    pub(crate) explicit_local: bool,
    pub(crate) section: SettingsStudioSectionId,
    pub(crate) workspace: bool,
    pub(crate) path: String,
    pub(crate) label_key: &'static str,
    pub(crate) description_key: &'static str,
    pub(crate) kind: SettingsFieldKind,
    /// Dynamic label override (e.g. a plugin-contributed activity kind).
    pub(crate) label_override: Option<String>,
    /// Dynamic description override (e.g. a plugin-contributed activity kind).
    pub(crate) description_override: Option<String>,
}

/// Synthetic settings paths used only to route the existing single-line
/// editor to the server-owned MCP control API. They are never written to
/// `agena.json`.
pub(crate) const MCP_SERVER_URL_SETTINGS_PATH: &str = "__agena.mcp_server.server_url";

#[derive(Debug, Clone, Copy)]
pub(crate) enum SettingsFieldKind {
    String,
    Bool,
    Integer,
}

#[derive(Debug, Clone)]
pub(crate) enum SettingsPickerAction {
    EditField(SettingsFieldSpec),
    EditSessionPrompts(i64),
    EditSessionProfile(i64),
    ToggleMcpServer,
    EditMcpServerUrl,
    OpenGlobalDefaultModelChooser,
    OpenWorkspaceDefaultModelChooser,
    OpenAuxiliaryModelChooser { workspace: bool },
    OpenPermissionApprovalModelChooser,
    OpenWorkspacePermissionApprovalModelChooser,
    OpenProviderList,
    OpenModelCatalogWorkbench,
    OpenGlobalPermissionWorkbench,
    OpenWorkspacePermissionWorkbench,
    OpenCurrentSessionPermissionWorkbench,
    OpenSessionEffectivePermissionView(i64),
    OpenPluginWorkbench,
    OpenMcpWorkbench,
    OpenSkillsWorkbench,
    OpenConfigFile,
    OpenTerminalDiagnostics,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PermissionRuleDraft {
    pub(crate) subject_kind: PermissionRuleSubjectKind,
    pub(crate) tool_name: String,
    pub(crate) qualifier: String,
    pub(crate) path_access_kind: String,
    pub(crate) workspace_root: String,
    pub(crate) target_path: String,
    pub(crate) network_target: String,
    pub(crate) network_host: String,
    pub(crate) network_port: String,
    pub(crate) scope: String,
    pub(crate) session_id: String,
    pub(crate) mode: PermissionMode,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PermissionRuleSubjectKind {
    Tool,
    PathAccess,
    NetworkAccess,
}

#[derive(Debug, Clone)]
pub(crate) struct PermissionRuleStudioOverlay {
    pub(crate) rule_id: Option<i64>,
    pub(crate) draft: PermissionRuleDraft,
    pub(crate) initial_draft: PermissionRuleDraft,
    pub(crate) editable: bool,
    pub(crate) scope_locked: bool,
    pub(crate) save_request: Option<uuid::Uuid>,
    /// Permission prompt suspended while the user edits a pre-filled rule.
    ///
    /// Keeping this on the route instead of in `App::overlay` prevents an
    /// invisible modal from intercepting all input while the full-screen rule
    /// editor is active.
    pub(crate) return_permission: Option<PermissionOverlay>,
    pub(crate) presentation: PermissionRuleStudioPresentation<PermissionRuleStudioAction>,
    pub(crate) editor: Option<PermissionRuleStudioEditor>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PermissionRuleStudioAction {
    SubjectKind,
    ToolName,
    Qualifier,
    PathAccessKind,
    WorkspaceRoot,
    TargetPath,
    NetworkTarget,
    Scope,
    SessionId,
    Mode,
}

pub(crate) type PermissionRuleStudioEditor = EditorDialogState<PermissionRuleStudioEditField>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PermissionRuleStudioEditField {
    ToolName,
    Qualifier,
    WorkspaceRoot,
    TargetPath,
    NetworkTarget,
    SessionId,
}

#[derive(Debug, Clone)]
pub(crate) struct UserInputOverlay {
    pub(crate) session_id: i64,
    pub(crate) request: UserInputRequest,
    pub(crate) presentation: UserInputPresentation,
}

#[derive(Debug, Clone)]
pub(crate) struct PermissionOverlay {
    pub(crate) session_id: i64,
    pub(crate) request: PermissionRequest,
    pub(crate) presentation: PermissionPromptPresentation,
    /// Live async status of the "auto-approve" choice; `None` when idle.
    pub(crate) auto_approve: Option<PermissionPromptAutoApproveStatus>,
}

#[derive(Debug, Clone)]
pub(crate) enum PendingInteractiveOverlayTarget {
    Permission {
        request: Box<PermissionRequest>,
    },
    UserInput {
        session_id: i64,
        request: Box<UserInputRequest>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PendingInteractiveKind {
    Permission,
    UserInput,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PermissionOverlayChoice {
    OpenScope(agena_tui::permission_prompt::PermissionPromptDecision),
    Reply {
        kind: PermissionReplyKind,
        scope: Option<PermissionScope>,
    },
    AutoApprove,
    EditRule,
    Details,
}

pub(crate) type ConfirmOverlay = ConfirmDialogState<ConfirmAction>;

#[derive(Debug, Clone)]
pub(crate) enum ConfirmAction {
    NativeAgentChange {
        session_id: i64,
        action: agena_domain::ExternalAgentSessionAction,
    },
    SettingsRestoreDefault {
        field: SettingsFieldSpec,
    },
    PermissionStudioRestoreDefault {
        target: PermissionStudioModeTarget,
    },
    PermissionStudioRestoreNetworkList {
        deny: bool,
    },
    Rewind {
        session_id: i64,
        at_message_id: i64,
        message_document: agena_domain::ComposerDocument,
        target: String,
        mode: agena_domain::RewindMode,
    },
    Clear {
        session_id: i64,
        mode: agena_api::commands::SessionClearMode,
    },
    PermissionStudioDeletePathRule {
        pattern: String,
    },
    PermissionStudioDeleteNetworkPolicy,
    PermissionStudioNetworkPreset {
        allow: bool,
    },
    PermissionStudioDeleteNetworkRule {
        deny: bool,
        index: usize,
    },
    PermissionStudioDeleteToolName {
        key: String,
    },
    PermissionStudioDeleteToolRule {
        tool_name: String,
    },
    PermissionStudioDeleteToolCommandPattern {
        tool_name: String,
        pattern: String,
    },
    ProviderStudioDisconnectCredential {
        credential_id: CredentialId,
    },
    ProviderStudioDeleteProvider {
        provider_id: String,
    },
    ProviderStudioDeleteAdapter {
        adapter_id: String,
    },
    ProviderStudioDeleteModel {
        adapter_id: String,
        model_id: String,
    },
}

#[derive(Debug, Clone)]
pub(crate) struct PathBrowserOverlay {
    pub(crate) presentation: agena_tui::path_browser::PathBrowserPresentation,
    pub(crate) target: PathBrowserTarget,
    pub(crate) path_actions: BTreeMap<String, PathBuf>,
    /// The directory currently being browsed. It is also reflected in the
    /// editable path input whenever directory navigation completes.
    pub(crate) current_directory: PathBuf,
}

/// Display a directory as an editable path prefix. Keeping the trailing path
/// separator means a user can immediately type a child filename or folder
/// name and have the browser resolve it beneath the visible directory.
pub(crate) fn path_browser_directory_input(path: &Path) -> String {
    let mut input = path.display().to_string();
    if !input.ends_with(std::path::MAIN_SEPARATOR) {
        input.push(std::path::MAIN_SEPARATOR);
    }
    input
}

pub(crate) use agena_tui::path_browser::PathBrowserMode;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PathBrowserTarget {
    PermissionRuleStudio(PermissionRuleStudioPathField),
    FileAttachment { images_only: bool },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PermissionRuleStudioPathField {
    WorkspaceRoot,
    TargetPath,
}

pub(crate) use agena_tui::timeline::{TimelineItem, TimelineOverlay, TimelinePresentation};

#[derive(Clone)]
pub(crate) struct ProviderStudioOverlay {
    pub(crate) title: String,
    pub(crate) footer: String,
    pub(crate) show_provider_list: bool,
    pub(crate) providers: SelectableListState<ProviderStudioProviderRow>,
    pub(crate) selection: DashboardSelectionState<ProviderStudioFocus>,
    pub(crate) draft: ProviderConfigDraft,
    pub(crate) dirty: bool,
    pub(crate) availability: ProviderAvailabilityStatus,
    pub(crate) auth_methods: Vec<AuthMethodDescriptor>,
    pub(crate) auth_credentials: Vec<ProviderAuthCredentialResource>,
    pub(crate) auth_catalog_request: Option<uuid::Uuid>,
    pub(crate) credential_request: Option<uuid::Uuid>,
    pub(crate) auth_flow: Option<crate::provider_studio::provider_auth::ProviderStudioAuthFlow>,
    pub(crate) adapter_models: Vec<ProviderAdapterModelsResource>,
    pub(crate) catalog_matches: BTreeMap<String, agena_api::resource::CatalogModelResource>,
    pub(crate) catalog_selections: BTreeMap<String, agena_api::resource::CatalogModelResource>,
    pub(crate) catalog_match_generation: u64,
    pub(crate) catalog_matches_loading: bool,
    pub(crate) catalog_match_error: Option<String>,
    pub(crate) configured_adapter_ids: BTreeSet<String>,
    pub(crate) adapter_candidate_ids: Vec<String>,
    pub(crate) selected_adapter_ids: BTreeSet<String>,
    pub(crate) selected_model_keys: BTreeSet<String>,
    pub(crate) listing_adapter_models: bool,
    pub(crate) save_request: Option<uuid::Uuid>,
    pub(crate) pending_adapter_models: Option<uuid::Uuid>,
    pub(crate) detail_page: Option<ProviderStudioDetailPage>,
    pub(crate) model_page: Option<ProviderStudioModelPage>,
    pub(crate) editor: Option<ProviderStudioEditor>,
}

impl std::fmt::Debug for ProviderStudioOverlay {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ProviderStudioOverlay")
            .field("provider_id", &self.draft.provider_id)
            .field("auth_method", &self.draft.auth.method)
            .field("dirty", &self.dirty)
            .finish_non_exhaustive()
    }
}

impl ProviderStudioOverlay {
    pub(crate) fn mark_dirty(&mut self) {
        self.dirty = true;
        self.pending_adapter_models = None;
        self.listing_adapter_models = false;
    }

    pub(crate) fn begin_save(&mut self) -> uuid::Uuid {
        let request_id = uuid::Uuid::new_v4();
        self.save_request = Some(request_id);
        request_id
    }
}

#[derive(Debug, Clone)]
pub(crate) struct ProviderStudioProviderRow {
    pub(crate) provider_id: Option<String>,
    pub(crate) label: String,
    pub(crate) detail: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProviderStudioFocus {
    Fields,
    Adapters,
    Models,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProviderStudioField {
    ProviderId,
    Enabled,
    AuthMethod,
    Credentials,
    Settings,
    BaseUrl,
    OpenAiPath,
    AnthropicPath,
    GeminiPath,
    Dialect,
    AuthConfig(usize),
    RequestTimeoutSecs,
    ConnectTimeoutSecs,
}

#[derive(Debug, Clone)]
pub(crate) struct ProviderStudioDetailPage {
    pub(crate) title: String,
    pub(crate) footer: String,
    pub(crate) selection: SelectionCursor,
}

#[derive(Debug, Clone)]
pub(crate) struct ProviderStudioModelPage {
    pub(crate) title: String,
    pub(crate) footer: String,
    pub(crate) adapter_id: String,
    pub(crate) original_model_id: String,
    pub(crate) draft: ProviderModelConfigDraft,
    pub(crate) selected_catalog: Option<agena_api::resource::CatalogModelResource>,
    pub(crate) catalog_selection_manual: bool,
    pub(crate) selection: SelectionCursor,
}

#[derive(Debug, Clone)]
pub(crate) struct ProviderModelConfigDraft {
    pub(crate) model_id: String,
    pub(crate) enabled: bool,
    pub(crate) native_compaction: bool,
    pub(crate) compaction: agena_domain::ModelCompactionConfig,
    /// Catalog entry this route is explicitly matched to. Preserved across an
    /// edit so saving a model does not drop a corrected match.
    pub(crate) catalog_model_id: Option<String>,
    pub(crate) agena_tool_mode: AgenaToolMode,
    pub(crate) agena_tool_mode_configured: bool,
    pub(crate) display_name: String,
    pub(crate) lifecycle: String,
    pub(crate) context_window_tokens: String,
    pub(crate) max_input_tokens: String,
    pub(crate) max_output_tokens: String,
    pub(crate) input_modalities: BTreeSet<String>,
    pub(crate) features: BTreeSet<String>,
    pub(crate) output_modalities: String,
    pub(crate) supported_thinking_modes: BTreeSet<String>,
    pub(crate) supported_speed_modes: BTreeSet<String>,
    pub(crate) description: String,
    pub(crate) definition: agena_provider::ConfiguredModelDefinition,
}

pub(crate) use agena_tui_provider_studio::ProviderModelConfigField;

pub(crate) type ProviderStudioEditor = EditorDialogState<ProviderStudioEditorAction>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ProviderStudioEditorAction {
    Field(ProviderStudioField),
    AuthFormField(usize),
    AuthCallback,
    AdapterUserAgent { adapter_id: String },
    NewModel { adapter_id: String },
    ModelField(ProviderModelConfigField),
}

#[derive(Debug, Clone)]
pub(crate) struct ModelCatalogStudioOverlay {
    pub(crate) summary: ModelCatalogResponse,
    pub(crate) presentation: ModelCatalogPresentation,
    pub(crate) editor: Option<LineInputOverlay>,
    pub(crate) model_target: Option<(String, String)>,
    pub(crate) rows: Vec<agena_api::resource::CatalogModelResource>,
}
