use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Metadata copied at the execution-catalog boundary, never an executable
/// registry handle or plugin definition.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CatalogTool {
    pub name: String,
    pub canonical_name: String,
    pub plugin_id: String,
    pub summary: String,
    pub help: String,
    pub tags: Vec<String>,
    pub input_schema: Value,
    pub input_usage: Option<String>,
    pub input_examples: Vec<String>,
    pub output_schema: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CatalogPlugin {
    pub id: String,
    pub version: String,
    pub summary: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub help: String,
    pub tags: Vec<String>,
    pub tool_count: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ToolApiCatalog {
    pub tools: Vec<CatalogTool>,
    pub plugins: Vec<CatalogPlugin>,
}

impl ToolApiCatalog {
    pub fn resolve_tool(&self, name: &str) -> Option<&CatalogTool> {
        let mut canonical = self.tools.iter().filter(|tool| tool.canonical_name == name);
        if let Some(tool) = canonical.next() {
            return canonical.next().is_none().then_some(tool);
        }
        let mut candidates = self.tools.iter().filter(|tool| tool.name == name);
        let tool = candidates.next()?;
        candidates.next().is_none().then_some(tool)
    }
}
