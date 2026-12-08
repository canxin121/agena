//! # agena-macros
//!
//! Procedural macros for the Agena plugin SDK.
//!
//! This crate is the compiler-facing entry point; all expansion logic lives in
//! `agena_macro_core`. It exports two procedural macros that plugin authors
//! normally import via `agena_plugin_sdk::prelude::*`:
//!
//! - [`agena_plugin`] — attribute macro applied to a plugin `impl` block to
//!   synthesize its `Plugin` trait implementation, `PluginManifest`, tool
//!   dispatch, hook wiring, command/service routing, and optional transport
//!   entrypoint (`export = cdylib | stdio | http`).
//! - `ToolInput` — derive macro that generates JSON Schema metadata, input
//!   normalization/validation, and typed dispatch glue for tool input structs
//!   and action-tagged enums.
//!
//! ## Helper attributes recognized inside `#[agena_plugin]`
//!
//! Inside an annotated `impl` block, methods may carry helper attributes
//! consumed by [`agena_plugin`] (they are not standalone proc macros):
//!
//! - `#[tool(...)]` — registers an async or sync method as a plugin tool with
//!   metadata (`name`, `summary`, `help`, `tags(...)`, `output(Type)`,
//!   `stream = fn_name`, `command(...)`, `applies_to(project, bot)`,
//!   `mcp_exposure = hidden | opt_in | exposed`, `translations(...)`) and
//!   declarative input constraints (`trim`, `non_empty`, `minimum`, `maximum`,
//!   `choices`, `pattern`, etc.).
//! - `#[hook(<event>, ...)]` — binds a method to a host lifecycle or runtime
//!   hook (`init`, `application.ready`, `shutdown`, `tool.execute.before`,
//!   `chat.system.transform`, `agent.stop`, `permission.request`, etc.) with
//!   optional `priority`, `summary`, `help`, and event filters (`tools(...)`,
//!   `plugins(...)`, `tags(...)`, `commands(...)`).
//! - `#[command(...)]` — registers a command handler method with slash/alias
//!   metadata and input validation.
//! - `#[service(...)]` — exports a typed cross-plugin service method so the
//!   manifest and `service_invoke` dispatcher stay in sync.
//!
//! ## Usage constraints
//!
//! - `#[agena_plugin(...)]` requires `namespace`, `name`, and `version`.
//! - At most one `#[hook(init)]` handler may be declared per plugin `impl`.
//! - `settings_field`, `settings_default`, and `settings_metadata` require
//!   `settings = MySettingsType` on the same `#[agena_plugin(...)]` attribute.
//! - Plugin-level `hooks = ...` and `exports(...)` are rejected; declare hooks
//!   and exported services on methods with `#[hook(...)]` and `#[service(...)]`.
//! - Plugin authors should depend on `agena-plugin-sdk` (which re-exports both
//!   macros and required runtime support) rather than this crate directly.

use proc_macro::TokenStream;
use syn::{DeriveInput, ItemImpl, parse_macro_input};

use agena_macro_core::{
    input_expand_support::expand_input, plugin_expand_support::expand_plugin_impl_attr,
};

/// Attribute macro that turns an inherent `impl` block into a complete
/// `agena_plugin_sdk::Plugin` implementation.
///
/// ## Required attribute arguments
///
/// - `namespace = "..."` — plugin namespace segment (no `.` characters).
/// - `name = "..."` — plugin name segment (combined with `namespace` as
///   `namespace.name`).
/// - `version = "..."` — semantic version string.
///
/// ## Common optional arguments
///
/// - `display_name`, `icon`, `summary`, `help`, `authors`, `translations(...)`
/// - `settings = SettingsType`, `settings_field = field_name`,
///   `settings_default = expr`, `settings_metadata = fn_path`
/// - `tags(...)`, `imports(...)`, `surface = ...`, `skills = ...`,
///   `commands = ...`, `activity_kinds = ...`, `mcp_exposure = ...`
/// - `export = cdylib | stdio | http` (and optional `bind = "..."` for HTTP)
///
/// ## Example
///
/// ```ignore
/// use agena_plugin_sdk::prelude::*;
///
/// #[derive(Default)]
/// struct DemoPlugin;
///
/// #[agena_plugin(namespace = "demo", name = "greeter", version = "0.1.0")]
/// impl DemoPlugin {
///     #[tool(name = "greet", summary = "Greet a caller", tags(read_only))]
///     async fn greet(&self) -> Result<String> {
///         Ok("hello".into())
///     }
/// }
/// ```
#[proc_macro_attribute]
pub fn agena_plugin(attr: TokenStream, item: TokenStream) -> TokenStream {
    let attr = parse_macro_input!(attr as proc_macro2::TokenStream);
    let item = parse_macro_input!(item as ItemImpl);
    match expand_plugin_impl_attr(attr, item) {
        Ok(tokens) => tokens.into(),
        Err(err) => err.to_compile_error().into(),
    }
}

/// Derive macro that generates `agena_plugin_sdk::ToolInput` support for a
/// tool parameter struct or action-tagged enum.
///
/// Recognizes `#[input(...)]` on types/variants and `#[arg(...)]` on fields
/// to configure normalization (`trim`, `trim_suffix`), validation constraints
/// (`non_empty`, `minimum`, `maximum`, `min_chars`, `max_chars`, `pattern`,
/// `format`, `choices`, `requires`, `conflicts_with`, `exactly_one_of`,
/// `at_least_one_of`), field aliases, defaults, examples, and enum-variant
/// handler dispatch.
///
/// Pair with `#[derive(serde::Deserialize, schemars::JsonSchema)]` so Rust
/// field doc comments automatically populate the exported parameter schema.
#[proc_macro_derive(ToolInput, attributes(input, arg))]
pub fn derive_input(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    match expand_input(input) {
        Ok(tokens) => tokens.into(),
        Err(err) => err.to_compile_error().into(),
    }
}
