//! # Agena Architecture & Developer Documentation Portal
//!
//! Welcome to the unified `cargo doc` portal for **Agena** — a Rust workspace
//! providing a long-lived HTTP/SSE server, a Ratatui terminal client, a Vue 3
//! Web client, an extensible plugin runtime, and MCP / ACP integrations.
//!
//! This crate has **zero runtime dependencies** and serves as the landing page
//! for workspace API documentation and repository guides (see [`guides`]).
//!
//! ---
//!
//! ## 7-Layer Architecture & Request Flow
//!
//! Agena is structured into seven strict dependency layers. Upper layers
//! depend only on contracts and services exposed by lower layers:
//!
//! ```text
//!  ┌─────────────────────────────────────────────────────────────────────┐
//!  │ 1. Entrypoints (CLI / Web / TUI)                                    │
//!  │    agena-cli · agena-web · agena-tui*                               │
//!  └───────────────────────────────┬─────────────────────────────────────┘
//!                                  │ HTTP / WS / SSE / CLI dispatch
//!                                  ▼
//!  ┌─────────────────────────────────────────────────────────────────────┐
//!  │ 2. API & Client (Transports)                                        │
//!  │    agena-api · agena-api-server · agena-client · agena-session-api  │
//!  │    agena-mcp-server · agena-mcp-client · agena-git-http             │
//!  │    agena-marketplace-server                                         │
//!  └───────────────────────────────┬─────────────────────────────────────┘
//!                                  │ Typed Query / Command operations
//!                                  ▼
//!  ┌─────────────────────────────────────────────────────────────────────┐
//!  │ 3. Application (Product Use Cases)                                  │
//!  │    agena-application · agena-assistant · agena-scheduler            │
//!  │    agena-rollout · agena-skills · agena-lsp                         │
//!  └───────────────────────────────┬─────────────────────────────────────┘
//!                                  │ Session / Provider / Tool / Plugin orchestration
//!                                  ▼
//!  ┌─────────────────────────────────────────────────────────────────────┐
//!  │ 4. Runtime Core (Session / ACP / Tools / Provider / Plugins)        │
//!  │    agena-runtime* · agena-provider* · agena-tool*                   │
//!  │    agena-prompt-layers · agena-build-fingerprint                    │
//!  └───────────────────────────────┬─────────────────────────────────────┘
//!                                  │ Host dispatch (in-process / cdylib / stdio / HTTP)
//!                                  ▼
//!  ┌─────────────────────────────────────────────────────────────────────┐
//!  │ 5. Plugin SDK, Host, Macros & Bundled Plugins                       │
//!  │    agena-plugin-sdk · agena-plugin-contracts · agena-plugin-host    │
//!  │    agena-macros · agena-macro-core · agena-bundled-plugins          │
//!  │    agena-plugin-{support,core,workspace,browser,web,providers,...}  │
//!  └───────────────────────────────┬─────────────────────────────────────┘
//!                                  │ Repository traits & encrypted secrets
//!                                  ▼
//!  ┌─────────────────────────────────────────────────────────────────────┐
//!  │ 6. Storage & SQLite                                                 │
//!  │    agena-storage · agena-storage-sqlite · agena-storage-layout      │
//!  │    agena-secret-store · agena-memory-index                          │
//!  └───────────────────────────────┬─────────────────────────────────────┘
//!                                  │ Pure values, errors, policies & primitives
//!                                  ▼
//!  ┌─────────────────────────────────────────────────────────────────────┐
//!  │ 7. Domain, Failure & Primitives                                     │
//!  │    agena-domain · agena-failure · agena-permission                  │
//!  │    agena-notification · agena-process · agena-async                 │
//!  │    agena-stdio-codec · agena-testkit                                │
//!  └─────────────────────────────────────────────────────────────────────┘
//! ```
//!
//! ### Typical Request Lifecycle
//!
//! 1. **Entrypoint**: A user invokes the CLI (`agena exec`), TUI (`agena tui`),
//!    Web UI, or an external MCP/ACP client.
//! 2. **Transport (`API & Client`)**: Clients communicate with the long-lived
//!    server via `agena-client` and `agena-api` contracts; `agena-api-server`
//!    routes HTTP/WS/SSE/ACP endpoints and validates payloads.
//! 3. **Application**: `agena-application` translates transport requests into
//!    product use cases, coordinating `agena-assistant`, `agena-scheduler`,
//!    `agena-skills`, and `agena-lsp`.
//! 4. **Runtime Core**: `agena-runtime-session` loads session history, composes
//!    layered prompts (`agena-prompt-layers`), resolves settings
//!    (`agena-runtime-config`), streams model responses via
//!    `agena-runtime-provider`, and executes scoped tools via
//!    `agena-runtime-tools` and `agena-runtime-plugins`.
//! 5. **Plugin Execution**: Built-in and third-party plugins run through
//!    `agena-plugin-host` and `agena-plugin-sdk`, governed by
//!    `agena-permission` policies and sandbox checks.
//! 6. **Persistence**: State changes, transcripts, settings, and secrets commit
//!    through `agena-storage` / `agena-storage-sqlite` and `agena-secret-store`.
//! 7. **Domain & Failure**: Shared domain models (`agena-domain`) and
//!    audience-aware failure semantics (`agena-failure`) keep wire errors,
//!    model feedback, and UI status consistent across all layers.
//!
//! ---
//!
//! ## Layered Crate Navigation
//!
//! Every library crate in `crates/` is indexed below by architectural layer.
//!
//! ### Layer 1: Entrypoints (CLI / Web / TUI)
//!
//! | Crate | Responsibility |
//! | --- | --- |
//! | [`agena_cli`](../agena_cli/index.html) | Command-line argument schema, command dispatch, and output formatting |
//! | [`agena_web`](../agena_web/index.html) | Web frontend static asset serving and HTTP web surface |
//! | [`agena_tui`](../agena_tui/index.html) | Terminal UI application library entrypoint |
//! | [`agena_tui_app`](../agena_tui_app/index.html) | Concrete terminal UI application and state machine |
//! | [`agena_tui_components`](../agena_tui_components/index.html) | Reusable Ratatui UI widgets and layout components |
//! | [`agena_tui_media`](../agena_tui_media/index.html) | Media, image, SVG, and mathematical rendering for TUI |
//! | [`agena_tui_platform`](../agena_tui_platform/index.html) | Terminal and host-platform integration (OSC, clipboard, PTY) |
//! | [`agena_tui_transcript`](../agena_tui_transcript/index.html) | Transport-neutral transcript presentation and interaction state |
//! | [`agena_tui_session`](../agena_tui_session/index.html) | Session presentation state and runtime-neutral session controller |
//! | [`agena_tui_settings`](../agena_tui_settings/index.html) | Settings presentation state and app adapter effect protocol |
//! | [`agena_tui_permission_studio`](../agena_tui_permission_studio/index.html) | Permission workbench presentation state and effect protocol |
//! | [`agena_tui_plugin_workbench`](../agena_tui_plugin_workbench/index.html) | Plugin workbench presentation state and interaction protocol |
//! | [`agena_tui_provider_studio`](../agena_tui_provider_studio/index.html) | Provider configuration presentation model and effect protocol |
//!
//! ### Layer 2: API & Client
//!
//! | Crate | Responsibility |
//! | --- | --- |
//! | [`agena_api`](../agena_api/index.html) | Shared HTTP/JSON Query & Command API types and wire contracts |
//! | [`agena_api_server`](../agena_api_server/index.html) | HTTP/WS/SSE API server composition and route handlers (including ACP routes) |
//! | [`agena_client`](../agena_client/index.html) | HTTP/SSE client for CLI, TUI, and external consumers |
//! | [`agena_session_api`](../agena_session_api/index.html) | Session operation contract shared by every Agena transport |
//! | [`agena_mcp_server`](../agena_mcp_server/index.html) | MCP server exposing Agena runtime tools over HTTP and OAuth |
//! | [`agena_mcp_client`](../agena_mcp_client/index.html) | MCP client for connecting to external MCP tool servers |
//! | [`agena_git_http`](../agena_git_http/index.html) | Git HTTP vertical slice for repository workflows and file recovery |
//! | [`agena_marketplace_server`](../agena_marketplace_server/index.html) | Plugin marketplace server endpoints and catalog serving |
//!
//! ### Layer 3: Application
//!
//! | Crate | Responsibility |
//! | --- | --- |
//! | [`agena_application`](../agena_application/index.html) | Product use cases and application-facing runtime handle |
//! | [`agena_assistant`](../agena_assistant/index.html) | Assistant preferences, reminders, channel access, and native session contracts |
//! | [`agena_scheduler`](../agena_scheduler/index.html) | Cron and scheduled job orchestration |
//! | [`agena_rollout`](../agena_rollout/index.html) | Feature rollout and staged capability control |
//! | [`agena_skills`](../agena_skills/index.html) | Agent Skills documents, discovery, and package management |
//! | [`agena_lsp`](../agena_lsp/index.html) | Language Server Protocol (LSP) client integration |
//!
//! ### Layer 4: Runtime Core (Session / ACP / Tools / Provider / Plugins)
//!
//! | Crate | Responsibility |
//! | --- | --- |
//! | [`agena_runtime`](../agena_runtime/index.html) | Runtime primitives and concrete application composition |
//! | [`agena_runtime_contracts`](../agena_runtime_contracts/index.html) | Neutral contracts and shared identity/prompt rules across runtime crates |
//! | [`agena_runtime_config`](../agena_runtime_config/index.html) | Runtime configuration loading, layered inheritance, and ACP settings resolution |
//! | [`agena_runtime_session`](../agena_runtime_session/index.html) | Session model, history, prompt assembly, and execution loop |
//! | [`agena_runtime_session_core`](../agena_runtime_session_core/index.html) | Neutral session values and runtime state primitives |
//! | [`agena_runtime_tools`](../agena_runtime_tools/index.html) | Builtin tools, scoped executor, and tool invocation runtime |
//! | [`agena_runtime_provider`](../agena_runtime_provider/index.html) | Concrete provider adapters and provider registry |
//! | [`agena_runtime_provider_adapters`](../agena_runtime_provider_adapters/index.html) | Vendor-specific runtime provider protocol adapters |
//! | [`agena_runtime_plugins`](../agena_runtime_plugins/index.html) | Plugin runtime manager, lifecycle, and host dispatch |
//! | [`agena_runtime_notifications`](../agena_runtime_notifications/index.html) | Runtime aggregator and in-memory store for unified notifications |
//! | [`agena_prompt_layers`](../agena_prompt_layers/index.html) | Composable additional system-prompt fragments with scope layers |
//! | [`agena_provider`](../agena_provider/index.html) | Provider ports and provider-facing contracts |
//! | [`agena_provider_bedrock_auth`](../agena_provider_bedrock_auth/index.html) | AWS credential-chain leaf adapter for Amazon Bedrock |
//! | [`agena_provider_bedrock_signing`](../agena_provider_bedrock_signing/index.html) | AWS SigV4 signing leaf adapter for Amazon Bedrock |
//! | [`agena_provider_bedrock_streaming`](../agena_provider_bedrock_streaming/index.html) | AWS Smithy event-stream decoder leaf for Amazon Bedrock |
//! | [`agena_provider_google_auth`](../agena_provider_google_auth/index.html) | Google ADC provider SDK leaf adapter |
//! | [`agena_tool`](../agena_tool/index.html) | Provider-independent tool invocation and permission contracts |
//! | [`agena_tool_api`](../agena_tool_api/index.html) | Runtime-owned model Tool API protocol, independent of plugin registration |
//! | [`agena_build_fingerprint`](../agena_build_fingerprint/index.html) | Compiled-in source fingerprint for Agena's tool runtime |
//!
//! ### Layer 5: Plugin SDK, Host, Macros & Bundled Plugins
//!
//! | Crate | Responsibility |
//! | --- | --- |
//! | [`agena_plugin_sdk`](../agena_plugin_sdk/index.html) | Write plugins as async traits; ship as in-process / cdylib / stdio / HTTP |
//! | [`agena_plugin_contracts`](../agena_plugin_contracts/index.html) | Dependency-safe, host-neutral contracts for plugin settings and operations |
//! | [`agena_plugin_host`](../agena_plugin_host/index.html) | Out-of-process and dynamic library plugin host runtime |
//! | [`agena_plugin_marketplace`](../agena_plugin_marketplace/index.html) | Plugin marketplace client, discovery, and installation |
//! | [`agena_plugin_support`](../agena_plugin_support/index.html) | Shared foundation helpers, policies, icons, and localization tables |
//! | [`agena_macros`](../agena_macros/index.html) | Procedural macros (`#[tool]`, plugin attributes and derives) |
//! | [`agena_macro_core`](../agena_macro_core/index.html) | Shared parsing, validation, metadata, and code generation for macros |
//! | [`agena_bundled_plugins`](../agena_bundled_plugins/index.html) | Bundled plugin registry facade, capability manifest, and generated tool docs |
//! | [`agena_plugin_core`](../agena_plugin_core/index.html) | Bundled session, workflow, agent, team, bot, UI, settings, and notification plugins |
//! | [`agena_plugin_workspace`](../agena_plugin_workspace/index.html) | Bundled memory, filesystem, shell, skills, LSP, cron, and desktop plugins |
//! | [`agena_plugin_browser`](../agena_plugin_browser/index.html) | Managed Chrome runtime and interactive browser plugin |
//! | [`agena_plugin_web`](../agena_plugin_web/index.html) | Bundled web fetch, crawl, and search plugin |
//! | [`agena_plugin_providers`](../agena_plugin_providers/index.html) | Bundled OpenAI, Claude, and Gemini vendor tool plugins |
//! | [`agena_plugin_channels`](../agena_plugin_channels/index.html) | Bundled Telegram, Slack, Feishu, Discord, and WhatsApp channel plugins |
//! | [`agena_plugin_mcp`](../agena_plugin_mcp/index.html) | Bundled MCP integration plugin |
//!
//! ### Layer 6: Storage & SQLite
//!
//! | Crate | Responsibility |
//! | --- | --- |
//! | [`agena_storage`](../agena_storage/index.html) | Storage traits and repository ports |
//! | [`agena_storage_sqlite`](../agena_storage_sqlite/index.html) | Concrete SQLite storage implementation and schema migrations |
//! | [`agena_storage_layout`](../agena_storage_layout/index.html) | Instance data-root directory layout and path conventions |
//! | [`agena_secret_store`](../agena_secret_store/index.html) | Encrypted secret storage for provider credentials and keys |
//! | [`agena_memory_index`](../agena_memory_index/index.html) | Rebuildable full-text cache for Agena memory retrieval |
//!
//! ### Layer 7: Domain, Failure & Primitives
//!
//! | Crate | Responsibility |
//! | --- | --- |
//! | [`agena_domain`](../agena_domain/index.html) | Stable, dependency-light domain values shared across Agena |
//! | [`agena_failure`](../agena_failure/index.html) | Audience-aware failure semantics shared across Agena |
//! | [`agena_permission`](../agena_permission/index.html) | Pure permission decision core: policy compilation, rule synthesis, layered auto approval |
//! | [`agena_notification`](../agena_notification/index.html) | Unified notification & display domain model, pure logic, and service port |
//! | [`agena_process`](../agena_process/index.html) | Cross-platform Tokio subprocess lifecycle policy |
//! | [`agena_async`](../agena_async/index.html) | Bounded blocking work at asynchronous service boundaries |
//! | [`agena_stdio_codec`](../agena_stdio_codec/index.html) | Bounded Content-Length framing codec for stdio protocols |
//! | [`agena_testkit`](../agena_testkit/index.html) | Real Agena system fixtures (`TestAgena`, `ModelDriver`, `FaultDriver`) for integration tests |
//!
//! ---
//!
//! ## Reading Paths by Role
//!
//! ### 1. New Contributors
//!
//! 1. Start with the [Development Guide](guides/development/index.html) for
//!    toolchain setup, build commands, and verification gates.
//! 2. Read [Session Execution](guides/session_execution/index.html) and
//!    [Settings Inheritance](guides/settings_inheritance/index.html) to
//!    understand the core runtime mental model.
//! 3. Explore [`agena_domain`](../agena_domain/index.html),
//!    [`agena_failure`](../agena_failure/index.html),
//!    [`agena_application`](../agena_application/index.html), and
//!    [`agena_runtime_session`](../agena_runtime_session/index.html).
//! 4. Review [`agena_testkit`](../agena_testkit/index.html) before writing
//!    end-to-end integration tests.
//!
//! ### 2. Plugin Developers
//!
//! 1. Read [`agena_plugin_sdk`](../agena_plugin_sdk/index.html),
//!    [`agena_plugin_contracts`](../agena_plugin_contracts/index.html), and
//!    [`agena_macros`](../agena_macros/index.html) for the trait and macro
//!    contracts.
//! 2. Study the plugin guides:
//!    - [Plugin Hooks](guides/plugin_hooks/index.html)
//!    - [Plugin Permissions](guides/plugin_permissions/index.html)
//!    - [Plugin Metadata](guides/plugin_metadata/index.html)
//!    - [Plugin Web Pages](guides/plugin_web_pages/index.html)
//! 3. Inspect [`agena_plugin_host`](../agena_plugin_host/index.html) and
//!    [`agena_bundled_plugins`](../agena_bundled_plugins/index.html) (including
//!    `tools_docs`) for reference implementations and host execution rules.
//!
//! ### 3. ACP External Agent Integrators
//!
//! 1. Review ACP configuration and settings resolution in
//!    [`agena_runtime_config`](../agena_runtime_config/index.html) and
//!    [Settings Inheritance](guides/settings_inheritance/index.html).
//! 2. Inspect ACP HTTP/streaming routes in
//!    [`agena_api_server`](../agena_api_server/index.html) and shared wire
//!    types in [`agena_api`](../agena_api/index.html) and
//!    [`agena_session_api`](../agena_session_api/index.html).
//! 3. Trace session delegation, stdio framing, and subprocess management in
//!    [`agena_runtime_session`](../agena_runtime_session/index.html),
//!    [`agena_stdio_codec`](../agena_stdio_codec/index.html), and
//!    [`agena_process`](../agena_process/index.html), plus
//!    [Agent Profiles](guides/agent_profiles/index.html) and
//!    [Agent Teams](guides/agent_teams/index.html).
//!
//! ### 4. API & Client Developers
//!
//! 1. Read the [API Operations Guide](guides/api_operations/index.html) and
//!    [Provider APIs](guides/provider_apis/index.html).
//! 2. Inspect [`agena_api`](../agena_api/index.html) for shared Query/Command
//!    DTOs and [`agena_session_api`](../agena_session_api/index.html) for
//!    transport-neutral session contracts.
//! 3. Follow [`agena_api_server`](../agena_api_server/index.html) for route
//!    handlers and [`agena_client`](../agena_client/index.html) for HTTP/SSE
//!    client usage (including `agena_mcp_server` for MCP HTTP/OAuth).
//!
//! ### 5. TUI Developers
//!
//! 1. Start at [`agena_tui`](../agena_tui/index.html) and
//!    [`agena_tui_app`](../agena_tui_app/index.html) for the top-level event
//!    loop and application state machine.
//! 2. Explore feature state crates:
//!    [`agena_tui_transcript`](../agena_tui_transcript/index.html),
//!    [`agena_tui_session`](../agena_tui_session/index.html),
//!    [`agena_tui_settings`](../agena_tui_settings/index.html),
//!    [`agena_tui_permission_studio`](../agena_tui_permission_studio/index.html),
//!    [`agena_tui_plugin_workbench`](../agena_tui_plugin_workbench/index.html),
//!    and [`agena_tui_provider_studio`](../agena_tui_provider_studio/index.html).
//! 3. Check [`agena_tui_components`](../agena_tui_components/index.html),
//!    [`agena_tui_media`](../agena_tui_media/index.html), and
//!    [`agena_tui_platform`](../agena_tui_platform/index.html) for rendering
//!    widgets, rich media, and terminal protocol handling.
//!
//! ---
//!
//! ## Common Build & Documentation Commands
//!
//! Build the full workspace documentation portal (generates `target/doc/index.html`
//! redirecting straight to this page):
//!
//! ```sh
//! ./scripts/build-docs.sh
//! ./scripts/build-docs.sh --open
//! ```
//!
//! Common workspace development checks:
//!
//! ```sh
//! # Fast parallel rustc frontend checks on multi-core hosts
//! scripts/dev/cargo-fast.sh check --workspace --all-targets
//! scripts/dev/cargo-fast.sh clippy --workspace --all-targets -- -D warnings
//!
//! # Build and run the server & TUI
//! cargo build -p agena --bin agena
//! cargo run -p agena --bin agena -- server
//! cargo run -p agena --bin agena -- tui
//! ```
//!
//! See the [Development Guide](guides/development/index.html) for the full
//! verification matrix, frontend build gates, and generated artifact commands.

/// Repository architecture and developer guides mounted from `docs/`.
///
/// Each submodule embeds the corresponding Markdown guide from the top-level
/// `docs/` directory so it is searchable and browsable offline inside
/// `cargo doc`.
#[allow(
    rustdoc::bare_urls,
    rustdoc::broken_intra_doc_links,
    rustdoc::invalid_html_tags
)]
pub mod guides {
    #[doc = include_str!("../../../docs/development.md")]
    pub mod development {}

    #[doc = include_str!("../../../docs/installation.md")]
    pub mod installation {}

    #[doc = include_str!("../../../docs/session-execution.md")]
    pub mod session_execution {}

    #[doc = include_str!("../../../docs/prompt-layers.md")]
    pub mod prompt_layers {}

    #[doc = include_str!("../../../docs/settings-inheritance.md")]
    pub mod settings_inheritance {}

    #[doc = include_str!("../../../docs/api-operations.md")]
    pub mod api_operations {}

    #[doc = include_str!("../../../docs/provider-apis.md")]
    pub mod provider_apis {}

    #[doc = include_str!("../../../docs/plugin-hooks.md")]
    pub mod plugin_hooks {}

    #[doc = include_str!("../../../docs/plugin-permissions.md")]
    pub mod plugin_permissions {}

    #[doc = include_str!("../../../docs/plugin-metadata.md")]
    pub mod plugin_metadata {}

    #[doc = include_str!("../../../docs/plugin-web-pages.md")]
    pub mod plugin_web_pages {}

    #[doc = include_str!("../../../docs/sandbox.md")]
    pub mod sandbox {}

    #[doc = include_str!("../../../docs/skills.md")]
    pub mod skills {}

    #[doc = include_str!("../../../docs/memory.md")]
    pub mod memory {}

    #[doc = include_str!("../../../docs/agent-profiles.md")]
    pub mod agent_profiles {}

    #[doc = include_str!("../../../docs/agent-teams.md")]
    pub mod agent_teams {}

    #[doc = include_str!("../../../docs/integrations.md")]
    pub mod integrations {}

    #[doc = include_str!("../../../docs/channel-access.md")]
    pub mod channel_access {}

    #[doc = include_str!("../../../docs/git-workflow.md")]
    pub mod git_workflow {}
}
