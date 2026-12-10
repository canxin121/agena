//! Runtime-owned discovery and invocation protocol exposed to model adapters.
//!
//! This crate has no plugin SDK, plugin host, or execution-registry dependency.
//! Protocol functions are fixed declarations. Discovery consumes a read-only
//! catalog projection; only `tools_call` produces an execution request.

mod catalog;
mod compact_schema;
mod dispatch;
mod registry;

pub use catalog::{CatalogPlugin, CatalogTool, ToolApiCatalog};
pub use compact_schema::render_compact_idl;
pub use dispatch::{
    parse_json_tolerant, repair_json_string_literals,
    ExecutionRequest, ToolApiAction, ToolApiError, ToolApiResponse, normalize_tool_call_input,
};
pub use registry::ToolApiRegistry;

#[cfg(test)]
mod tests;
