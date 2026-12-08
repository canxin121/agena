//! # agena-tui-components
//!
//! Reusable, application-agnostic terminal UI widgets, layouts, state
//! primitives, and themes for Agena.
//!
//! ## Architecture Position
//!
//! This crate forms the lowest-level UI foundation of the Agena TUI stack,
//! depending only on `ratatui`, `crossterm`, and Unicode/wrapping utilities.
//! Higher-level crates—[`agena_tui`](../agena_tui/index.html),
//! [`agena_tui_transcript`](../agena_tui_transcript/index.html),
//! [`agena_tui_session`](../agena_tui_session/index.html),
//! [`agena_tui_plugin_workbench`](../agena_tui_plugin_workbench/index.html),
//! and [`agena_tui_app`](../agena_tui_app/index.html)—compose these widgets,
//! dialogs, editors, pickers, and color palettes without coupling UI building
//! blocks to domain or client transport types in [`agena_client`](../agena_client/index.html).
//!
//! ## Module Index
//!
//! - **Dialogs & overlays**: `confirm_dialog`, `confirm_state`,
//!   `decision_dialog`, `detail_dialog`, `editor_dialog`,
//!   `editor_preview_dialog`, `help_dialog`, `input_dialog`, `input_state`,
//!   `question_flow_dialog`, `stacked_dialog`, `text_dialog`.
//! - **Editors & pickers**: `editor`, `editor_panel`, `editor_state`,
//!   `search_picker`, `question_flow`.
//! - **Workbenches & dashboards**: `dashboard`, `dashboard_selection`,
//!   `list_workbench_state`, `workbench`, `workbench_frame`.
//! - **Lists, selection & scrolling**: `panels`, `scroll_state`,
//!   `sectioned_list`, `selectable_list`, `selection`.
//! - **Layout, surfaces, input & theming**: `frame`, `keymap`, `layout`,
//!   `pointer`, `shortcut_bar`, `surface`, `text`, `detail_text`, `theme`,
//!   `titles`.
//!
//! ## Related Crates
//!
//! - [agena_docs](../agena_docs/index.html) — Workspace architecture and documentation index.
//! - [agena_tui](../agena_tui/index.html) — Core terminal presentation primitives, terminal stack, and domain overlays.
//! - [agena_tui_transcript](../agena_tui_transcript/index.html) — Transcript rendering, markdown/math layout, and navigation.
//! - [agena_tui_session](../agena_tui_session/index.html) — Session hub, list, lineage, and search views.
//! - [agena_tui_plugin_workbench](../agena_tui_plugin_workbench/index.html) — Plugin workbench presentation and config editing.
//! - [agena_tui_app](../agena_tui_app/index.html) — Top-level TUI application shell and event loop.
//! - [agena_client](../agena_client/index.html) — Runtime client transport and RPC bindings.

/// Confirmation modal dialog layout and renderer.
pub mod confirm_dialog;
/// State container for confirmation dialogs.
pub mod confirm_state;
/// Multi-pane dashboard workbench layout and renderer.
pub mod dashboard;
/// Three-pane focus and selection state for dashboards.
pub mod dashboard_selection;
/// Decision modal dialog specification and renderer.
pub mod decision_dialog;
/// Key-value detail text modal dialog renderer.
pub mod detail_dialog;
/// Structured label-value detail text builders.
pub mod detail_text;
/// Single-line and multiline terminal text editor with atomic elements.
pub mod editor;
/// Modal editor and line-input dialog renderers.
pub mod editor_dialog;
/// Embedded bordered editor panel widget renderer.
pub mod editor_panel;
/// Editor dialog paired with a live preview or help pane.
pub mod editor_preview_dialog;
/// State and key driver for modal editor dialogs.
pub mod editor_state;
/// Framed surface container rendering helper.
pub mod frame;
/// Keyboard shortcut help modal dialog renderer.
pub mod help_dialog;
/// Single-line modal text input dialog renderer.
pub mod input_dialog;
/// State and key driver for single-line input dialogs.
pub mod input_state;
/// Generic list navigation and input dialog key classifiers.
pub mod keymap;
/// Responsive modal sizing, detail splitting, and text height calculations.
pub mod layout;
/// State wrapper pairing a selectable list with an optional editor.
pub mod list_workbench_state;
/// Reusable list panels, text panels, two-line items, and dividers.
pub mod panels;
/// Multi-question and review screen cursor state machine.
pub mod question_flow;
/// Modal dialog renderer for multi-question flows.
pub mod question_flow_dialog;
/// Vertical scroll offset state and navigation key handlers.
pub mod scroll_state;
/// Generic fuzzy/filtered search picker state and dialog renderer.
pub mod search_picker;
/// Two-level navigation-and-items sectioned list state.
pub mod sectioned_list;
/// Single-level selectable list state and navigation helpers.
pub mod selectable_list;
/// Selection cursor and bounded index arithmetic helpers.
pub mod selection;
/// Inline keyboard shortcut hint bar builder.
pub mod shortcut_bar;
/// Stacked vertical section modal dialog renderer.
pub mod stacked_dialog;
/// Header-body-footer and composer surface layouts and renderers.
pub mod surface;
/// Display-width measurement, truncation, wrapping, and terminal text sanitization.
pub mod text;
/// Scrollable styled line-text modal dialog renderer.
pub mod text_dialog;
/// Adaptive light/dark color palettes, styles, and color parsing.
pub mod theme;
/// Responsive title-with-summary formatting helpers.
pub mod titles;
/// List and sectioned workbench dialog specifications and renderers.
pub mod workbench;
/// Outer workbench frame chrome specification and renderer.
pub mod workbench_frame;

pub use confirm_dialog::{confirm_dialog_area, render_confirm_dialog};
pub use confirm_state::ConfirmDialogState;
pub use dashboard::{
    DashboardDetailOverlaySpec, DashboardLeadPanelSpec, DashboardListPanelHeight,
    DashboardListPanelState, DashboardSplitPanelsSpec, DashboardTextPanelHeight,
    DashboardTextSection, DashboardWorkbenchOverlaySpec, DashboardWorkbenchSpec,
    render_dashboard_workbench, render_dashboard_workbench_dialog,
};
pub use dashboard_selection::DashboardSelectionState;
pub use decision_dialog::{DecisionDialogSpec, render_decision_dialog};
pub use detail_dialog::{DetailTextDialogSpec, render_detail_text_dialog};
pub use detail_text::{
    DetailDocument, DetailTextLine, DetailTextSpec, build_detail_document, build_detail_text,
    build_detail_text_plain, detail_row_display_text,
};
pub use editor::{Editor, EditorView, sanitize_editor_text};
pub use editor_dialog::{
    EditorDialogSpec, render_editor_dialog, render_overlay_line_input_dialog,
    render_overlay_masked_line_input_dialog, render_workbench_editor_dialog,
};
pub use editor_panel::{
    EditorPanelRenderResult, EditorPanelSpec, render_editor_panel, render_wrapped_editor_panel,
};
pub use editor_preview_dialog::{
    EditorPreviewDialogSpec, EditorPreviewHelpSpec, render_editor_preview_dialog,
};
pub use editor_state::{EditorDialogKeyResult, EditorDialogState, drive_editor_dialog_key};
pub use frame::{FramedSurface, FramedSurfaceSpec, render_framed_surface};
pub use help_dialog::{HelpDialogEntry, HelpDialogSection, HelpDialogState, render_help_dialog};
pub use input_state::{InputDialogKeyResult, InputDialogState, drive_input_dialog_key};
pub use keymap::{
    InputDialogAction, NavigationAction, input_dialog_action, navigation_action,
    search_navigation_action, structural_navigation_action,
};
pub use layout::{
    SurfaceMode, VerticalSectionSize, adaptive_detail_split, adaptive_modal_height,
    adaptive_modal_width, bordered_paragraph_height, editor_input_panel_height,
    estimated_horizontal_panel_widths, framed_overlay_height, framed_sections_target_height,
    inset_rect, list_panel_height, optional_overlay_text_height, overlay_text_height,
    preferred_overlay_rect, should_stack_detail_layout, split_vertical_sections,
    top_aligned_panel_rect, top_aligned_vertical_areas, vertical_sections_base_height,
    wrapped_text_height,
};
pub use list_workbench_state::ListWorkbenchState;
pub use panels::{
    BoundedListPanelHeight, ListPanelHeightResolver, ListPanelSpec, ListPanelState,
    MeasuredListPanelHeight, TextPanelSpec, TwoLineListItemSpec, build_accented_two_line_list_item,
    build_detail_two_line_list_item, build_horizontal_divider, build_two_line_list_item,
    build_vertical_divider, panel_highlight_style, render_list_panel, render_list_panel_state,
    render_list_panel_with_offset, render_text_panel,
};
pub use question_flow::{QuestionFlowScreen, QuestionFlowState};
pub use question_flow_dialog::{
    QuestionFlowCustomInputSpec, QuestionFlowDialogMode, QuestionFlowDialogSpec,
    render_question_flow_dialog, render_question_flow_dialog_scrollable,
};
pub use scroll_state::ScrollState;
pub use search_picker::{
    SearchPicker, SearchPickerClearAction, SearchPickerConfig, SearchPickerCustomValue,
    SearchPickerDialogSpec, SearchPickerFocus, SearchPickerInput, SearchPickerInputMode,
    SearchPickerInputResult, SearchPickerItem, SearchPickerNoCustom, SearchPickerPhase,
    SearchPickerPreviewMode, SearchPickerSearchMode, SearchPickerSelection,
    SearchPickerSelectionMode, SearchPickerText, SearchPickerViewState,
    render_search_picker_dialog, render_search_picker_dialog_with_preview,
    search_picker_dialog_area,
};
pub use sectioned_list::{SectionedListFocus, SectionedListSection, SectionedListState};
pub use selectable_list::SelectableListState;
pub use selection::{
    SelectionCursor, clamp_selected_index, move_selected_index, move_selected_index_end,
    move_selected_index_home, move_selected_index_page,
};
pub use shortcut_bar::{ShortcutHint, build_shortcut_bar, build_shortcut_line};
pub use stacked_dialog::{
    ChoicePanelSection, EditorSection, ListPanelSection, ParagraphSection,
    StackedDialogRenderResult, StackedDialogScrollMetrics, StackedDialogSection,
    StackedDialogSectionHeight, StackedDialogSpec, TextPanelSection, render_stacked_dialog,
    render_stacked_dialog_scrollable, stacked_dialog_scroll_metrics,
};
pub use surface::{
    ComposerEditorSurfaceSpec, ComposerStatusPlacement, ComposerSurfaceLayout,
    HeaderBodyFooterLayout, HeaderBodyFooterTextSurfaceSpec, composer_corner_placement_left,
    composer_corner_placement_left_reserving, composer_corner_placement_right,
    composer_status_placement, composer_status_placement_left, composer_status_placement_reserving,
    layout_composer_surface, layout_header_body_footer_surface, pane_header_height,
    render_composer_editor_surface, render_header_body_footer_text_surface,
};
pub use text::{
    HeaderRowSpec, WrappedTextSpec, bordered_text_height, build_wrapped_text_lines,
    format_fixed_columns, format_key_value_segment, join_inline_segments, line_plain_text,
    render_header_row, render_wrapped_text, text_plain_text, trim_empty_line_edges,
    truncate_display_text, truncate_display_text_middle, truncate_display_text_with_suffix,
    wrapped_lines_height, wrapped_text_height_for_text,
};
pub use text_dialog::{LineTextDialogSpec, TextDialogLine, render_line_text_dialog};
pub use theme::{ColorScheme, TerminalRgb, ThemeOverrides, ThemePalette, status_chip_style};
pub use titles::title_with_summary;
pub use workbench::{
    ListWorkbenchDialogSpec, ListWorkbenchPanelState, SectionedWorkbenchDialogSpec,
    WorkbenchOverlayDialogSpec, WorkbenchOverlaySource, WorkbenchTextSection,
    render_list_workbench_dialog, render_sectioned_workbench_dialog,
};
pub use workbench_frame::{
    WorkbenchFrame, WorkbenchFrameSpec, render_workbench_frame, workbench_navigation_width,
};

/// Mouse hit-test target registration and pointer action dispatch.
pub mod pointer;

pub use shortcut_bar::render_shortcut_footer;
