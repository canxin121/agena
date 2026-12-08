//! Concrete filesystem permissions that can be represented by MXC.

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::PermissionMode;

/// A complete resource permission. Approval decisions belong to the tool/task
/// authorization layer, never to a persisted filesystem grant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PathPermissionMode {
    /// Permit reads while denying writes.
    Readonly,
    /// Permit both reads and writes.
    Readwrite,
    /// Deny both reads and writes.
    Deny,
}

/// Internal read/write representation retained for the authorization engine.
/// The public configuration format is a single PathPermissionMode string.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PathAccessModes {
    pub read: Option<PermissionMode>,
    pub write: Option<PermissionMode>,
}

impl PathAccessModes {
    /// Expands a concrete `PathPermissionMode` into explicit read/write modes.
    pub const fn from_mode(mode: PathPermissionMode) -> Self {
        let (read, write) = match mode {
            PathPermissionMode::Readonly => (PermissionMode::Allow, PermissionMode::Deny),
            PathPermissionMode::Readwrite => (PermissionMode::Allow, PermissionMode::Allow),
            PathPermissionMode::Deny => (PermissionMode::Deny, PermissionMode::Deny),
        };
        Self {
            read: Some(read),
            write: Some(write),
        }
    }

    /// Collapses the read/write pair back into a concrete `PathPermissionMode`, rejecting unsupported combinations.
    pub fn sandbox_mode(&self) -> Result<PathPermissionMode, &'static str> {
        match (self.read, self.write) {
            (Some(PermissionMode::Allow), Some(PermissionMode::Deny)) => {
                Ok(PathPermissionMode::Readonly)
            }
            (Some(PermissionMode::Allow), Some(PermissionMode::Allow)) => {
                Ok(PathPermissionMode::Readwrite)
            }
            (Some(PermissionMode::Deny), Some(PermissionMode::Deny)) => {
                Ok(PathPermissionMode::Deny)
            }
            (Some(PermissionMode::Deny), Some(PermissionMode::Allow)) => Err(
                "MXC cannot grant write access while denying read access; use readonly, readwrite, or deny",
            ),
            (Some(PermissionMode::Ask | PermissionMode::Auto), _)
            | (_, Some(PermissionMode::Ask | PermissionMode::Auto)) => Err(
                "filesystem permissions must be readonly, readwrite, or deny; move ask/auto to tool or task approval before migrating this rule",
            ),
            _ => Err(
                "partial read/write permissions cannot be migrated safely; specify readonly, readwrite, or deny",
            ),
        }
    }

    /// Merges explicit read/write fields from `overlay` onto `self`.
    pub fn merge_from(&mut self, overlay: Self) {
        if overlay.read.is_some() {
            self.read = overlay.read;
        }
        if overlay.write.is_some() {
            self.write = overlay.write;
        }
    }
}

impl Serialize for PathAccessModes {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        self.sandbox_mode()
            .map_err(serde::ser::Error::custom)?
            .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for PathAccessModes {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = serde_json::Value::deserialize(deserializer)?;
        match value {
            serde_json::Value::String(value) => {
                let mode = match value.as_str() {
                    "readonly" => PathPermissionMode::Readonly,
                    "readwrite" => PathPermissionMode::Readwrite,
                    "deny" => PathPermissionMode::Deny,
                    _ => {
                        return Err(serde::de::Error::custom(format!(
                            "invalid filesystem permission {value:?}; expected readonly, readwrite, or deny (ask/auto belong to tool or task approval)"
                        )));
                    }
                };
                Ok(Self::from_mode(mode))
            }
            _ => Err(serde::de::Error::custom(
                "filesystem permissions must be the string readonly, readwrite, or deny",
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn concrete_modes_round_trip_as_strings() {
        for (value, mode) in [
            ("readonly", PathPermissionMode::Readonly),
            ("readwrite", PathPermissionMode::Readwrite),
            ("deny", PathPermissionMode::Deny),
        ] {
            let modes: PathAccessModes = serde_json::from_value(value.into()).unwrap();
            assert_eq!(modes.sandbox_mode(), Ok(mode));
            assert_eq!(serde_json::to_value(modes).unwrap(), value);
        }
    }

    #[test]
    fn invalid_path_permissions_are_rejected() {
        for value in [
            serde_json::json!({"read":"allow","write":"deny"}),
            serde_json::json!({"read":"allow","write":"ask"}),
            serde_json::json!({"read":"auto","write":"auto"}),
            serde_json::json!({"read":"allow"}),
            serde_json::json!({"read":"deny","write":"allow"}),
        ] {
            assert!(serde_json::from_value::<PathAccessModes>(value).is_err());
        }
        for value in ["allow", "ask", "auto", "write", ""] {
            assert!(serde_json::from_value::<PathAccessModes>(value.into()).is_err());
        }
        assert!(
            serde_json::to_value(PathAccessModes {
                read: Some(PermissionMode::Deny),
                write: Some(PermissionMode::Allow),
            })
            .is_err()
        );
    }
}
