use serde::{Deserialize, Serialize};

/// Stable identifier of an activity kind used by transcript expansion
/// settings and the dynamic settings catalog.
pub type ActivityKindId = String;

/// Origin of an activity kind in the catalog.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
#[allow(clippy::module_name_repetitions)]
pub enum ActivityKindCategory {
    /// Part of the built-in catalog every install exposes.
    Builtin,
    /// Declared by a plugin manifest.
    Plugin,
}

/// A discoverable activity kind shown in settings and used to compute the
/// default transcript expansion for activities of that kind.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
#[allow(clippy::module_name_repetitions)]
pub struct ActivityKind {
    /// Stable id such as `reasoning` or a plugin-declared kind id.
    pub id: String,
    pub category: ActivityKindCategory,
    /// Display label. Built-in kinds use stable English labels; hosts
    /// localize them via i18n keys derived from `id` when available.
    pub label: String,
}

/// Built-in reasoning kind id.
pub const ACTIVITY_KIND_REASONING: &str = "reasoning";
/// Built-in operation kind id.
pub const ACTIVITY_KIND_OPERATION: &str = "operation";
/// Built-in resource kind id.
pub const ACTIVITY_KIND_RESOURCE: &str = "resource";
/// Built-in skill reference kind id.
pub const ACTIVITY_KIND_SKILL_REFERENCE: &str = "skill_reference";
/// Built-in interaction kind id.
pub const ACTIVITY_KIND_INTERACTION: &str = "interaction";
/// Built-in hook kind id.
pub const ACTIVITY_KIND_HOOK: &str = "hook";
/// Built-in error kind id.
pub const ACTIVITY_KIND_ERROR: &str = "error";
/// Built-in notice kind id.
pub const ACTIVITY_KIND_NOTICE: &str = "notice";
/// Built-in text kind id.
pub const ACTIVITY_KIND_TEXT: &str = "text";

const BUILTIN_KINDS: &[(&str, &str)] = &[
    (ACTIVITY_KIND_REASONING, "Reasoning"),
    (ACTIVITY_KIND_OPERATION, "Operation"),
    (ACTIVITY_KIND_RESOURCE, "Resource"),
    (ACTIVITY_KIND_SKILL_REFERENCE, "Skill reference"),
    (ACTIVITY_KIND_INTERACTION, "Interaction"),
    (ACTIVITY_KIND_HOOK, "Hook"),
    (ACTIVITY_KIND_ERROR, "Error"),
    (ACTIVITY_KIND_NOTICE, "Notice"),
    (ACTIVITY_KIND_TEXT, "Text"),
];

/// The nine built-in activity kinds every install exposes.
pub fn builtin_activity_kinds() -> Vec<ActivityKind> {
    BUILTIN_KINDS
        .iter()
        .map(|&(id, label)| ActivityKind {
            id: id.to_owned(),
            category: ActivityKindCategory::Builtin,
            label: label.to_owned(),
        })
        .collect()
}

/// Built-in default expansion overrides applied before user configuration:
/// reasoning expands by default; every other kind follows the global
/// transcript default.
pub fn builtin_activity_kind_defaults() -> Vec<(String, bool)> {
    vec![(ACTIVITY_KIND_REASONING.to_owned(), true)]
}
