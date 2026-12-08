//! # agena-plugin-contracts
//!
//! Dependency-safe wire contracts shared by plugin SDKs, hosts, and surfaces.
//!
//! This crate deliberately avoids depending on `agena-plugin-sdk`, the host
//! runtime, or any UI renderer so every boundary validates and serializes the
//! exact same contract types.
//!
//! ## Architectural responsibilities
//!
//! - **Plugin identity**: canonical `namespace.plugin` grammar via
//!   [`normalize_plugin_identity`], [`normalize_plugin_identity_parts`],
//!   [`validate_plugin_identity`], and [`PluginIdentityError`].
//! - **Settings & form AST**: a bounded, closed AST ([`SettingsContract`],
//!   [`SettingsNode`], [`SettingsNodeKind`], [`SettingsConstraints`]) used
//!   instead of arbitrary JSON Schema so Web, TUI, and server hosts render,
//!   default-materialize, shorthand-parse, and validate identically.
//! - **Cross-plugin services**: typed provider export and consumer import
//!   declarations ([`PluginServiceDeclarations`], [`PluginServiceExport`],
//!   [`PluginServiceMethod`], [`PluginServiceImport`]) and host-routed
//!   invocation envelopes ([`PluginServiceInvokeInput`],
//!   [`PluginServiceInvokeOutput`]).
//! - **Commands**: server-owned command definitions ([`CommandDefinition`],
//!   [`CommandDocs`], [`CommandTarget`]) and execution envelopes
//!   ([`CommandInvokeInput`], [`CommandResult`], [`CommandStatus`],
//!   [`CommandDiagnostic`], [`CommandHostEffect`]).
//! - **Presentation normalization**: bounded single-line display width helpers
//!   ([`normalize_tool_title`], [`normalize_tool_summary`]).
//!
//! ## Contract limits
//!
//! All recursive AST and list structures enforce explicit hard bounds (such as
//! [`MAX_SETTINGS_DEPTH`], [`MAX_SETTINGS_NODES`], [`MAX_COMMAND_ALIASES`],
//! and [`MAX_PLUGIN_SERVICES`]) checked by `validate()` before crossing a
//! plugin boundary.

use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// Current wire schema version for [`SettingsContract`].
pub const SETTINGS_CONTRACT_VERSION: u32 = 1;
/// Maximum nesting depth permitted in a [`SettingsContract`] tree.
pub const MAX_SETTINGS_DEPTH: usize = 16;
/// Maximum total number of [`SettingsNode`] entries in a [`SettingsContract`].
pub const MAX_SETTINGS_NODES: usize = 256;
/// Maximum number of fields inside one object or tagged-variant node.
pub const MAX_SETTINGS_CHILDREN: usize = 128;
/// Maximum number of selectable options in a choice or multi-choice node.
pub const MAX_SETTINGS_OPTIONS: usize = 128;
/// Maximum number of variants in a tagged-variant node.
pub const MAX_SETTINGS_VARIANTS: usize = 64;
/// Maximum character length for stable settings, option, variant, and service identifiers.
pub const MAX_SETTINGS_ID_CHARS: usize = 128;
/// Maximum character length for settings titles, descriptions, and regex patterns.
pub const MAX_SETTINGS_TEXT_CHARS: usize = 8_192;
/// Maximum serialized UTF-8 byte length for a node's default JSON value.
pub const MAX_SETTINGS_DEFAULT_BYTES: usize = 1_048_576;
/// Maximum byte budget allowed for a [`SettingsNodeKind::Json`] escape hatch.
pub const MAX_JSON_ESCAPE_BYTES: u32 = 1_048_576;
/// Maximum nesting depth allowed for a [`SettingsNodeKind::Json`] escape hatch.
pub const MAX_JSON_ESCAPE_DEPTH: u8 = 12;
/// Maximum character length for command identifiers.
pub const MAX_COMMAND_ID_CHARS: usize = 128;
/// Maximum character length for command titles, groups, docs, and result text.
pub const MAX_COMMAND_TEXT_CHARS: usize = 8_192;
/// Maximum number of aliases a single [`CommandDefinition`] may declare.
pub const MAX_COMMAND_ALIASES: usize = 16;
/// Maximum number of example invocations in [`CommandDocs`].
pub const MAX_COMMAND_EXAMPLES: usize = 16;
/// Maximum number of diagnostics returned in a [`CommandResult`].
pub const MAX_COMMAND_DIAGNOSTICS: usize = 32;
/// Maximum number of host effects requested by a [`CommandResult`].
pub const MAX_COMMAND_EFFECTS: usize = 8;
/// Maximum number of service exports, imports, or methods per export.
pub const MAX_PLUGIN_SERVICES: usize = 128;

/// Tool presentation titles are compact scan labels, not result dumps.
pub const TOOL_TITLE_MAX_DISPLAY_WIDTH: usize = 96;
/// Durable Command summaries are compact result statements.
pub const TOOL_SUMMARY_MAX_DISPLAY_WIDTH: usize = 120;

/// Normalize a tool/plugin title at the shared contract boundary. This lives
/// in the lightweight contract crate so SDK authors do not need Agena's
/// syntax-tree/runtime tool implementation just to format one-line metadata.
pub fn normalize_tool_title(title: impl AsRef<str>) -> String {
    normalize_tool_presentation_line(title, TOOL_TITLE_MAX_DISPLAY_WIDTH)
}

/// Normalize a tool/plugin summary at the shared contract boundary.
pub fn normalize_tool_summary(summary: impl AsRef<str>) -> String {
    normalize_tool_presentation_line(summary, TOOL_SUMMARY_MAX_DISPLAY_WIDTH)
}

fn normalize_tool_presentation_line(value: impl AsRef<str>, max_width: usize) -> String {
    let normalized = value
        .as_ref()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if UnicodeWidthStr::width(normalized.as_str()) <= max_width {
        return normalized;
    }
    let content_width = max_width.saturating_sub(1);
    let mut width = 0_usize;
    let mut bounded = String::new();
    for grapheme in normalized.graphemes(true) {
        let grapheme_width = UnicodeWidthStr::width(grapheme);
        if width.saturating_add(grapheme_width) > content_width {
            break;
        }
        bounded.push_str(grapheme);
        width = width.saturating_add(grapheme_width);
    }
    bounded = bounded.trim_end().to_owned();
    bounded.push('…');
    bounded
}

/// Host-neutral syntax error for Agena's stable `namespace.plugin` identity.
/// The SDK, marketplace, runtime configuration and tooling all delegate to
/// this contract so independent tooling never grows a second slug grammar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PluginIdentityError {
    /// The input string did not contain a `.` separating namespace and plugin name.
    MissingSeparator(String),
    /// Either the namespace or plugin name segment failed validation.
    InvalidComponent {
        /// Human-readable component name (e.g. `"plugin namespace"` or `"plugin name"`).
        label: &'static str,
        /// Offending raw segment value.
        value: String,
        /// Validation failure explanation.
        reason: String,
    },
}

impl fmt::Display for PluginIdentityError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingSeparator(value) => {
                write!(f, "plugin key `{value}` must use `namespace.plugin` format")
            }
            Self::InvalidComponent {
                label,
                value,
                reason,
            } => write!(f, "invalid {label} `{value}`: {reason}"),
        }
    }
}

impl std::error::Error for PluginIdentityError {}

/// Trim and validate separate `namespace` and `name` segments of a plugin identity,
/// rejecting empty values or embedded `.` characters.
pub fn normalize_plugin_identity_parts(
    namespace: &str,
    name: &str,
) -> Result<(String, String), PluginIdentityError> {
    fn segment(value: &str, label: &'static str) -> Result<String, PluginIdentityError> {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            return Err(PluginIdentityError::InvalidComponent {
                label,
                value: value.to_string(),
                reason: "cannot be empty".to_string(),
            });
        }
        if trimmed.contains('.') {
            return Err(PluginIdentityError::InvalidComponent {
                label,
                value: value.to_string(),
                reason: "must not contain `.`".to_string(),
            });
        }
        Ok(trimmed.to_string())
    }

    Ok((
        segment(namespace, "plugin namespace")?,
        segment(name, "plugin name")?,
    ))
}

/// Parse, trim, and validate a combined `namespace.plugin` identity string into
/// its `(namespace, name)` tuple.
pub fn normalize_plugin_identity(value: &str) -> Result<(String, String), PluginIdentityError> {
    let trimmed = value.trim();
    let Some((namespace, name)) = trimmed.split_once('.') else {
        return Err(PluginIdentityError::MissingSeparator(trimmed.to_string()));
    };
    if name.contains('.') {
        return Err(PluginIdentityError::InvalidComponent {
            label: "plugin name",
            value: name.to_string(),
            reason: "must not contain `.`".to_string(),
        });
    }
    normalize_plugin_identity_parts(namespace, name)
}

/// Validate that `value` conforms to Agena's `namespace.plugin` identity syntax.
pub fn validate_plugin_identity(value: &str) -> Result<(), PluginIdentityError> {
    normalize_plugin_identity(value).map(|_| ())
}

/// A complete settings/form contract. The root is normally a fixed object,
/// but the AST also supports a bounded primitive root for small plugins.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct SettingsContract {
    /// Wire contract version; must equal [`SETTINGS_CONTRACT_VERSION`].
    pub version: u32,
    /// Root node of the bounded settings AST.
    pub root: SettingsNode,
}

/// Every spelling a user may type to reach a command, in the order the
/// declaration lists them: the slash without its `/`, then each alias.
///
/// A composer matches `/name`, so the leading slash is not part of a name and
/// is never compared. Case is folded because both clients match case
/// insensitively.
fn command_invocation_names<'a>(
    slash: Option<&'a str>,
    aliases: &'a [String],
) -> impl Iterator<Item = String> + 'a {
    slash
        .into_iter()
        .map(|slash| slash.trim_start_matches('/'))
        .chain(aliases.iter().map(String::as_str))
        .map(str::to_lowercase)
}

fn validate_command_slash(value: &str) -> Result<(), CommandDefinitionError> {
    let Some(name) = value.strip_prefix('/') else {
        return Err(CommandDefinitionError::new(
            "command slash must start with `/`",
        ));
    };
    if name.contains('/') {
        return Err(CommandDefinitionError::new(
            "command slash must contain exactly one leading `/`",
        ));
    }
    validate_identifier(name, "command slash").map_err(CommandDefinitionError::from_contract)
}

impl SettingsContract {
    /// Transform only presentation copy, including nested fields, options and
    /// variants. Runtime validation and default materialization use the same
    /// stable identifiers, values, paths and constraints after localization.
    pub fn map_presentation_text(&mut self, mut translate: impl FnMut(&str) -> String) {
        fn visit(node: &mut SettingsNode, translate: &mut impl FnMut(&str) -> String) {
            node.title = translate(&node.title);
            node.description = translate(&node.description);
            match &mut node.kind {
                SettingsNodeKind::Object { fields } => {
                    for field in fields {
                        visit(field, translate);
                    }
                }
                SettingsNodeKind::List { item } => visit(item, translate),
                SettingsNodeKind::Record { value } => visit(value, translate),
                SettingsNodeKind::Choice { options }
                | SettingsNodeKind::MultiChoice { options } => {
                    for option in options {
                        option.title = translate(&option.title);
                        option.description = translate(&option.description);
                    }
                }
                SettingsNodeKind::TaggedVariant { variants, .. } => {
                    for variant in variants {
                        variant.title = translate(&variant.title);
                        variant.description = translate(&variant.description);
                        for field in &mut variant.fields {
                            visit(field, translate);
                        }
                    }
                }
                _ => {}
            }
        }
        visit(&mut self.root, &mut translate);
    }

    /// Wrap `root` in a contract tagged with [`SETTINGS_CONTRACT_VERSION`].
    pub fn new(root: SettingsNode) -> Self {
        Self {
            version: SETTINGS_CONTRACT_VERSION,
            root,
        }
    }

    /// Empty closed object contract for no-argument RPC methods and commands.
    pub fn empty_object(title: impl Into<String>, description: impl Into<String>) -> Self {
        Self::new(SettingsNode::root_object(title, description))
    }

    /// Whether this contract accepts nothing at all: a closed object with no
    /// fields and a default that supplies no keys. Semantics rather than
    /// spelling, so a command declared by the SDK's `empty_settings_contract()`
    /// and one built here are interchangeable.
    pub fn accepts_only_empty_object(&self) -> bool {
        let no_fields = matches!(
            &self.root.kind,
            SettingsNodeKind::Object { fields } if fields.is_empty()
        );
        let empty_default = match &self.root.default {
            None | Some(Value::Null) => true,
            Some(Value::Object(map)) => map.is_empty(),
            Some(_) => false,
        };
        no_fields && empty_default
    }

    /// Explicit bounded JSON escape hatch for machine-to-machine contracts.
    /// This does not make plugin settings open-ended: authors must opt into a
    /// JSON node and the host still enforces byte/depth limits.
    pub fn bounded_json(
        title: impl Into<String>,
        description: impl Into<String>,
        max_bytes: u32,
        max_depth: u8,
    ) -> Self {
        Self::new(SettingsNode {
            id: "root".to_string(),
            path: String::new(),
            title: title.into(),
            description: description.into(),
            required: true,
            default: None,
            constraints: SettingsConstraints::default(),
            sensitive: false,
            secret: false,
            kind: SettingsNodeKind::Json {
                max_bytes,
                max_depth,
            },
        })
    }

    /// Validate the contract itself before it crosses a plugin boundary.
    pub fn validate(&self) -> Result<(), SettingsContractError> {
        if self.version != SETTINGS_CONTRACT_VERSION {
            return Err(SettingsContractError::new(format!(
                "unsupported settings contract version {}; expected {}",
                self.version, SETTINGS_CONTRACT_VERSION
            )));
        }
        let mut count = 0;
        self.root.validate_at(0, &mut count, "")
    }

    /// Validate one persisted JSON config value against this constrained AST.
    pub fn validate_value(&self, value: &Value) -> Result<(), SettingsValueError> {
        self.validate().map_err(|error| {
            SettingsValueError::at(error.path.unwrap_or_default(), error.message)
        })?;
        validate_value_at(&self.root, value, "")
    }

    /// Materialize a deterministic initial value for editors and invocations.
    /// Explicit node defaults win; otherwise the closed AST supplies a stable
    /// kind-specific seed and recursively fills required/defaulted children.
    pub fn default_value(&self) -> Result<Value, SettingsValueError> {
        self.validate().map_err(|error| {
            SettingsValueError::at(error.path.unwrap_or_default(), error.message)
        })?;
        let value = materialize_node_value(&self.root);
        self.validate_value(&value)?;
        Ok(value)
    }

    /// Parse command-palette or slash shorthand through the same contract used
    /// by every client. Full JSON is always accepted first. A single-field
    /// object accepts a bare scalar; a multi-field object accepts
    /// whitespace-delimited `field=value` tokens. Complex values must use
    /// JSON, keeping quoting and nesting unambiguous and server-owned.
    pub fn parse_shorthand(&self, raw: &str) -> Result<Value, SettingsValueError> {
        self.validate().map_err(|error| {
            SettingsValueError::at(error.path.unwrap_or_default(), error.message)
        })?;
        let raw = raw.trim();
        if raw.is_empty() {
            return self.default_value();
        }

        if let Ok(value) = serde_json::from_str::<Value>(raw) {
            if self.validate_value(&value).is_ok() {
                return Ok(value);
            }
            if let SettingsNodeKind::Object { fields } = &self.root.kind
                && fields.len() == 1
            {
                let wrapped =
                    Value::Object(serde_json::Map::from_iter([(fields[0].id.clone(), value)]));
                self.validate_value(&wrapped)?;
                return Ok(wrapped);
            }
        }

        let value = match &self.root.kind {
            SettingsNodeKind::Object { fields } if fields.len() == 1 => {
                let field = &fields[0];
                let mut object = match materialize_node_value(&self.root) {
                    Value::Object(object) => object,
                    _ => serde_json::Map::new(),
                };
                object.insert(field.id.clone(), parse_node_literal(field, raw)?);
                Value::Object(object)
            }
            SettingsNodeKind::Object { fields } => {
                let mut object = match materialize_node_value(&self.root) {
                    Value::Object(object) => object,
                    _ => serde_json::Map::new(),
                };
                for token in raw.split_whitespace() {
                    let Some((name, literal)) = token.split_once('=') else {
                        return Err(SettingsValueError::at(
                            self.root.path.clone(),
                            "multi-field input must use field=value tokens or full JSON",
                        ));
                    };
                    let Some(field) = fields.iter().find(|field| field.id == name) else {
                        return Err(SettingsValueError::at(
                            join_path(&self.root.path, name),
                            format!("unknown input field `{name}`"),
                        ));
                    };
                    object.insert(field.id.clone(), parse_node_literal(field, literal)?);
                }
                Value::Object(object)
            }
            _ => parse_node_literal(&self.root, raw)?,
        };
        self.validate_value(&value)?;
        Ok(value)
    }
}

/// One bounded settings/form node. The common metadata is intentionally kept
/// outside the tagged kind so Web and TUI renderers do not need kind-specific
/// copies of field identity, labels, defaults, or sensitivity rules.
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct SettingsNode {
    /// Stable machine identifier within the containing object/variant.
    pub id: String,
    /// Stable JSON-pointer-like path from the settings root. The root path is
    /// the empty string; object fields append `/<field-id>`.
    pub path: String,
    /// Human-facing display title rendered as the field label.
    pub title: String,
    /// Optional explanatory help copy rendered alongside the field.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    /// Whether omitting this field (or passing `null`) is rejected during validation.
    #[serde(default)]
    pub required: bool,
    /// Optional explicit default value used when materializing initial config.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<Value>,
    /// Kind-appropriate value bounds and format constraints.
    #[serde(default)]
    pub constraints: SettingsConstraints,
    /// The field may contain credentials or other values that must not be
    /// echoed by a renderer or diagnostic.
    #[serde(default)]
    pub sensitive: bool,
    /// The field is a reference to a host-managed secret, never an inline
    /// secret value. This is distinct from `sensitive`, which can apply to a
    /// non-secret value such as private initialization data.
    #[serde(default)]
    pub secret: bool,
    /// Closed node kind and kind-specific structural payload.
    #[serde(flatten)]
    pub kind: SettingsNodeKind,
}

impl<'de> Deserialize<'de> for SettingsNode {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = Value::deserialize(deserializer)?;
        let Value::Object(mut object) = value else {
            return Err(serde::de::Error::custom("settings node must be an object"));
        };
        const FIELDS: &[&str] = &[
            "id",
            "path",
            "title",
            "description",
            "required",
            "default",
            "constraints",
            "sensitive",
            "secret",
        ];
        const KIND_FIELDS: &[&str] = &[
            "kind",
            "options",
            "path_kind",
            "fields",
            "item",
            "value",
            "discriminator",
            "variants",
            "max_bytes",
            "max_depth",
        ];
        let unknown = object
            .keys()
            .filter(|key| !FIELDS.contains(&key.as_str()) && !KIND_FIELDS.contains(&key.as_str()))
            .cloned()
            .collect::<Vec<_>>();
        if !unknown.is_empty() {
            return Err(serde::de::Error::custom(format!(
                "unknown settings node field `{}`",
                unknown[0]
            )));
        }
        let kind = serde_json::from_value::<SettingsNodeKind>(Value::Object({
            let mut kind_object = object.clone();
            for field in FIELDS {
                kind_object.remove(*field);
            }
            kind_object
        }))
        .map_err(serde::de::Error::custom)?;
        let take = |object: &mut serde_json::Map<String, Value>, key: &str| object.remove(key);
        let id = take(&mut object, "id")
            .ok_or_else(|| serde::de::Error::missing_field("id"))
            .and_then(|value| serde_json::from_value(value).map_err(serde::de::Error::custom))?;
        let path = take(&mut object, "path")
            .ok_or_else(|| serde::de::Error::missing_field("path"))
            .and_then(|value| serde_json::from_value(value).map_err(serde::de::Error::custom))?;
        let title = take(&mut object, "title")
            .ok_or_else(|| serde::de::Error::missing_field("title"))
            .and_then(|value| serde_json::from_value(value).map_err(serde::de::Error::custom))?;
        let description = take(&mut object, "description")
            .map(serde_json::from_value)
            .transpose()
            .map_err(serde::de::Error::custom)?
            .unwrap_or_default();
        let required = take(&mut object, "required")
            .map(serde_json::from_value)
            .transpose()
            .map_err(serde::de::Error::custom)?
            .unwrap_or(false);
        let default = take(&mut object, "default");
        let constraints = take(&mut object, "constraints")
            .map(serde_json::from_value)
            .transpose()
            .map_err(serde::de::Error::custom)?
            .unwrap_or_default();
        let sensitive = take(&mut object, "sensitive")
            .map(serde_json::from_value)
            .transpose()
            .map_err(serde::de::Error::custom)?
            .unwrap_or(false);
        let secret = take(&mut object, "secret")
            .map(serde_json::from_value)
            .transpose()
            .map_err(serde::de::Error::custom)?
            .unwrap_or(false);
        Ok(Self {
            id,
            path,
            title,
            description,
            required,
            default,
            constraints,
            sensitive,
            secret,
            kind,
        })
    }
}

impl SettingsNode {
    /// Create an empty required root object node with an empty object default.
    pub fn root_object(title: impl Into<String>, description: impl Into<String>) -> Self {
        Self {
            id: "root".to_string(),
            path: String::new(),
            title: title.into(),
            description: description.into(),
            required: true,
            default: Some(Value::Object(Default::default())),
            constraints: SettingsConstraints::default(),
            sensitive: false,
            secret: false,
            kind: SettingsNodeKind::Object { fields: Vec::new() },
        }
    }

    fn validate_at(
        &self,
        depth: usize,
        count: &mut usize,
        parent_path: &str,
    ) -> Result<(), SettingsContractError> {
        *count += 1;
        if *count > MAX_SETTINGS_NODES {
            return Err(SettingsContractError::new(format!(
                "settings contract exceeds the {} node limit",
                MAX_SETTINGS_NODES
            )));
        }
        if depth > MAX_SETTINGS_DEPTH {
            return Err(SettingsContractError::at(
                self.path.clone(),
                format!(
                    "settings contract exceeds the {} level depth limit",
                    MAX_SETTINGS_DEPTH
                ),
            ));
        }
        validate_identifier(&self.id, "settings field id")?;
        if self.path.len() > MAX_SETTINGS_ID_CHARS * MAX_SETTINGS_DEPTH {
            return Err(SettingsContractError::at(
                self.path.clone(),
                "settings field path is too long",
            ));
        }
        if self.path != parent_path && depth > 0 && !self.path.starts_with(parent_path) {
            return Err(SettingsContractError::at(
                self.path.clone(),
                "settings field path is not nested under its parent",
            ));
        }
        validate_text(&self.title, "settings field title", MAX_SETTINGS_TEXT_CHARS)?;
        validate_text(
            &self.description,
            "settings field description",
            MAX_SETTINGS_TEXT_CHARS,
        )?;
        self.constraints.validate(&self.kind, &self.path)?;
        if let Some(default) = &self.default {
            let bytes = serde_json::to_vec(default).map_err(|error| {
                SettingsContractError::at(
                    self.path.clone(),
                    agena_failure::diagnostic::format_error_chain_with_context(
                        "failed to encode the settings default value",
                        &error,
                    ),
                )
            })?;
            if bytes.len() > MAX_SETTINGS_DEFAULT_BYTES {
                return Err(SettingsContractError::at(
                    self.path.clone(),
                    "settings default is too large",
                ));
            }
        }

        match &self.kind {
            SettingsNodeKind::Choice { options } | SettingsNodeKind::MultiChoice { options } => {
                if options.is_empty() || options.len() > MAX_SETTINGS_OPTIONS {
                    return Err(SettingsContractError::at(
                        self.path.clone(),
                        format!("settings choice must contain 1..={MAX_SETTINGS_OPTIONS} options"),
                    ));
                }
                validate_options(options, &self.path)?;
            }
            SettingsNodeKind::Object { fields } => {
                if fields.len() > MAX_SETTINGS_CHILDREN {
                    return Err(SettingsContractError::at(
                        self.path.clone(),
                        format!("settings object exceeds the {MAX_SETTINGS_CHILDREN} field limit"),
                    ));
                }
                let mut ids = std::collections::BTreeSet::new();
                for field in fields {
                    if !ids.insert(field.id.clone()) {
                        return Err(SettingsContractError::at(
                            self.path.clone(),
                            format!("duplicate settings field id `{}`", field.id),
                        ));
                    }
                    field.validate_at(depth + 1, count, &self.path)?;
                }
            }
            SettingsNodeKind::List { item } | SettingsNodeKind::Record { value: item } => {
                item.validate_at(depth + 1, count, &self.path)?;
            }
            SettingsNodeKind::TaggedVariant {
                discriminator,
                variants,
            } => {
                validate_identifier(discriminator, "settings discriminator")?;
                if variants.is_empty() || variants.len() > MAX_SETTINGS_VARIANTS {
                    return Err(SettingsContractError::at(
                        self.path.clone(),
                        format!(
                            "settings variant must contain 1..={MAX_SETTINGS_VARIANTS} variants"
                        ),
                    ));
                }
                let mut ids = std::collections::BTreeSet::new();
                for variant in variants {
                    validate_identifier(&variant.id, "settings variant id")?;
                    validate_text(
                        &variant.title,
                        "settings variant title",
                        MAX_SETTINGS_TEXT_CHARS,
                    )?;
                    validate_text(
                        &variant.description,
                        "settings variant description",
                        MAX_SETTINGS_TEXT_CHARS,
                    )?;
                    if !ids.insert(variant.id.clone()) {
                        return Err(SettingsContractError::at(
                            self.path.clone(),
                            format!("duplicate settings variant id `{}`", variant.id),
                        ));
                    }
                    if variant.fields.len() > MAX_SETTINGS_CHILDREN {
                        return Err(SettingsContractError::at(
                            self.path.clone(),
                            format!(
                                "settings variant exceeds the {MAX_SETTINGS_CHILDREN} field limit"
                            ),
                        ));
                    }
                    let mut field_ids = std::collections::BTreeSet::new();
                    for field in &variant.fields {
                        if !field_ids.insert(field.id.clone()) {
                            return Err(SettingsContractError::at(
                                self.path.clone(),
                                format!("duplicate settings variant field id `{}`", field.id),
                            ));
                        }
                        field.validate_at(depth + 1, count, &self.path)?;
                    }
                }
            }
            SettingsNodeKind::Boolean
            | SettingsNodeKind::Text
            | SettingsNodeKind::SecretReference
            | SettingsNodeKind::Integer
            | SettingsNodeKind::Number
            | SettingsNodeKind::Path { .. }
            | SettingsNodeKind::Url
            | SettingsNodeKind::Duration
            | SettingsNodeKind::Json { .. } => {}
        }
        Ok(())
    }
}

/// Closed set of settings node types. No renderer receives JSON Schema
/// composition or traversal primitives.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum SettingsNodeKind {
    /// Boolean toggle (`true` / `false`).
    Boolean,
    /// Plain UTF-8 text string.
    Text,
    /// Reference identifier pointing to a host-managed secret.
    SecretReference,
    /// Signed 64-bit integer value.
    Integer,
    /// Finite floating-point numeric value.
    Number,
    /// Single-select choice from a closed list of [`SettingsOption`] values.
    Choice {
        /// Allowed selectable options (1..=[`MAX_SETTINGS_OPTIONS`]).
        options: Vec<SettingsOption>,
    },
    /// Multi-select array of values drawn from a closed [`SettingsOption`] list.
    MultiChoice {
        /// Allowed selectable options (1..=[`MAX_SETTINGS_OPTIONS`]).
        options: Vec<SettingsOption>,
    },
    /// Filesystem path string with an optional file/directory hint.
    Path {
        /// Expected filesystem entry kind for UI pickers and hints.
        #[serde(default)]
        path_kind: PathInputKind,
    },
    /// URL string value.
    Url,
    /// Duration string value.
    Duration,
    /// Closed record with a fixed list of named child fields.
    Object {
        /// Declared child fields (0..=[`MAX_SETTINGS_CHILDREN`]).
        fields: Vec<SettingsNode>,
    },
    /// Homogeneous array of items matching `item`.
    List {
        /// Schema node applied to each element of the array.
        item: Box<SettingsNode>,
    },
    /// Arbitrary string-keyed map whose values all match `value`.
    Record {
        /// Schema node applied to each entry's value.
        value: Box<SettingsNode>,
    },
    /// Internally tagged union discriminated by `discriminator`.
    TaggedVariant {
        /// Property name carrying the variant tag in serialized objects.
        discriminator: String,
        /// Allowed union variants (1..=[`MAX_SETTINGS_VARIANTS`]).
        variants: Vec<SettingsVariant>,
    },
    /// Explicit escape hatch for bounded JSON data. The field must be marked
    /// by the plugin author in the internal schema and carries hard limits.
    Json {
        /// Maximum UTF-8 serialized byte size allowed for the JSON value.
        max_bytes: u32,
        /// Maximum container nesting depth allowed for the JSON value.
        max_depth: u8,
    },
}

/// Filesystem entry kind hint for [`SettingsNodeKind::Path`] fields.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum PathInputKind {
    /// Either a file or a directory path is accepted.
    #[default]
    Any,
    /// Expects a regular file path.
    File,
    /// Expects a directory path.
    Directory,
}

/// One selectable option inside [`SettingsNodeKind::Choice`] or [`SettingsNodeKind::MultiChoice`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct SettingsOption {
    /// Stable machine identifier unique within the choice list.
    pub id: String,
    /// Human-readable option label.
    pub title: String,
    /// Optional explanatory copy for the option.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    /// Serialized JSON value persisted when this option is selected.
    pub value: Value,
}

/// One branch of a [`SettingsNodeKind::TaggedVariant`] union.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct SettingsVariant {
    /// Stable machine identifier unique within the variant list.
    pub id: String,
    /// Human-readable variant label.
    pub title: String,
    /// Optional explanatory copy for the variant.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    /// Exact JSON value matched against the parent's `discriminator` property.
    pub tag: Value,
    /// Child fields belonging to this variant.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<SettingsNode>,
}

/// Generic bounded constraints. The host interprets only constraints
/// appropriate for each node kind; unknown JSON Schema keywords never cross
/// this boundary.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(deny_unknown_fields)]
pub struct SettingsConstraints {
    /// Inclusive lower bound for numeric nodes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub minimum: Option<f64>,
    /// Inclusive upper bound for numeric nodes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub maximum: Option<f64>,
    /// Strict lower bound (`value > exclusive_minimum`) for numeric nodes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exclusive_minimum: Option<f64>,
    /// Strict upper bound (`value < exclusive_maximum`) for numeric nodes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exclusive_maximum: Option<f64>,
    /// Required step divisor for numeric nodes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub multiple_of: Option<f64>,
    /// Minimum Unicode scalar count for string-like nodes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_length: Option<u32>,
    /// Maximum Unicode scalar count for string-like nodes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_length: Option<u32>,
    /// Anchored or unanchored Rust-regex expression applied to text-like
    /// values. The contract validates it once when the manifest is loaded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pattern: Option<String>,
    /// Minimum element count for [`SettingsNodeKind::List`] nodes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_items: Option<u32>,
    /// Maximum element count for [`SettingsNodeKind::List`] nodes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_items: Option<u32>,
    /// Maximum key count for [`SettingsNodeKind::Object`] or [`SettingsNodeKind::Record`] nodes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_entries: Option<u32>,
}

impl SettingsConstraints {
    fn validate(&self, kind: &SettingsNodeKind, path: &str) -> Result<(), SettingsContractError> {
        for (label, value) in [
            ("minimum", self.minimum),
            ("maximum", self.maximum),
            ("exclusive_minimum", self.exclusive_minimum),
            ("exclusive_maximum", self.exclusive_maximum),
            ("multiple_of", self.multiple_of),
        ] {
            if value.is_some_and(|value| !value.is_finite()) {
                return Err(SettingsContractError::at(
                    path.to_string(),
                    format!("{label} must be finite"),
                ));
            }
        }
        if let (Some(min), Some(max)) = (self.minimum, self.maximum)
            && min > max
        {
            return Err(SettingsContractError::at(
                path.to_string(),
                "minimum must not exceed maximum",
            ));
        }
        if let (Some(min), Some(max)) = (self.min_length, self.max_length)
            && min > max
        {
            return Err(SettingsContractError::at(
                path.to_string(),
                "min_length must not exceed max_length",
            ));
        }
        if let (Some(min), Some(max)) = (self.min_items, self.max_items)
            && min > max
        {
            return Err(SettingsContractError::at(
                path.to_string(),
                "min_items must not exceed max_items",
            ));
        }
        if let Some(pattern) = &self.pattern {
            if pattern.chars().count() > MAX_SETTINGS_TEXT_CHARS {
                return Err(SettingsContractError::at(
                    path.to_string(),
                    "settings text pattern is too long",
                ));
            }
            regex::Regex::new(pattern).map_err(|error| {
                SettingsContractError::at(
                    path.to_string(),
                    format!("settings text pattern is invalid: {error}"),
                )
            })?;
        }
        match kind {
            SettingsNodeKind::Boolean
            | SettingsNodeKind::Choice { .. }
            | SettingsNodeKind::MultiChoice { .. }
            | SettingsNodeKind::TaggedVariant { .. } => {
                if self.minimum.is_some()
                    || self.maximum.is_some()
                    || self.exclusive_minimum.is_some()
                    || self.exclusive_maximum.is_some()
                    || self.multiple_of.is_some()
                    || self.min_length.is_some()
                    || self.max_length.is_some()
                    || self.pattern.is_some()
                {
                    return Err(SettingsContractError::at(
                        path.to_string(),
                        "numeric/text constraints are not valid for this settings node",
                    ));
                }
            }
            SettingsNodeKind::Text
            | SettingsNodeKind::SecretReference
            | SettingsNodeKind::Path { .. }
            | SettingsNodeKind::Url
            | SettingsNodeKind::Duration => {
                if self.minimum.is_some()
                    || self.maximum.is_some()
                    || self.exclusive_minimum.is_some()
                    || self.exclusive_maximum.is_some()
                    || self.multiple_of.is_some()
                {
                    return Err(SettingsContractError::at(
                        path.to_string(),
                        "numeric constraints are not valid for this settings node",
                    ));
                }
            }
            SettingsNodeKind::Integer | SettingsNodeKind::Number => {
                if self.min_length.is_some()
                    || self.max_length.is_some()
                    || self.pattern.is_some()
                    || self.min_items.is_some()
                    || self.max_items.is_some()
                    || self.max_entries.is_some()
                {
                    return Err(SettingsContractError::at(
                        path.to_string(),
                        "collection/text constraints are not valid for this numeric node",
                    ));
                }
            }
            SettingsNodeKind::Object { .. } => {
                if self.min_length.is_some()
                    || self.max_length.is_some()
                    || self.pattern.is_some()
                    || self.min_items.is_some()
                    || self.max_items.is_some()
                {
                    return Err(SettingsContractError::at(
                        path.to_string(),
                        "scalar/array constraints are not valid for an object",
                    ));
                }
            }
            SettingsNodeKind::List { .. } => {
                if self.min_length.is_some()
                    || self.max_length.is_some()
                    || self.pattern.is_some()
                    || self.max_entries.is_some()
                {
                    return Err(SettingsContractError::at(
                        path.to_string(),
                        "text/map constraints are not valid for a list",
                    ));
                }
            }
            SettingsNodeKind::Record { .. } => {
                if self.min_length.is_some()
                    || self.max_length.is_some()
                    || self.pattern.is_some()
                    || self.min_items.is_some()
                    || self.max_items.is_some()
                {
                    return Err(SettingsContractError::at(
                        path.to_string(),
                        "scalar/array constraints are not valid for a record",
                    ));
                }
            }
            SettingsNodeKind::Json { .. } => {
                if self.minimum.is_some()
                    || self.maximum.is_some()
                    || self.exclusive_minimum.is_some()
                    || self.exclusive_maximum.is_some()
                    || self.multiple_of.is_some()
                    || self.min_length.is_some()
                    || self.max_length.is_some()
                    || self.pattern.is_some()
                    || self.min_items.is_some()
                    || self.max_items.is_some()
                    || self.max_entries.is_some()
                {
                    return Err(SettingsContractError::at(
                        path.to_string(),
                        "generic constraints are not valid for a bounded JSON node",
                    ));
                }
            }
        }
        Ok(())
    }
}

/// Services exported and imported by one plugin instance. The manifest only
/// describes dependency seams; provider binding and invocation authority stay
/// with the host.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct PluginServiceDeclarations {
    /// Typed services provided by this plugin for host-routed consumers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exports: Vec<PluginServiceExport>,
    /// Typed services this plugin depends on from other plugins.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub imports: Vec<PluginServiceImport>,
}

impl PluginServiceDeclarations {
    /// Returns `true` when the plugin neither exports nor imports any services.
    pub fn is_empty(&self) -> bool {
        self.exports.is_empty() && self.imports.is_empty()
    }

    /// Validate all export/import entries, uniqueness, and method contracts.
    pub fn validate(&self) -> Result<(), ServiceDefinitionError> {
        if self.exports.len() > MAX_PLUGIN_SERVICES || self.imports.len() > MAX_PLUGIN_SERVICES {
            return Err(ServiceDefinitionError::new(format!(
                "plugin service declarations exceed the {MAX_PLUGIN_SERVICES} entry limit"
            )));
        }
        let mut exports = std::collections::BTreeSet::new();
        for export in &self.exports {
            export.validate()?;
            if !exports.insert((export.id.clone(), export.api_version)) {
                return Err(ServiceDefinitionError::new(format!(
                    "duplicate service export `{}` at API version {}",
                    export.id, export.api_version
                )));
            }
        }
        let mut imports = std::collections::BTreeSet::new();
        for import in &self.imports {
            import.validate()?;
            if !imports.insert((import.id.clone(), import.api_version)) {
                return Err(ServiceDefinitionError::new(format!(
                    "duplicate service import `{}` at API version {}",
                    import.id, import.api_version
                )));
            }
        }
        Ok(())
    }
}

/// Declaration of one versioned service interface exported by a plugin.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct PluginServiceExport {
    /// Stable service identifier (e.g. `"provider.auth"`).
    pub id: String,
    /// Positive integer API version for this service contract.
    pub api_version: u32,
    /// Closed method catalog. Cross-plugin service calls are never an ambient
    /// stringly-typed RPC surface: the host validates method input and output
    /// against these contracts on every transport.
    pub methods: Vec<PluginServiceMethod>,
}

impl PluginServiceExport {
    /// Create a new service export with an empty method list.
    pub fn new(id: impl Into<String>, api_version: u32) -> Self {
        Self {
            id: id.into(),
            api_version,
            methods: Vec::new(),
        }
    }

    /// Append a method contract to this service export.
    pub fn with_method(mut self, method: PluginServiceMethod) -> Self {
        self.methods.push(method);
        self
    }

    fn validate(&self) -> Result<(), ServiceDefinitionError> {
        validate_identifier(&self.id, "service id")
            .map_err(ServiceDefinitionError::from_contract)?;
        if self.api_version == 0 {
            return Err(ServiceDefinitionError::new(format!(
                "service export `{}` must use a positive API version",
                self.id
            )));
        }
        if self.methods.is_empty() {
            return Err(ServiceDefinitionError::new(format!(
                "service export `{}` API v{} must declare at least one method",
                self.id, self.api_version
            )));
        }
        if self.methods.len() > MAX_PLUGIN_SERVICES {
            return Err(ServiceDefinitionError::new(format!(
                "service export `{}` API v{} exceeds the {MAX_PLUGIN_SERVICES} method limit",
                self.id, self.api_version
            )));
        }
        let mut methods = std::collections::BTreeSet::new();
        for method in &self.methods {
            method.validate()?;
            if !methods.insert(method.id.clone()) {
                return Err(ServiceDefinitionError::new(format!(
                    "service export `{}` API v{} declares duplicate method `{}`",
                    self.id, self.api_version, method.id
                )));
            }
        }
        Ok(())
    }
}

/// One method within a [`PluginServiceExport`], paired with its input and output contracts.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct PluginServiceMethod {
    /// Stable method identifier unique within the service export.
    pub id: String,
    /// Contract enforced on incoming request payloads before reaching the provider.
    pub input: SettingsContract,
    /// Contract enforced on provider return payloads before reaching the consumer.
    pub output: SettingsContract,
}

impl PluginServiceMethod {
    /// Create a service method with explicit input and output [`SettingsContract`]s.
    pub fn new(id: impl Into<String>, input: SettingsContract, output: SettingsContract) -> Self {
        Self {
            id: id.into(),
            input,
            output,
        }
    }

    /// Create a service method whose input and output both use a bounded JSON escape hatch.
    pub fn bounded_json(id: impl Into<String>, max_bytes: u32, max_depth: u8) -> Self {
        let id = id.into();
        Self::new(
            id.clone(),
            SettingsContract::bounded_json("Service input", "", max_bytes, max_depth),
            SettingsContract::bounded_json("Service output", "", max_bytes, max_depth),
        )
    }

    fn validate(&self) -> Result<(), ServiceDefinitionError> {
        validate_identifier(&self.id, "service method")
            .map_err(ServiceDefinitionError::from_contract)?;
        self.input.validate().map_err(|error| {
            ServiceDefinitionError::new(format!(
                "service method `{}` has invalid input contract: {error}",
                self.id
            ))
        })?;
        self.output.validate().map_err(|error| {
            ServiceDefinitionError::new(format!(
                "service method `{}` has invalid output contract: {error}",
                self.id
            ))
        })?;
        Ok(())
    }
}

/// Declaration of a versioned service dependency imported by a consumer plugin.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PluginServiceImport {
    /// Stable service identifier requested from the host.
    pub id: String,
    /// Required positive integer API version.
    pub api_version: u32,
    /// When `true`, the consumer may still initialize if no provider is bound.
    #[serde(default)]
    pub optional: bool,
    /// Optional configured plugin id used to disambiguate multiple providers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
}

impl PluginServiceImport {
    /// Declare a required dependency on `id` at `api_version`.
    pub fn required(id: impl Into<String>, api_version: u32) -> Self {
        Self {
            id: id.into(),
            api_version,
            optional: false,
            provider: None,
        }
    }

    /// Declare an optional dependency on `id` at `api_version`.
    pub fn optional(id: impl Into<String>, api_version: u32) -> Self {
        Self {
            id: id.into(),
            api_version,
            optional: true,
            provider: None,
        }
    }

    /// Pin this import to a specific provider plugin identifier.
    pub fn from_provider(mut self, provider: impl Into<String>) -> Self {
        self.provider = Some(provider.into());
        self
    }

    fn validate(&self) -> Result<(), ServiceDefinitionError> {
        validate_identifier(&self.id, "service id")
            .map_err(ServiceDefinitionError::from_contract)?;
        if self.api_version == 0 {
            return Err(ServiceDefinitionError::new(format!(
                "service import `{}` must use a positive API version",
                self.id
            )));
        }
        if let Some(provider) = &self.provider {
            validate_identifier(provider, "service provider plugin id")
                .map_err(ServiceDefinitionError::from_contract)?;
        }
        Ok(())
    }
}

/// Invocation routed by the host from one declared consumer to its resolved
/// provider. Plugins cannot choose a provider at call time.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct PluginServiceInvokeInput {
    /// Target service identifier.
    pub service: String,
    /// Target positive integer API version.
    pub api_version: u32,
    /// Method identifier within the target service.
    pub method: String,
    /// JSON payload validated against the method's input contract.
    #[serde(default)]
    pub input: Value,
}

impl PluginServiceInvokeInput {
    /// Validate service identifier, method identifier, and positive API version.
    pub fn validate(&self) -> Result<(), ServiceDefinitionError> {
        validate_identifier(&self.service, "service id")
            .map_err(ServiceDefinitionError::from_contract)?;
        validate_identifier(&self.method, "service method")
            .map_err(ServiceDefinitionError::from_contract)?;
        if self.api_version == 0 {
            return Err(ServiceDefinitionError::new(
                "service invocation must use a positive API version",
            ));
        }
        Ok(())
    }
}

/// Host-routed response returned to a consumer after a provider handles a service call.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct PluginServiceInvokeOutput {
    /// Canonical plugin identifier of the resolved provider that handled the call.
    pub provider: String,
    /// JSON payload validated against the method's output contract.
    pub output: Value,
}

/// Server-owned executable target for a command.
///
/// `Client` is the one target the server never executes: the declaration is
/// published by the host so every client sees the same command table, but the
/// client that renders the palette runs the action itself. A client that does
/// not implement an action must drop the whole command rather than forward it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum CommandTarget {
    /// Run inside the client that renders the command palette. `action` is a
    /// stable identifier in that client's own action vocabulary; the client
    /// short-circuits locally and never sends the command to the server.
    Client { action: String },
    /// Run a handler on the owning plugin's transport.
    Method { handler: String },
    /// Run one of the owning plugin's tools on the normal execution path.
    Tool { tool: String },
}

/// Human-facing description of a command, mirroring `ToolDocs`'s role for
/// tools. `summary`/`help` carry literal strings for plugin authors;
/// `summary_key`/`help_key` carry localization keys for commands whose text
/// lives in a client's message catalog. Clients prefer the key and fall back
/// to the literal.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(default, deny_unknown_fields)]
pub struct CommandDocs {
    /// Short one-line summary literal for palette listings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// Optional message-catalog localization key for the summary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary_key: Option<String>,
    /// Detailed help text literal displayed when inspecting the command.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub help: Option<String>,
    /// Optional message-catalog localization key for the help text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub help_key: Option<String>,
    /// Argument usage line. When absent the macro derives it from the input
    /// contract, exactly as it does for tools.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<String>,
    /// Example invocations derived from the input contract at build time.
    /// JSON Schema itself never crosses the manifest boundary.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub examples: Vec<String>,
}

/// A command a host publishes to its clients: how to recognize it, what it
/// documents itself as, and what running it actually does.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct CommandDefinition {
    /// Stable command identifier unique within the owning plugin.
    pub id: String,
    /// Human-readable command title shown in the palette.
    pub title: String,
    /// Logical grouping label (e.g. `"Built-in"` or plugin group name).
    pub group: String,
    /// Optional secondary category label for palette filtering.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    /// The `/<name>` spelling a composer recognizes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slash: Option<String>,
    /// Additional bare single-word spellings that invoke this command.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
    /// Which conversation kinds this command is offered to.
    ///
    /// Absent means every kind, which is what an undeclared command means. A
    /// declaration that names only `project` never reaches a Bot palette, and
    /// the server refuses it when a Bot asks anyway. Several declarations may
    /// share one slash spelling only when their sets do not overlap, so a
    /// single name never resolves to two commands in one conversation.
    #[serde(
        default,
        skip_serializing_if = "agena_domain::ApplicableSessions::is_all"
    )]
    pub applies_to: agena_domain::ApplicableSessions,
    /// Human-facing summary, help, usage, and example strings.
    #[serde(default)]
    pub docs: CommandDocs,
    /// Input contract used to parse shorthand and validate structured arguments.
    pub input: SettingsContract,
    /// Execution target (client-local action, plugin method, or plugin tool).
    pub target: CommandTarget,
}

impl CommandDefinition {
    /// Every spelling a user may type to reach this command, lowercased and
    /// without the leading `/` of the slash spelling.
    pub fn invocation_names(&self) -> impl Iterator<Item = String> + '_ {
        command_invocation_names(self.slash.as_deref(), &self.aliases)
    }

    /// The name that makes this declaration and `other` ambiguous, if any.
    ///
    /// A user asks for one command by name, so two declarations may share a
    /// spelling only when the conversation kinds they serve do not overlap:
    /// `/new` may exist once for projects and once for Bots, but not twice for
    /// projects. Registration refuses the second declaration rather than
    /// letting catalog order decide which implementation runs.
    pub fn conflicting_name(&self, other: &Self) -> Option<String> {
        if !self.applies_to.overlaps(other.applies_to) {
            return None;
        }
        let other_names = other
            .invocation_names()
            .collect::<std::collections::BTreeSet<_>>();
        self.invocation_names()
            .find(|name| other_names.contains(name))
    }

    /// Validate the server-owned command definition before it is published
    /// in a manifest or catalog.
    pub fn validate(&self) -> Result<(), CommandDefinitionError> {
        validate_identifier(&self.id, "command id")
            .map_err(CommandDefinitionError::from_contract)?;
        validate_text(&self.title, "command title", MAX_COMMAND_TEXT_CHARS)
            .map_err(CommandDefinitionError::from_contract)?;
        if self.title.trim().is_empty() {
            return Err(CommandDefinitionError::new(
                "command title must not be empty",
            ));
        }
        for (label, text) in [
            ("command summary", self.docs.summary.as_ref()),
            ("command help", self.docs.help.as_ref()),
            ("command usage", self.docs.usage.as_ref()),
        ] {
            if let Some(text) = text {
                validate_text(text, label, MAX_COMMAND_TEXT_CHARS)
                    .map_err(CommandDefinitionError::from_contract)?;
            }
        }
        validate_text(&self.group, "command group", MAX_COMMAND_TEXT_CHARS)
            .map_err(CommandDefinitionError::from_contract)?;
        if self.group.trim().is_empty() {
            return Err(CommandDefinitionError::new(
                "command group must not be empty",
            ));
        }
        if let Some(category) = &self.category {
            validate_text(category, "command category", MAX_COMMAND_TEXT_CHARS)
                .map_err(CommandDefinitionError::from_contract)?;
        }
        if let Some(slash) = &self.slash {
            validate_command_slash(slash)?;
        }
        // An empty set is not "applies nowhere": it is a declaration that can
        // never be offered anywhere, which is always a mistake rather than an
        // intent. Refusing it keeps a typo from producing an invisible command.
        if self.applies_to.is_empty() {
            return Err(CommandDefinitionError::new(
                "a command must declare at least one applicable session kind",
            ));
        }
        for (label, key) in [
            ("command summary key", self.docs.summary_key.as_ref()),
            ("command help key", self.docs.help_key.as_ref()),
        ] {
            if let Some(key) = key {
                validate_message_key(key, label).map_err(CommandDefinitionError::from_contract)?;
            }
        }
        if self.docs.examples.len() > MAX_COMMAND_EXAMPLES {
            return Err(CommandDefinitionError::new(format!(
                "command has more than {MAX_COMMAND_EXAMPLES} examples"
            )));
        }
        for example in &self.docs.examples {
            validate_text(example, "command example", MAX_COMMAND_TEXT_CHARS)
                .map_err(CommandDefinitionError::from_contract)?;
        }
        if self.aliases.len() > MAX_COMMAND_ALIASES {
            return Err(CommandDefinitionError::new(format!(
                "command has more than {MAX_COMMAND_ALIASES} aliases"
            )));
        }
        let mut aliases = std::collections::BTreeSet::new();
        for alias in &self.aliases {
            validate_alias(alias, "command alias")
                .map_err(CommandDefinitionError::from_contract)?;
            if !aliases.insert(alias) || alias == &self.id {
                return Err(CommandDefinitionError::new(
                    "command aliases must be unique and must not equal the command id",
                ));
            }
        }
        // One declaration must not answer to two spellings it also lists
        // under another form: `/save` with alias `save`, or `Save` beside
        // `save`, would make the palette's own name ambiguous.
        let mut invocation_names = std::collections::BTreeSet::new();
        let spellings = self.invocation_names().collect::<Vec<_>>();
        for name in &spellings {
            if !invocation_names.insert(name.clone()) {
                return Err(CommandDefinitionError::new(format!(
                    "command slash and aliases must name each distinct spelling once; `{name}` is repeated"
                )));
            }
        }
        self.input.validate().map_err(|error| {
            CommandDefinitionError::new(agena_failure::diagnostic::format_error_chain_with_context(
                "invalid plugin command input contract",
                &error,
            ))
        })?;
        match &self.target {
            CommandTarget::Client { action } => {
                validate_identifier(action, "command client action")
                    .map_err(CommandDefinitionError::from_contract)?;
                // The server never executes a client target, so it must not
                // carry an input contract it cannot honor.
                if !self.input.accepts_only_empty_object() {
                    return Err(CommandDefinitionError::new(
                        "a client-targeted command must declare an empty input contract",
                    ));
                }
            }
            CommandTarget::Method { handler } | CommandTarget::Tool { tool: handler } => {
                validate_identifier(handler, "command target")
                    .map_err(CommandDefinitionError::from_contract)?;
            }
        }
        Ok(())
    }
}

/// Payload delivered to a plugin when invoking a declared command.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct CommandInvokeInput {
    /// Stable identifier of the command being invoked.
    pub command_id: String,
    /// Validated JSON arguments parsed against the command's input contract.
    #[serde(default)]
    pub input: Value,
    /// Active session identifier, if invoked within a conversation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<i64>,
    /// Associated tool or command call identifier, if tracked by the host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call_id: Option<i64>,
    /// Workspace root path for the active session, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_root: Option<String>,
    /// Slash spelling used to trigger the command, if invoked via slash syntax.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slash: Option<String>,
    /// Raw unparsed argument text typed by the user.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub raw: String,
}

/// Terminal outcome status of a command execution.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CommandStatus {
    /// The command completed normally.
    Succeeded,
    /// The command encountered an error during execution.
    Failed,
    /// Execution was cancelled before completion.
    Cancelled,
    /// The command cannot run in the current context or state.
    Unavailable,
    /// Additional user or host permission is required to proceed.
    PermissionRequired,
}

/// Structured diagnostic item attached to a [`CommandResult`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct CommandDiagnostic {
    /// Machine-readable diagnostic code.
    pub code: String,
    /// Human-readable diagnostic message.
    pub message: String,
    /// Optional settings-style path pinpointing the offending input field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// When `true`, renderers and logs must treat this diagnostic as sensitive.
    #[serde(default)]
    pub sensitive: bool,
}

/// The only effects a command result may request from a host surface. None
/// of these invoke a tool or another command; execution stays server-side.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum CommandHostEffect {
    /// Ask the host UI to navigate to an application route.
    Navigate { path: String },
    /// Ask the host UI to open an external URL.
    OpenUrl { url: String },
    /// Insert text into the user's prompt composer without submitting it.
    InsertPrompt { prompt: String },
    /// Request a UI refresh of the named plugin's surface contribution.
    RefreshPluginSurface { plugin_id: String },
}

/// Result of running a command.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct CommandResult {
    /// Terminal execution status.
    pub status: CommandStatus,
    /// Optional short heading for the result card.
    pub title: String,
    /// Concise one-line summary of what happened.
    pub summary: String,
    /// Optional extended prose or formatted detail body.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// Optional structured JSON payload returned by the command.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<Value>,
    /// Structured diagnostics (up to [`MAX_COMMAND_DIAGNOSTICS`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<CommandDiagnostic>,
    /// Hint indicating whether retrying the command may succeed.
    #[serde(default)]
    pub retryable: bool,
    /// Bounded host UI effects requested by the command (up to [`MAX_COMMAND_EFFECTS`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub effects: Vec<CommandHostEffect>,
}

impl CommandResult {
    /// Construct a [`CommandStatus::Succeeded`] result with the given summary.
    pub fn succeeded(summary: impl Into<String>) -> Self {
        Self {
            status: CommandStatus::Succeeded,
            title: String::new(),
            summary: summary.into(),
            detail: None,
            output: None,
            diagnostics: Vec::new(),
            retryable: false,
            effects: Vec::new(),
        }
    }

    /// Construct a [`CommandStatus::Failed`] result with the given summary.
    pub fn failed(summary: impl Into<String>) -> Self {
        let mut result = Self::succeeded(summary);
        result.status = CommandStatus::Failed;
        result
    }

    /// Construct a [`CommandStatus::Unavailable`] result with the given summary.
    pub fn unavailable(summary: impl Into<String>) -> Self {
        let mut result = Self::succeeded(summary);
        result.status = CommandStatus::Unavailable;
        result
    }

    /// Construct a [`CommandStatus::PermissionRequired`] result with the given summary.
    pub fn permission_required(summary: impl Into<String>) -> Self {
        let mut result = Self::succeeded(summary);
        result.status = CommandStatus::PermissionRequired;
        result
    }

    /// Set the display title for this command result.
    pub fn with_title(mut self, title: impl Into<String>) -> Self {
        self.title = title.into();
        self
    }

    /// Attach extended detail text to this command result.
    pub fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    /// Attach a structured JSON payload to this command result.
    pub fn with_output(mut self, output: Value) -> Self {
        self.output = Some(output);
        self
    }

    /// Append a [`CommandHostEffect`] to this command result.
    pub fn with_effect(mut self, effect: CommandHostEffect) -> Self {
        self.effects.push(effect);
        self
    }

    /// Validate text lengths, diagnostic count/fields, and effect count against contract limits.
    pub fn validate(&self) -> Result<(), CommandResultError> {
        if self.title.chars().count() > MAX_COMMAND_TEXT_CHARS
            || self.summary.chars().count() > MAX_COMMAND_TEXT_CHARS
            || self
                .detail
                .as_ref()
                .is_some_and(|v| v.chars().count() > MAX_COMMAND_TEXT_CHARS)
        {
            return Err(CommandResultError::new("command result text is too long"));
        }
        if self.diagnostics.len() > MAX_COMMAND_DIAGNOSTICS {
            return Err(CommandResultError::new("too many command diagnostics"));
        }
        if self.effects.len() > MAX_COMMAND_EFFECTS {
            return Err(CommandResultError::new("too many command effects"));
        }
        for diagnostic in &self.diagnostics {
            if diagnostic.code.trim().is_empty() || diagnostic.message.trim().is_empty() {
                return Err(CommandResultError::new(
                    "command diagnostics require code and message",
                ));
            }
        }
        Ok(())
    }
}

fn validate_options(options: &[SettingsOption], path: &str) -> Result<(), SettingsContractError> {
    let mut ids = std::collections::BTreeSet::new();
    for option in options {
        validate_identifier(&option.id, "settings option id")?;
        validate_text(
            &option.title,
            "settings option title",
            MAX_SETTINGS_TEXT_CHARS,
        )?;
        validate_text(
            &option.description,
            "settings option description",
            MAX_SETTINGS_TEXT_CHARS,
        )?;
        if !ids.insert(option.id.clone()) {
            return Err(SettingsContractError::at(
                path.to_string(),
                format!("duplicate settings option id `{}`", option.id),
            ));
        }
    }
    Ok(())
}

fn validate_identifier(value: &str, label: &str) -> Result<(), SettingsContractError> {
    if value.is_empty()
        || value.chars().count() > MAX_SETTINGS_ID_CHARS
        || value.trim() != value
        || value
            .chars()
            .any(|ch| !(ch.is_ascii_alphanumeric() || "._-".contains(ch)))
    {
        return Err(SettingsContractError::new(format!(
            "{label} `{value}` is not a stable identifier"
        )));
    }
    Ok(())
}

/// Slash-command aliases are typed by a user, not used as identifiers: the
/// built-in help command has answered to `?` for as long as it has answered to
/// `/help`. They still have to be a single bare token so a composer can match
/// them without a parser.
fn validate_alias(value: &str, label: &str) -> Result<(), SettingsContractError> {
    if value.is_empty()
        || value.chars().count() > MAX_SETTINGS_ID_CHARS
        || value.trim() != value
        || value.chars().any(char::is_whitespace)
    {
        return Err(SettingsContractError::new(format!(
            "{label} `{value}` is not a single-word alias"
        )));
    }
    Ok(())
}

fn validate_text(value: &str, label: &str, limit: usize) -> Result<(), SettingsContractError> {
    if value.chars().count() > limit {
        return Err(SettingsContractError::new(format!(
            "{label} exceeds {limit} characters"
        )));
    }
    Ok(())
}

/// Localization keys are looked up verbatim in the client's message catalog, so
/// they share the identifier grammar the catalogs already use.
fn validate_message_key(value: &str, label: &str) -> Result<(), SettingsContractError> {
    if value.is_empty()
        || value.chars().count() > MAX_SETTINGS_ID_CHARS
        || value
            .chars()
            .any(|ch| !(ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '-'))
    {
        return Err(SettingsContractError::new(format!(
            "{label} `{value}` is not a message key"
        )));
    }
    Ok(())
}

fn materialize_node_value(node: &SettingsNode) -> Value {
    match &node.kind {
        SettingsNodeKind::Object { fields } => {
            let mut object = serde_json::Map::new();
            for field in fields {
                if field.required || field.default.is_some() {
                    object.insert(field.id.clone(), materialize_node_value(field));
                }
            }
            if let Some(Value::Object(defaults)) = &node.default {
                for (key, value) in defaults {
                    object.insert(key.clone(), value.clone());
                }
            }
            Value::Object(object)
        }
        SettingsNodeKind::TaggedVariant {
            discriminator,
            variants,
        } => {
            if let Some(default) = &node.default {
                return default.clone();
            }
            let Some(variant) = variants.first() else {
                return Value::Object(Default::default());
            };
            let mut object =
                serde_json::Map::from_iter([(discriminator.clone(), variant.tag.clone())]);
            for field in &variant.fields {
                if field.required || field.default.is_some() {
                    object.insert(field.id.clone(), materialize_node_value(field));
                }
            }
            Value::Object(object)
        }
        _ => node.default.clone().unwrap_or_else(|| match &node.kind {
            SettingsNodeKind::Boolean => Value::Bool(false),
            SettingsNodeKind::Text
            | SettingsNodeKind::SecretReference
            | SettingsNodeKind::Path { .. }
            | SettingsNodeKind::Url
            | SettingsNodeKind::Duration => Value::String(String::new()),
            SettingsNodeKind::Integer => Value::Number(0.into()),
            SettingsNodeKind::Number => Value::Number(0.into()),
            SettingsNodeKind::Choice { options } => options
                .first()
                .map(|option| option.value.clone())
                .unwrap_or(Value::Null),
            SettingsNodeKind::MultiChoice { .. } | SettingsNodeKind::List { .. } => {
                Value::Array(Vec::new())
            }
            SettingsNodeKind::Record { .. } => Value::Object(Default::default()),
            SettingsNodeKind::Json { .. } => Value::Null,
            SettingsNodeKind::Object { .. } | SettingsNodeKind::TaggedVariant { .. } => {
                unreachable!("container nodes are materialized above")
            }
        }),
    }
}

fn parse_node_literal(node: &SettingsNode, raw: &str) -> Result<Value, SettingsValueError> {
    if let Ok(value) = serde_json::from_str::<Value>(raw)
        && validate_value_at(node, &value, node.path.as_str()).is_ok()
    {
        return Ok(value);
    }

    let value = match &node.kind {
        SettingsNodeKind::Boolean => match raw.to_ascii_lowercase().as_str() {
            "true" | "on" | "yes" | "1" => Value::Bool(true),
            "false" | "off" | "no" | "0" => Value::Bool(false),
            _ => {
                return Err(SettingsValueError::at(
                    node.path.clone(),
                    format!("`{raw}` is not a boolean"),
                ));
            }
        },
        SettingsNodeKind::Integer => Value::Number(
            raw.parse::<i64>()
                .map_err(|_| {
                    SettingsValueError::at(node.path.clone(), format!("`{raw}` is not an integer"))
                })?
                .into(),
        ),
        SettingsNodeKind::Number => {
            let number = raw.parse::<f64>().map_err(|_| {
                SettingsValueError::at(node.path.clone(), format!("`{raw}` is not a number"))
            })?;
            Value::Number(serde_json::Number::from_f64(number).ok_or_else(|| {
                SettingsValueError::at(node.path.clone(), "number must be finite")
            })?)
        }
        SettingsNodeKind::Text
        | SettingsNodeKind::SecretReference
        | SettingsNodeKind::Path { .. }
        | SettingsNodeKind::Url
        | SettingsNodeKind::Duration => Value::String(raw.to_string()),
        SettingsNodeKind::Choice { options } => options
            .iter()
            .find(|option| {
                option.id.eq_ignore_ascii_case(raw)
                    || option.title.eq_ignore_ascii_case(raw)
                    || option.value.as_str().is_some_and(|value| value == raw)
            })
            .map(|option| option.value.clone())
            .ok_or_else(|| {
                SettingsValueError::at(
                    node.path.clone(),
                    format!("`{raw}` is not a declared choice"),
                )
            })?,
        SettingsNodeKind::MultiChoice { options } => {
            let mut values = Vec::new();
            for item in raw
                .split(',')
                .map(str::trim)
                .filter(|item| !item.is_empty())
            {
                let value = options
                    .iter()
                    .find(|option| {
                        option.id.eq_ignore_ascii_case(item)
                            || option.title.eq_ignore_ascii_case(item)
                            || option.value.as_str().is_some_and(|value| value == item)
                    })
                    .map(|option| option.value.clone())
                    .ok_or_else(|| {
                        SettingsValueError::at(
                            node.path.clone(),
                            format!("`{item}` is not a declared choice"),
                        )
                    })?;
                values.push(value);
            }
            Value::Array(values)
        }
        SettingsNodeKind::Object { .. }
        | SettingsNodeKind::List { .. }
        | SettingsNodeKind::Record { .. }
        | SettingsNodeKind::TaggedVariant { .. }
        | SettingsNodeKind::Json { .. } => {
            return Err(SettingsValueError::at(
                node.path.clone(),
                "complex input must be provided as JSON",
            ));
        }
    };
    validate_value_at(node, &value, node.path.as_str())?;
    Ok(value)
}

fn validate_value_at(
    node: &SettingsNode,
    value: &Value,
    path: &str,
) -> Result<(), SettingsValueError> {
    if value.is_null() && !node.required {
        return Ok(());
    }
    let path = if path.is_empty() {
        node.path.as_str()
    } else {
        path
    };
    match &node.kind {
        SettingsNodeKind::Boolean => require_type(value, ValueType::Boolean, path)?,
        SettingsNodeKind::Text
        | SettingsNodeKind::SecretReference
        | SettingsNodeKind::Path { .. }
        | SettingsNodeKind::Url
        | SettingsNodeKind::Duration => require_type(value, ValueType::String, path)?,
        SettingsNodeKind::Integer => {
            let number = value
                .as_i64()
                .ok_or_else(|| SettingsValueError::at(path, "expected integer"))?;
            validate_number_constraints(&node.constraints, number as f64, path)?;
        }
        SettingsNodeKind::Number => {
            let number = value
                .as_f64()
                .ok_or_else(|| SettingsValueError::at(path, "expected number"))?;
            validate_number_constraints(&node.constraints, number, path)?;
        }
        SettingsNodeKind::Choice { options } => {
            if !options.iter().any(|option| option.value == *value) {
                return Err(SettingsValueError::at(
                    path,
                    "value is not one of the declared choices",
                ));
            }
        }
        SettingsNodeKind::MultiChoice { options } => {
            let values = value
                .as_array()
                .ok_or_else(|| SettingsValueError::at(path, "expected array"))?;
            if values.len() > MAX_SETTINGS_OPTIONS {
                return Err(SettingsValueError::at(path, "too many selected choices"));
            }
            for selected in values {
                if !options.iter().any(|option| option.value == *selected) {
                    return Err(SettingsValueError::at(
                        path,
                        "value is not one of the declared choices",
                    ));
                }
            }
        }
        SettingsNodeKind::Object { fields } => {
            let object = value
                .as_object()
                .ok_or_else(|| SettingsValueError::at(path, "expected object"))?;
            for field in fields {
                let child_path = join_path(path, &field.id);
                match object.get(&field.id) {
                    Some(value) => validate_value_at(field, value, &child_path)?,
                    None if field.required => {
                        return Err(SettingsValueError::at(
                            child_path,
                            "required field is missing",
                        ));
                    }
                    None => {}
                }
            }
            if object
                .keys()
                .any(|key| !fields.iter().any(|field| field.id == *key))
            {
                return Err(SettingsValueError::at(
                    path,
                    "object contains an undeclared field",
                ));
            }
            validate_object_entry_count(
                &node.constraints,
                object.len(),
                path,
                "object contains too many entries",
            )?;
        }
        SettingsNodeKind::List { item } => {
            let values = value
                .as_array()
                .ok_or_else(|| SettingsValueError::at(path, "expected array"))?;
            validate_collection_constraints(&node.constraints, values.len(), path)?;
            for (index, value) in values.iter().enumerate() {
                validate_value_at(item, value, &format!("{path}/{index}"))?;
            }
        }
        SettingsNodeKind::Record { value: item } => {
            let object = value
                .as_object()
                .ok_or_else(|| SettingsValueError::at(path, "expected object"))?;
            validate_object_entry_count(
                &node.constraints,
                object.len(),
                path,
                "record contains too many entries",
            )?;
            for (key, value) in object {
                validate_value_at(item, value, &join_path(path, key))?;
            }
        }
        SettingsNodeKind::TaggedVariant {
            discriminator,
            variants,
        } => {
            let object = value
                .as_object()
                .ok_or_else(|| SettingsValueError::at(path, "expected object"))?;
            let tag = object
                .get(discriminator)
                .ok_or_else(|| SettingsValueError::at(path, "variant discriminator is missing"))?;
            let variant = variants
                .iter()
                .find(|variant| variant.tag == *tag)
                .ok_or_else(|| SettingsValueError::at(path, "unknown variant discriminator"))?;
            for field in &variant.fields {
                let child_path = join_path(path, &field.id);
                match object.get(&field.id) {
                    Some(value) => validate_value_at(field, value, &child_path)?,
                    None if field.required => {
                        return Err(SettingsValueError::at(
                            child_path,
                            "required variant field is missing",
                        ));
                    }
                    None => {}
                }
            }
        }
        SettingsNodeKind::Json {
            max_bytes,
            max_depth,
        } => {
            let bytes = serde_json::to_vec(value).map_err(|error| {
                SettingsValueError::at(
                    path,
                    agena_failure::diagnostic::format_error_chain_with_context(
                        "failed to encode the bounded JSON settings value",
                        &error,
                    ),
                )
            })?;
            if bytes.len() > *max_bytes as usize || json_depth(value) > *max_depth as usize {
                return Err(SettingsValueError::at(
                    path,
                    "bounded JSON value exceeds its limits",
                ));
            }
        }
    }
    if let Some(length) = value.as_str().map(str::chars).map(Iterator::count) {
        if node
            .constraints
            .min_length
            .is_some_and(|min| length < min as usize)
            || node
                .constraints
                .max_length
                .is_some_and(|max| length > max as usize)
        {
            return Err(SettingsValueError::at(
                path,
                "text length is outside the declared bounds",
            ));
        }
        if let Some(pattern) = &node.constraints.pattern {
            let regex = regex::Regex::new(pattern).map_err(|error| {
                SettingsValueError::at(path, format!("invalid text pattern: {error}"))
            })?;
            if !regex.is_match(value.as_str().expect("length came from string")) {
                return Err(SettingsValueError::at(
                    path,
                    "text does not match the declared pattern",
                ));
            }
        }
    }
    Ok(())
}

fn require_type(value: &Value, expected: ValueType, path: &str) -> Result<(), SettingsValueError> {
    let matches = match expected {
        ValueType::Boolean => value.is_boolean(),
        ValueType::String => value.is_string(),
    };
    if matches {
        Ok(())
    } else {
        Err(SettingsValueError::at(
            path,
            format!("expected {}", expected.label()),
        ))
    }
}

enum ValueType {
    Boolean,
    String,
}

impl ValueType {
    fn label(&self) -> &'static str {
        match self {
            Self::Boolean => "boolean",
            Self::String => "string",
        }
    }
}

fn validate_number_constraints(
    constraints: &SettingsConstraints,
    value: f64,
    path: &str,
) -> Result<(), SettingsValueError> {
    if constraints.minimum.is_some_and(|min| value < min)
        || constraints.maximum.is_some_and(|max| value > max)
        || constraints
            .exclusive_minimum
            .is_some_and(|min| value <= min)
        || constraints
            .exclusive_maximum
            .is_some_and(|max| value >= max)
    {
        return Err(SettingsValueError::at(
            path,
            "number is outside the declared bounds",
        ));
    }
    if let Some(multiple) = constraints.multiple_of
        && multiple > 0.0
        && ((value / multiple).round() - value / multiple).abs() > f64::EPSILON * 16.0
    {
        return Err(SettingsValueError::at(
            path,
            "number is not a declared multiple",
        ));
    }
    Ok(())
}

fn validate_object_entry_count(
    constraints: &SettingsConstraints,
    length: usize,
    path: &str,
    overflow_message: &'static str,
) -> Result<(), SettingsValueError> {
    if constraints
        .max_entries
        .is_some_and(|max| length > max as usize)
    {
        return Err(SettingsValueError::at(path, overflow_message));
    }
    Ok(())
}

fn validate_collection_constraints(
    constraints: &SettingsConstraints,
    length: usize,
    path: &str,
) -> Result<(), SettingsValueError> {
    if constraints
        .min_items
        .is_some_and(|min| length < min as usize)
        || constraints
            .max_items
            .is_some_and(|max| length > max as usize)
    {
        return Err(SettingsValueError::at(
            path,
            "collection length is outside the declared bounds",
        ));
    }
    Ok(())
}

fn join_path(parent: &str, child: &str) -> String {
    format!("{parent}/{}", child.replace('~', "~0").replace('/', "~1"))
}

fn json_depth(value: &Value) -> usize {
    match value {
        Value::Array(values) => values.iter().map(json_depth).max().unwrap_or(0) + 1,
        Value::Object(values) => values.values().map(json_depth).max().unwrap_or(0) + 1,
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => 0,
    }
}

/// Validation error produced when a [`SettingsContract`] definition violates schema bounds or rules.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsContractError {
    /// Optional node path where the contract violation occurred.
    pub path: Option<String>,
    /// Human-readable description of the contract violation.
    pub message: String,
}

impl SettingsContractError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            path: None,
            message: message.into(),
        }
    }

    fn at(path: String, message: impl Into<String>) -> Self {
        Self {
            path: (!path.is_empty()).then_some(path),
            message: message.into(),
        }
    }
}

impl fmt::Display for SettingsContractError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(path) = &self.path {
            write!(f, "{path}: {}", self.message)
        } else {
            f.write_str(&self.message)
        }
    }
}

impl std::error::Error for SettingsContractError {}

/// Validation or shorthand-parsing error for a JSON value checked against a [`SettingsContract`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsValueError {
    /// Optional JSON-pointer-like path to the invalid value.
    pub path: Option<String>,
    /// Human-readable description of the value violation.
    pub message: String,
}

impl SettingsValueError {
    fn at(path: impl Into<String>, message: impl Into<String>) -> Self {
        let path = path.into();
        Self {
            path: (!path.is_empty()).then_some(path),
            message: message.into(),
        }
    }
}

impl fmt::Display for SettingsValueError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(path) = &self.path {
            write!(f, "{path}: {}", self.message)
        } else {
            f.write_str(&self.message)
        }
    }
}

impl std::error::Error for SettingsValueError {}

/// Validation error produced by [`CommandResult::validate`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandResultError {
    /// Human-readable description of the result contract violation.
    pub message: String,
}

/// Validation error produced by [`CommandDefinition::validate`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandDefinitionError {
    /// Human-readable description of the command definition violation.
    pub message: String,
}

/// Validation error produced by service export, import, or invocation contract checks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceDefinitionError {
    /// Human-readable description of the service contract violation.
    pub message: String,
}

impl ServiceDefinitionError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }

    fn from_contract(error: SettingsContractError) -> Self {
        Self::new(error.to_string())
    }
}

impl fmt::Display for ServiceDefinitionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ServiceDefinitionError {}

impl CommandDefinitionError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }

    fn from_contract(error: SettingsContractError) -> Self {
        Self::new(error.to_string())
    }
}

impl fmt::Display for CommandDefinitionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for CommandDefinitionError {}

impl CommandResultError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for CommandResultError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for CommandResultError {}

#[cfg(test)]
mod entry_limit_contract_tests {
    use super::*;
    use serde_json::json;

    fn object_kind() -> Value {
        json!({
            "kind": "object",
            "fields": [
                {"id": "first", "path": "/options/first", "title": "First", "kind": "text"},
                {"id": "second", "path": "/options/second", "title": "Second", "kind": "text"}
            ]
        })
    }

    fn record_kind() -> Value {
        json!({
            "kind": "record",
            "value": {
                "id": "entry", "path": "/options/*", "title": "Entry",
                "required": true, "kind": "text"
            }
        })
    }

    fn map_contract(mut kind: Value, max_entries: Option<u32>) -> SettingsContract {
        kind["id"] = json!("options");
        kind["path"] = json!("/options");
        kind["title"] = json!("Options");
        kind["required"] = json!(true);
        if let Some(max_entries) = max_entries {
            kind["constraints"] = json!({"max_entries": max_entries});
        }
        serde_json::from_value(json!({
            "version": 1,
            "root": {
                "id": "root", "path": "", "title": "Settings", "required": true,
                "kind": "object", "fields": [kind]
            }
        }))
        .expect("existing v1 settings contract")
    }

    #[test]
    fn object_max_entries_counts_present_fields_and_preserves_closed_shape() {
        let contract = map_contract(object_kind(), Some(1));
        contract.validate().expect("Object permits max_entries");
        contract.validate_value(&json!({"options": {}})).unwrap();
        contract
            .validate_value(&json!({"options": {"first": "one"}}))
            .unwrap();
        let error = contract
            .validate_value(&json!({"options": {"first": "one", "second": "two"}}))
            .unwrap_err();
        assert_eq!(error.path.as_deref(), Some("/options"));
        assert_eq!(error.message, "object contains too many entries");

        let unknown = contract
            .validate_value(&json!({"options": {"first": "one", "unknown": "two"}}))
            .unwrap_err();
        assert_eq!(unknown.path.as_deref(), Some("/options"));
        assert_eq!(unknown.message, "object contains an undeclared field");

        let child = contract
            .validate_value(&json!({"options": {"first": false}}))
            .unwrap_err();
        assert_eq!(child.path.as_deref(), Some("/options/first"));
        assert_eq!(child.message, "expected string");
    }

    #[test]
    fn record_max_entries_preserves_overflow_and_member_errors() {
        let contract = map_contract(record_kind(), Some(1));
        contract.validate().expect("Record permits max_entries");
        contract.validate_value(&json!({"options": {}})).unwrap();
        contract
            .validate_value(&json!({"options": {"arbitrary": "one"}}))
            .unwrap();
        let error = contract
            .validate_value(&json!({"options": {"first": "one", "second": false}}))
            .unwrap_err();
        assert_eq!(error.path.as_deref(), Some("/options"));
        assert_eq!(error.message, "record contains too many entries");
        assert_eq!(
            error.to_string(),
            "/options: record contains too many entries"
        );

        let child = contract
            .validate_value(&json!({"options": {"a/b~c": false}}))
            .unwrap_err();
        assert_eq!(child.path.as_deref(), Some("/options/a~1b~0c"));
        assert_eq!(child.message, "expected string");
    }

    #[test]
    fn zero_entry_limits_and_missing_v1_limits_keep_their_wire_semantics() {
        for kind in [object_kind(), record_kind()] {
            let zero = map_contract(kind.clone(), Some(0));
            zero.validate_value(&json!({"options": {}})).unwrap();
            assert!(
                zero.validate_value(&json!({"options": {"first": "one"}}))
                    .is_err()
            );

            // This input omits constraints entirely, as existing v1 manifests may do.
            let unbounded = map_contract(kind, None);
            unbounded
                .validate_value(&json!({"options": {"first": "one", "second": "two"}}))
                .unwrap();
            let wire = serde_json::to_value(&unbounded).unwrap();
            assert_eq!(wire["version"], 1);
            assert_eq!(wire["root"]["fields"][0]["constraints"], json!({}));
            assert_eq!(
                serde_json::from_value::<SettingsContract>(wire).unwrap(),
                unbounded
            );
        }
        let empty: SettingsConstraints = serde_json::from_value(json!({})).unwrap();
        assert_eq!(empty, SettingsConstraints::default());
        assert_eq!(serde_json::to_value(empty).unwrap(), json!({}));
    }
}

#[cfg(test)]
mod command_session_scope_tests {
    use super::*;
    use agena_domain::ApplicableSessions;

    fn command(
        id: &str,
        slash: Option<&str>,
        aliases: &[&str],
        applies_to: ApplicableSessions,
    ) -> CommandDefinition {
        CommandDefinition {
            id: id.to_string(),
            title: id.to_string(),
            group: "Built-in".to_string(),
            category: None,
            slash: slash.map(str::to_string),
            aliases: aliases.iter().map(|alias| (*alias).to_string()).collect(),
            applies_to,
            docs: CommandDocs::default(),
            input: SettingsContract::empty_object("No input", ""),
            target: CommandTarget::Client {
                action: "help".to_string(),
            },
        }
    }

    #[test]
    fn an_empty_applicability_set_is_refused() {
        let error = command("new", Some("/new"), &[], ApplicableSessions::none())
            .validate()
            .unwrap_err();
        assert!(error.to_string().contains("at least one applicable"));
    }

    #[test]
    fn one_declaration_must_not_repeat_its_own_spelling() {
        let error = command("new", Some("/new"), &["New"], ApplicableSessions::all())
            .validate()
            .unwrap_err();
        assert!(error.to_string().contains("`new` is repeated"), "{error}");
    }

    #[test]
    fn two_declarations_may_share_a_name_only_without_overlap() {
        let project = command("new", Some("/new"), &[], ApplicableSessions::project());
        let bot = command("new-bot", Some("/new"), &[], ApplicableSessions::bot());
        assert_eq!(project.conflicting_name(&bot), None);
        assert_eq!(bot.conflicting_name(&project), None);

        let also_project = command("new-2", Some("/new"), &[], ApplicableSessions::project());
        assert_eq!(project.conflicting_name(&also_project), Some("new".into()));

        // An undeclared command serves both kinds, so it cannot share a name
        // with anything that also serves either of them.
        let everywhere = command(
            "new-everywhere",
            Some("/new"),
            &[],
            ApplicableSessions::all(),
        );
        assert_eq!(everywhere.conflicting_name(&bot), Some("new".into()));
        assert_eq!(project.conflicting_name(&everywhere), Some("new".into()));
    }

    #[test]
    fn aliases_participate_in_the_conflict() {
        let project = command("new", Some("/new"), &[], ApplicableSessions::project());
        let bot = command("start", Some("/start"), &["new"], ApplicableSessions::bot());
        // Different kinds: an alias and a slash may share one spelling.
        assert_eq!(bot.conflicting_name(&project), None);

        let also_bot = command("other", Some("/other"), &["new"], ApplicableSessions::bot());
        assert_eq!(bot.conflicting_name(&also_bot), Some("new".into()));
    }
}
