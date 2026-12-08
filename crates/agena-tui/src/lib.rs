//! # agena-tui
//!
//! Terminal presentation primitives, terminal capability/lifecycle control,
//! and domain-level TUI overlays for Agena.
//!
//! ## Architecture Position
//!
//! Built directly on [`agena_tui_components`](../agena_tui_components/index.html)
//! and `agena-domain`, this crate is the core presentation layer shared by
//! specialized TUI crates ([`agena_tui_transcript`](../agena_tui_transcript/index.html),
//! [`agena_tui_session`](../agena_tui_session/index.html),
//! [`agena_tui_plugin_workbench`](../agena_tui_plugin_workbench/index.html)) and
//! assembled by [`agena_tui_app`](../agena_tui_app/index.html). It deliberately
//! contains no CLI parser, runtime client transport
//! ([`agena_client`](../agena_client/index.html)), database connection, or
//! concrete provider implementation.
//!
//! ## Module Index
//!
//! - **Composer & input**: `composer`, `input`, `file_attach`, `file_mentions`,
//!   `path_browser`, `command_palette`, `slash_commands`, `prompt_history`.
//! - **Transcript, timeline & status**: `timeline`, `plan_viewer`,
//!   `session_status`, `performance`, `markdown`, `link`.
//! - **Permissions, choices & models**: `permission_prompt`, `choice`,
//!   `selection_picker`, `user_input`, `model_catalog`, `model_chooser`.
//! - **Terminal stack**: `terminal`, `terminal_capabilities`, `terminal_color`,
//!   `terminal_graphics`, `terminal_input`, `terminal_lifecycle`,
//!   `terminal_overrides`, `terminal_protocol`, `terminal_transaction`.
//! - **Chrome & configuration**: `status_line`, `help`, `keymap`, `usage`,
//!   `i18n`, `main_focus`, `presentation_config`.
//!
//! ## Related Crates
//!
//! - [agena_docs](../agena_docs/index.html) — Workspace architecture and documentation index.
//! - [agena_tui_components](../agena_tui_components/index.html) — Application-agnostic ratatui widgets and themes.
//! - [agena_tui_transcript](../agena_tui_transcript/index.html) — Transcript rendering, markdown/math layout, and navigation.
//! - [agena_tui_session](../agena_tui_session/index.html) — Session hub, list, lineage, and search views.
//! - [agena_tui_plugin_workbench](../agena_tui_plugin_workbench/index.html) — Plugin workbench presentation and config editing.
//! - [agena_tui_app](../agena_tui_app/index.html) — Top-level TUI application shell and event loop.
//! - [agena_client](../agena_client/index.html) — Runtime client transport and RPC bindings.

/// Generic choice picker presentation and action reducer.
pub mod choice;
/// Command palette overlay items, presentation, and reducer.
pub mod command_palette;
/// Composer attachment/item selection state.
pub mod composer;
/// File attachment picker presentation and key handling.
pub mod file_attach;
/// Inline `@` file-mention suggestion picker state.
pub mod file_mentions;
/// Keyboard shortcut and help dialog content builders.
pub mod help;
/// Fluent-based internationalization loader and message lookup.
pub mod i18n;
/// Composer key chord definitions and keybinding matcher.
pub mod input;
/// Context-aware TUI keymap resolution.
pub mod keymap;
/// Display URL shortening helpers for terminal hyperlinks.
pub mod link;
/// Primary workspace pane focus tracking.
pub mod main_focus;
/// Lightweight markdown-to-ratatui text rendering.
pub mod markdown;
/// Paginated model catalog browser presentation and key handling.
pub mod model_catalog;
/// Session model chooser overlay items and presentation.
pub mod model_chooser;
/// Interactive filesystem path browser picker.
pub mod path_browser;
/// Token throughput and performance formatting helpers.
pub mod performance;
/// Interactive permission approval prompt state and key handling.
pub mod permission_prompt;
/// Scrollable plan document viewer presentation and rendering.
pub mod plan_viewer;
/// User-facing TUI presentation and color scheme configuration.
pub mod presentation_config;
/// Prompt history search picker state.
pub mod prompt_history;
/// Reusable selection picker overlay items and reducer.
pub mod selection_picker;
/// Session token usage status formatting.
pub mod session_status;
/// Slash-command suggestion picker state and key handling.
pub mod slash_commands;
/// Bottom status line layout and formatting.
pub mod status_line;
/// Terminal family detection, environment parsing, and transport hops.
pub mod terminal;
/// Terminal capability evidence, probing status, and readiness.
pub mod terminal_capabilities;
/// Terminal background color detection and OSC query transactions.
pub mod terminal_color;
/// Inline terminal graphics transport policy selection.
pub mod terminal_graphics;
/// Async terminal event reader and legacy paste input normalizer.
pub mod terminal_input;
/// Raw mode, alternate screen, mouse capture, and suspend/restore lifecycle.
pub mod terminal_lifecycle;
/// Environment variable overrides for terminal capability flags.
pub mod terminal_overrides;
/// Synchronized terminal protocol query frame broker.
pub mod terminal_protocol;
/// State machine for tracking in-flight terminal protocol queries.
pub mod terminal_transaction;
/// Session timeline jump picker presentation.
pub mod timeline;
/// Token and cost usage dashboard data, sorting, and rendering.
pub mod usage;
/// Multi-question user-input and plan-review dialog presentation.
pub mod user_input;

pub use agena_tui_components::text::sanitize_terminal_text as sanitize_picker_text;
