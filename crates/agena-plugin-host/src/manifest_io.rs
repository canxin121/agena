//! Read a JSON manifest sitting next to a cdylib/stdio binary, or
//! materialize one from a `meta/manifest` JSON-RPC response.

use std::path::Path;

use crate::error::HostError;
use crate::sdk::PluginManifest;

/// Read and deserialize a [`PluginManifest`] from a JSON file on disk.
#[allow(clippy::result_large_err)]
pub fn read_manifest_json_file(path: &Path) -> Result<PluginManifest, HostError> {
    let raw = std::fs::read_to_string(path)
        .map_err(|e| HostError::Config(format!("read manifest `{}`: {e}", path.display())))?;
    let manifest: PluginManifest = serde_json::from_str(&raw)
        .map_err(|e| HostError::Config(format!("parse manifest `{}`: {e}", path.display())))?;
    Ok(manifest)
}

/// Deserialize a [`PluginManifest`] from an already-parsed JSON value.
#[allow(clippy::result_large_err)]
pub fn parse_manifest_json(value: serde_json::Value) -> Result<PluginManifest, HostError> {
    serde_json::from_value(value)
        .map_err(|e| HostError::Config(format!("parse manifest from JSON: {e}")))
}
