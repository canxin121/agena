//! # agena-tui-plugin-workbench
//!
//! Plugin workbench presentation state, schema-driven configuration editing,
//! and interaction protocol for the Agena terminal UI.
//!
//! ## Architecture Position
//!
//! Built on top of [`agena_tui`](../agena_tui/index.html) and
//! [`agena_tui_components`](../agena_tui_components/index.html), this crate owns
//! the plugin workbench UI model consumed by [`agena_tui_app`](../agena_tui_app/index.html).
//! The application projects plugin manifests, configuration JSON sources, and
//! runtime diagnostics into this crate; this crate handles list filtering,
//! detail tab navigation, JSON Schema introspection, staged config edits,
//! drilldown stacks, and rendering while leaving persistence, reload, and
//! process control as application effects.
//!
//! ## Module Index
//!
//! - Root exports (`PluginWorkbenchMode`, `PluginDetailTab`, `PluginTransportFilter`,
//!   `PluginConfigFilter`, `PluginWorkbenchListPresentation`, `PluginWorkbenchState`,
//!   `PluginWorkbenchNavigation`): List/detail navigation, filters, and key handling.
//! - `api` (re-exported from internal `model`): Curated workbench helpers for
//!   config actions, schema resolution, validation, state updates, and rendering.
//! - Re-exported model types (`PluginWorkbenchOverlay`, `PluginWorkbenchPlugin`,
//!   `ConfigSectionView`, `ConfigRowView`, `ConfigDiagnostic`, etc.): Complete
//!   presentation data structures for plugin inspection and configuration editing.
//!
//! ## Related Crates
//!
//! - [agena_docs](../agena_docs/index.html) — Workspace architecture and documentation index.
//! - [agena_tui](../agena_tui/index.html) — Core terminal presentation primitives, keymap, and i18n.
//! - [agena_tui_components](../agena_tui_components/index.html) — Reusable ratatui widgets, editors, and pickers.
//! - [agena_tui_transcript](../agena_tui_transcript/index.html) — Transcript rendering and viewport state.
//! - [agena_tui_session](../agena_tui_session/index.html) — Session hub, list, and navigation views.
//! - [agena_tui_app](../agena_tui_app/index.html) — Top-level TUI application shell and event loop.
//! - [agena_client](../agena_client/index.html) — Runtime client transport and RPC bindings.

mod model;
pub use model::api;
pub use model::*;

use agena_tui::i18n::I18n;
use std::borrow::Cow;

use crossterm::event::KeyEvent;

use agena_tui_components::{
    Editor, SearchPicker, SearchPickerConfig, SearchPickerItem, SearchPickerNoCustom,
    SearchPickerSelectionMode,
};
use serde_json::Value as JsonValue;

use agena_tui::keymap::{KeyAction, KeyContext, resolve};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Mode of the plugin workbench.
pub enum PluginWorkbenchMode {
    List,
    Detail,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Detail tab of the plugin workbench.
pub enum PluginDetailTab {
    Config,
    Tools,
    Hooks,
    Commands,
    Capabilities,
    Logs,
    Diagnostics,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Transport filter of the plugin workbench.
pub enum PluginTransportFilter {
    All,
    Static,
    Stdio,
    Cdylib,
    Http,
    Wasm,
    Other,
}

impl PluginTransportFilter {
    /// Returns the localized display label for this transport filter.
    pub fn label(self, i18n: &I18n) -> String {
        match self {
            Self::All => i18n.text("plugin-workbench-filter-all"),
            Self::Static => "native".to_owned(),
            Self::Stdio => "stdio".to_owned(),
            Self::Cdylib => "cdylib".to_owned(),
            Self::Http => "http".to_owned(),
            Self::Wasm => "wasm".to_owned(),
            Self::Other => i18n.text("plugin-workbench-filter-other"),
        }
    }

    /// Advances to the next `PluginTransportFilter` variant in cycle order.
    pub fn next(self) -> Self {
        match self {
            Self::All => Self::Static,
            Self::Static => Self::Stdio,
            Self::Stdio => Self::Cdylib,
            Self::Cdylib => Self::Http,
            Self::Http => Self::Wasm,
            Self::Wasm => Self::Other,
            Self::Other => Self::All,
        }
    }

    /// Returns `true` if the given plugin transport name satisfies this filter.
    pub fn matches(self, transport: &str) -> bool {
        match self {
            Self::All => true,
            Self::Static => matches!(transport, "static" | "native"),
            Self::Stdio => transport == "stdio",
            Self::Cdylib => transport == "cdylib",
            Self::Http => transport == "http",
            Self::Wasm => transport == "wasm",
            Self::Other => !matches!(
                transport,
                "static" | "native" | "stdio" | "cdylib" | "http" | "wasm"
            ),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Config filter of the plugin workbench.
pub enum PluginConfigFilter {
    All,
    Valid,
    Missing,
    SchemaMissing,
    Issues,
    NeedsRestart,
    RuntimeIssue,
}

impl PluginConfigFilter {
    /// Returns the localized display label for this configuration status filter.
    pub fn label(self, i18n: &I18n) -> String {
        match self {
            Self::All => i18n.text("plugin-workbench-filter-all"),
            Self::Valid => i18n.text("plugin-workbench-status-valid"),
            Self::Missing => i18n.text("plugin-workbench-status-missing"),
            Self::SchemaMissing => i18n.text("plugin-workbench-status-schema-missing"),
            Self::Issues => i18n.text("plugin-workbench-status-issues"),
            Self::NeedsRestart => i18n.text("plugin-workbench-status-needs-restart"),
            Self::RuntimeIssue => i18n.text("plugin-workbench-status-runtime-issue"),
        }
    }

    /// Advances to the next `PluginConfigFilter` variant in cycle order.
    pub fn next(self) -> Self {
        match self {
            Self::All => Self::Valid,
            Self::Valid => Self::Missing,
            Self::Missing => Self::SchemaMissing,
            Self::SchemaMissing => Self::Issues,
            Self::Issues => Self::NeedsRestart,
            Self::NeedsRestart => Self::RuntimeIssue,
            Self::RuntimeIssue => Self::All,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Value of a plugin config filter.
pub enum PluginConfigFilterValue {
    Valid,
    Missing,
    SchemaMissing,
    Issues,
    NeedsRestart,
    RuntimeIssue,
}

#[derive(Debug, Clone)]
/// A list item of the plugin workbench.
pub struct PluginWorkbenchListItem {
    pub key: String,
    pub search_text: Vec<String>,
    pub transport: String,
    pub config_filter_value: PluginConfigFilterValue,
}

#[derive(Debug, Clone)]
/// Presentation of the plugin workbench list.
pub struct PluginWorkbenchListPresentation {
    pub query: Editor,
    pub transport_filter: PluginTransportFilter,
    pub config_filter: PluginConfigFilter,
    items: Vec<PluginWorkbenchListItem>,
    visible_indices: Vec<usize>,
    selected_visible_index: usize,
}

/// Opaque display row for a schema-aware configuration action or value picker.
/// The App keeps schema paths, JSON values, branch records, and persistence
/// operations in a key-to-concrete-effect map.
#[derive(Debug, Clone)]
pub struct PluginConfigPickerItem {
    pub key: String,
    pub label: String,
    pub detail: Option<String>,
    pub initially_selected: bool,
}

impl SearchPickerItem for PluginConfigPickerItem {
    fn search_picker_key(&self) -> Cow<'_, str> {
        Cow::Borrowed(self.key.as_str())
    }

    fn search_picker_label(&self) -> Cow<'_, str> {
        Cow::Borrowed(self.label.as_str())
    }

    fn search_picker_detail(&self) -> Option<Cow<'_, str>> {
        self.detail.as_deref().map(Cow::Borrowed)
    }
}

/// Search picker overlay type specialized for selecting plugin configuration options.
pub type PluginConfigPickerPresentation =
    SearchPicker<PluginConfigPickerItem, SearchPickerNoCustom, (), Editor>;

/// Creates a configured `PluginConfigPickerPresentation` overlay.
pub fn new_plugin_config_picker(
    title: String,
    prompt: String,
    footer: String,
    empty_message: String,
    multi_select: bool,
    items: Vec<PluginConfigPickerItem>,
) -> PluginConfigPickerPresentation {
    let selected = items
        .iter()
        .position(|item| item.initially_selected)
        .unwrap_or_default();
    let checked_keys = items
        .iter()
        .filter(|item| item.initially_selected)
        .map(|item| item.key.clone())
        .collect::<Vec<_>>();
    let mut presentation = PluginConfigPickerPresentation::new(
        title,
        prompt,
        footer,
        empty_message,
        Editor::default(),
        SearchPickerConfig {
            selection_mode: if multi_select {
                SearchPickerSelectionMode::Multiple
            } else {
                SearchPickerSelectionMode::Single
            },
            ..SearchPickerConfig::select_only()
        },
        None,
        (),
    );
    presentation.replace_items(items);
    presentation.selected = selected;
    presentation.checked_keys = checked_keys;
    presentation
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Action of the plugin config picker.
pub enum PluginConfigPickerAction {
    Close,
    MoveUp,
    MoveDown,
    PageUp,
    PageDown,
    Toggle,
    Accept,
}

#[derive(Debug, Clone, PartialEq, Eq)]
/// Effect produced by the plugin config picker.
pub enum PluginConfigPickerEffect {
    Close,
    Activate { key: String },
    KeepOpen,
}

/// Applies a `PluginConfigPickerAction` and returns the resulting effect.
pub fn reduce_plugin_config_picker(
    presentation: &mut PluginConfigPickerPresentation,
    action: PluginConfigPickerAction,
) -> PluginConfigPickerEffect {
    match action {
        PluginConfigPickerAction::Close => PluginConfigPickerEffect::Close,
        PluginConfigPickerAction::MoveUp => {
            presentation.move_selection(-1);
            PluginConfigPickerEffect::KeepOpen
        }
        PluginConfigPickerAction::MoveDown => {
            presentation.move_selection(1);
            PluginConfigPickerEffect::KeepOpen
        }
        PluginConfigPickerAction::PageUp => {
            presentation.move_selection_page(-1);
            PluginConfigPickerEffect::KeepOpen
        }
        PluginConfigPickerAction::PageDown => {
            presentation.move_selection_page(1);
            PluginConfigPickerEffect::KeepOpen
        }
        PluginConfigPickerAction::Toggle => {
            presentation.toggle_selected();
            PluginConfigPickerEffect::KeepOpen
        }
        PluginConfigPickerAction::Accept => presentation
            .selected_item()
            .map(|item| PluginConfigPickerEffect::Activate {
                key: item.key.clone(),
            })
            .unwrap_or(PluginConfigPickerEffect::KeepOpen),
    }
}

impl PluginWorkbenchListPresentation {
    /// Creates a plugin workbench list presentation initialized with items and a query.
    pub fn new(items: Vec<PluginWorkbenchListItem>, query: impl Into<String>) -> Self {
        let mut presentation = Self {
            query: Editor::from_text(query.into()),
            transport_filter: PluginTransportFilter::All,
            config_filter: PluginConfigFilter::All,
            items,
            visible_indices: Vec::new(),
            selected_visible_index: 0,
        };
        presentation.rebuild_visible_indices();
        presentation
    }

    /// Replaces the list items while preserving selection on the same plugin key if possible.
    pub fn replace_items(&mut self, items: Vec<PluginWorkbenchListItem>) {
        let selected_key = self.selected_key().map(str::to_owned);
        self.items = items;
        self.rebuild_visible_indices();
        if let Some(selected_key) = selected_key {
            self.select_key(selected_key.as_str());
        }
    }

    /// Returns the number of plugins currently visible after filtering.
    pub fn visible_len(&self) -> usize {
        self.visible_indices.len()
    }

    /// Returns the plugin key at `visible_index`, if within bounds.
    pub fn visible_key(&self, visible_index: usize) -> Option<&str> {
        self.visible_indices
            .get(visible_index)
            .and_then(|index| self.items.get(*index))
            .map(|item| item.key.as_str())
    }

    /// Returns the plugin key of the currently selected visible row, if any.
    pub fn selected_key(&self) -> Option<&str> {
        self.visible_key(self.selected_visible_index)
    }

    /// Returns the index of the currently selected visible row.
    pub fn selected_visible_index(&self) -> usize {
        self.selected_visible_index
    }

    /// Selects the visible row matching `key`, if present.
    pub fn select_key(&mut self, key: &str) {
        if let Some(index) =
            (0..self.visible_indices.len()).find(|index| self.visible_key(*index) == Some(key))
        {
            self.selected_visible_index = index;
        }
        self.clamp_selection();
    }

    /// Appends text to the filter query and rebuilds the visible plugin list.
    pub fn append_query_text(&mut self, text: &str) {
        self.query.insert_str(text);
        self.rebuild_visible_indices();
    }

    fn rebuild_visible_indices(&mut self) {
        let query = self.query.text().trim().to_ascii_lowercase();
        self.visible_indices = self
            .items
            .iter()
            .enumerate()
            .filter_map(|(index, item)| {
                let matches_query = query.is_empty()
                    || item
                        .search_text
                        .iter()
                        .any(|text| text.to_ascii_lowercase().contains(query.as_str()));
                let matches_transport = self.transport_filter.matches(item.transport.as_str());
                let matches_config = match self.config_filter {
                    PluginConfigFilter::All => true,
                    PluginConfigFilter::Valid => {
                        item.config_filter_value == PluginConfigFilterValue::Valid
                    }
                    PluginConfigFilter::Missing => {
                        item.config_filter_value == PluginConfigFilterValue::Missing
                    }
                    PluginConfigFilter::SchemaMissing => {
                        item.config_filter_value == PluginConfigFilterValue::SchemaMissing
                    }
                    PluginConfigFilter::Issues => {
                        item.config_filter_value == PluginConfigFilterValue::Issues
                    }
                    PluginConfigFilter::NeedsRestart => {
                        item.config_filter_value == PluginConfigFilterValue::NeedsRestart
                    }
                    PluginConfigFilter::RuntimeIssue => {
                        item.config_filter_value == PluginConfigFilterValue::RuntimeIssue
                    }
                };
                (matches_query && matches_transport && matches_config).then_some(index)
            })
            .collect();
        self.clamp_selection();
    }

    fn clamp_selection(&mut self) {
        self.selected_visible_index = self
            .selected_visible_index
            .min(self.visible_indices.len().saturating_sub(1));
    }

    fn move_selection(&mut self, delta: isize) {
        if self.visible_indices.is_empty() {
            self.selected_visible_index = 0;
            return;
        }
        self.selected_visible_index = (self.selected_visible_index as isize + delta)
            .clamp(0, self.visible_indices.len().saturating_sub(1) as isize)
            as usize;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Effect produced by the plugin workbench list.
pub enum PluginWorkbenchListEffect {
    KeepOpen,
    Refresh,
}

/// Handles a key event on the plugin list view and returns the resulting effect.
pub fn handle_list_key(
    presentation: &mut PluginWorkbenchListPresentation,
    key: KeyEvent,
) -> PluginWorkbenchListEffect {
    match resolve(KeyContext::PluginList, key) {
        Some(KeyAction::PluginCycleTransport) => {
            presentation.transport_filter = presentation.transport_filter.next();
            presentation.rebuild_visible_indices();
        }
        Some(KeyAction::PluginCycleConfig) => {
            presentation.config_filter = presentation.config_filter.next();
            presentation.rebuild_visible_indices();
        }
        Some(KeyAction::Refresh) => return PluginWorkbenchListEffect::Refresh,
        Some(KeyAction::MoveUp) => presentation.move_selection(-1),
        Some(KeyAction::MoveDown) => presentation.move_selection(1),
        _ => {
            let before = presentation.query.text().to_owned();
            presentation.query.handle_line_input_key(key);
            if presentation.query.text() != before {
                presentation.rebuild_visible_indices();
            }
        }
    }
    PluginWorkbenchListEffect::KeepOpen
}

/// Scalar snapshot exchanged with the app adapter. Concrete plugin host
/// records and schema internals remain behind the adapter boundary.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PluginWorkbenchSnapshot {
    pub selected_plugin_id: Option<String>,
    pub plugin_ids: Vec<String>,
    pub config: Option<JsonValue>,
    pub validation_messages: Vec<String>,
    pub show_diff: bool,
}

#[derive(Debug, Clone, PartialEq)]
/// Action of the plugin workbench.
pub enum PluginWorkbenchAction {
    SelectPlugin(String),
    MoveSelection(isize),
    OpenConfigPath(Vec<String>),
    EditValue(JsonValue),
    DeleteValue,
    ResetValue,
    Validate,
    ToggleDiff,
}

#[derive(Debug, Clone, PartialEq)]
/// Effect produced by the plugin workbench.
pub enum PluginWorkbenchEffect {
    LoadPlugins,
    SaveConfig { plugin_id: String, value: JsonValue },
    InspectPlugin { plugin_id: String },
    ReadPluginLogs { plugin_id: String },
}

#[derive(Debug, Clone, Default, PartialEq)]
/// State of the plugin workbench.
pub struct PluginWorkbenchState {
    pub snapshot: PluginWorkbenchSnapshot,
    pub selected_path: Vec<String>,
}

impl PluginWorkbenchState {
    /// Applies a `PluginWorkbenchAction` to the workbench state and returns an optional effect.
    pub fn reduce(&mut self, action: PluginWorkbenchAction) -> Option<PluginWorkbenchEffect> {
        match action {
            PluginWorkbenchAction::SelectPlugin(plugin_id) => {
                self.snapshot.selected_plugin_id = Some(plugin_id);
                None
            }
            PluginWorkbenchAction::MoveSelection(delta) => {
                if self.snapshot.plugin_ids.is_empty() {
                    return None;
                }
                let current = self
                    .snapshot
                    .selected_plugin_id
                    .as_ref()
                    .and_then(|id| self.snapshot.plugin_ids.iter().position(|item| item == id))
                    .unwrap_or_default();
                let next = current
                    .saturating_add_signed(delta)
                    .min(self.snapshot.plugin_ids.len().saturating_sub(1));
                self.snapshot.selected_plugin_id = self.snapshot.plugin_ids.get(next).cloned();
                None
            }
            PluginWorkbenchAction::OpenConfigPath(path) => {
                self.selected_path = path;
                None
            }
            PluginWorkbenchAction::EditValue(value) => {
                self.snapshot.config = Some(value);
                self.snapshot.selected_plugin_id.clone().map(|plugin_id| {
                    PluginWorkbenchEffect::SaveConfig {
                        plugin_id,
                        value: self.snapshot.config.clone().unwrap_or(JsonValue::Null),
                    }
                })
            }
            PluginWorkbenchAction::DeleteValue => {
                self.snapshot.config = None;
                None
            }
            PluginWorkbenchAction::ResetValue => {
                self.snapshot.config = None;
                None
            }
            PluginWorkbenchAction::Validate => self
                .snapshot
                .selected_plugin_id
                .clone()
                .map(|plugin_id| PluginWorkbenchEffect::InspectPlugin { plugin_id }),
            PluginWorkbenchAction::ToggleDiff => {
                self.snapshot.show_diff = !self.snapshot.show_diff;
                None
            }
        }
    }
}

impl PluginDetailTab {
    pub const ALL: [Self; 7] = [
        Self::Config,
        Self::Tools,
        Self::Hooks,
        Self::Commands,
        Self::Capabilities,
        Self::Logs,
        Self::Diagnostics,
    ];

    /// Returns the localized display label for this plugin detail tab.
    pub fn label(self, i18n: &I18n) -> String {
        match self {
            Self::Config => i18n.text("plugin-workbench-tab-config"),
            Self::Tools => i18n.text("plugin-workbench-tab-tools"),
            Self::Hooks => i18n.text("plugin-workbench-tab-hooks"),
            Self::Commands => i18n.text("plugin-workbench-tab-commands"),
            Self::Capabilities => i18n.text("plugin-workbench-tab-capabilities"),
            Self::Logs => i18n.text("plugin-workbench-tab-logs"),
            Self::Diagnostics => i18n.text("plugin-workbench-tab-diagnostics"),
        }
    }

    fn move_by(self, delta: isize) -> Self {
        let index = Self::ALL
            .iter()
            .position(|tab| *tab == self)
            .unwrap_or_default();
        let next = (index as isize + delta).rem_euclid(Self::ALL.len() as isize) as usize;
        Self::ALL[next]
    }

    /// Parses a `PluginDetailTab` from a case-insensitive tab identifier string.
    pub fn from_id(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "config" => Some(Self::Config),
            "tools" => Some(Self::Tools),
            "hooks" => Some(Self::Hooks),
            "commands" => Some(Self::Commands),
            "capabilities" => Some(Self::Capabilities),
            "logs" => Some(Self::Logs),
            "diagnostics" => Some(Self::Diagnostics),
            _ => None,
        }
    }
}

/// The authoritative display navigation state for a plugin workbench.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PluginWorkbenchNavigation {
    pub mode: PluginWorkbenchMode,
    pub detail_tab: PluginDetailTab,
}

impl Default for PluginWorkbenchNavigation {
    fn default() -> Self {
        Self::new()
    }
}

impl PluginWorkbenchNavigation {
    /// Creates default navigation state positioned on the list view and config tab.
    pub const fn new() -> Self {
        Self {
            mode: PluginWorkbenchMode::List,
            detail_tab: PluginDetailTab::Config,
        }
    }

    /// Switches navigation mode back to `PluginWorkbenchMode::List`.
    pub fn return_to_list(&mut self) {
        self.mode = PluginWorkbenchMode::List;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Navigation effect of the plugin workbench.
pub enum PluginWorkbenchNavigationEffect {
    KeepOpen,
    Close,
    OpenSelected,
    ScrollDetail(isize),
}

/// Reduces list/detail navigation into display state and semantic host effects.
///
/// A Config-tab key is intentionally not interpreted here: its focused editor
/// and schema-aware interactions are owned by the application's configuration
/// feature. The caller should pass `true` for that case and delegate it.
pub fn handle_key(
    navigation: &mut PluginWorkbenchNavigation,
    key: KeyEvent,
    config_tab_active: bool,
) -> PluginWorkbenchNavigationEffect {
    match navigation.mode {
        PluginWorkbenchMode::List => match resolve(KeyContext::PluginList, key) {
            Some(KeyAction::Close) => PluginWorkbenchNavigationEffect::Close,
            Some(KeyAction::Open) => {
                navigation.mode = PluginWorkbenchMode::Detail;
                navigation.detail_tab = PluginDetailTab::Config;
                PluginWorkbenchNavigationEffect::OpenSelected
            }
            _ => PluginWorkbenchNavigationEffect::KeepOpen,
        },
        PluginWorkbenchMode::Detail if config_tab_active => {
            PluginWorkbenchNavigationEffect::KeepOpen
        }
        PluginWorkbenchMode::Detail => match resolve(KeyContext::PluginDetail, key) {
            Some(KeyAction::Back) => {
                navigation.return_to_list();
                PluginWorkbenchNavigationEffect::KeepOpen
            }
            Some(KeyAction::NextTab) => {
                navigation.detail_tab = navigation.detail_tab.move_by(1);
                PluginWorkbenchNavigationEffect::KeepOpen
            }
            Some(KeyAction::PreviousTab) => {
                navigation.detail_tab = navigation.detail_tab.move_by(-1);
                PluginWorkbenchNavigationEffect::KeepOpen
            }
            Some(KeyAction::MoveUp) => PluginWorkbenchNavigationEffect::ScrollDetail(-1),
            Some(KeyAction::MoveDown) => PluginWorkbenchNavigationEffect::ScrollDetail(1),
            _ => PluginWorkbenchNavigationEffect::KeepOpen,
        },
    }
}
