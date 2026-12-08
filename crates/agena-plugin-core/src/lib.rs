//! Core session, workflow, agent, team, bot, settings, notifications,
//! commands, planning, interaction, companion, report, provider-catalog, and
//! inline-UI bundled plugins for Agena.
//!
//! ## Architecture and Responsibilities
//!
//! Each public module implements a first-party in-process `Plugin` compiled
//! into Agena's core runtime and registered through `agena-bundled-plugins`.
//! These plugins act as thin, schema-validated tool and command adapters over
//! host callbacks and runtime services; durable state, supervision, and
//! delivery remain owned by the runtime:
//!
//! - `session` — inspect, search, and manage the active session and executables (`agena.session`).
//! - `settings` — inspect and edit layered global/workspace `agena.json` settings (`agena.settings`).
//! - `commands` — built-in slash commands shared across Agena clients (`agena.commands`).
//! - `interaction` — interactive user prompts and user-facing notifications (`agena.interaction`).
//! - `planning` and `workflow` — structured plan orchestration, checkpoints, and autorun hooks (`agena.plan`).
//! - `notifications` — canonical attention notifications and terminal activity display (`agena.notifications`).
//! - `agent` and `team` — sub-agent delegation and multi-agent team task-board coordination (`agena.agent`, `agena.team`).
//! - `bot` and `companion` — named Bot profiles, project bindings, and companion memory/reminder policy (`agena.bot`, `agena.companion`).
//! - `provider` — unified provider-wide model catalog discovery (`agena.provider`).
//! - `report` — structured review, security, and verification findings (`agena.report`).
//! - `inline_ui` — versioned inline generative UI guides and reply publication (`agena.inline_ui`).

pub mod agent;
mod blocking;
pub mod bot;
pub mod commands;
pub mod companion;
pub mod inline_ui;
pub mod interaction;
pub mod notifications;
pub mod planning;
pub mod provider;
mod reply;
pub mod report;
pub mod session;
pub mod settings;
pub mod team;
pub mod workflow;
