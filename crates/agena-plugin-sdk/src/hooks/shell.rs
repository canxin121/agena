//! Shell environment customization hook contracts (`shell.env`).

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
/// Input of the shell env hook.
pub struct ShellEnvInput {
    pub cwd: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call_id: Option<i64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
/// Patch applied to the shell environment by a hook.
pub struct ShellEnvPatch {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub set: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unset: Vec<String>,
}

impl ShellEnvPatch {
    /// Creates a patch that sets a single environment variable.
    pub fn set(k: impl Into<String>, v: impl Into<String>) -> Self {
        Self {
            set: BTreeMap::from([(k.into(), v.into())]),
            unset: Vec::new(),
        }
    }
}
