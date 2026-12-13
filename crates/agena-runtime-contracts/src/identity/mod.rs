//! Agena's built-in system prompt catalog.
//!
//! The catalog supplies shared instructions in their default order. Session
//! relationship instructions are assembled from the current session.

use agena_domain::SessionRelationKind;
use agena_prompt_layers::{
    BuiltinPrompt, BuiltinPromptWhen, FragmentId, PromptFragment, PromptResolution, PromptScope,
    ResolvedFragment,
};

/// Canonical agent identifier for the built-in Agena assistant.
pub const AGENA_AGENT_ID: &str = "agena";

/// Detailed Git reference available to callers that need it.
pub const AGENA_GIT_WORKFLOW_PROMPT: &str = include_str!("git_workflow.md");

const TOOL_PROTOCOL_ID: &str = "agena.system.tools";
const COMMUNICATION_ID: &str = "agena.system.communication";
const RICH_OUTPUT_ID: &str = "agena.system.rich-output";
const RICH_OUTPUT_PROMPT: &str = include_str!("rich_output.md");
const INLINE_UI_HEADING: &str = "## Inline Generative UI";

struct PromptSpec {
    id: &'static str,
    title: &'static str,
    when: BuiltinPromptWhen,
    aliases: &'static [&'static str],
    sections: &'static [(BuiltinPromptWhen, &'static str)],
}

fn applies(when: BuiltinPromptWhen, relation: SessionRelationKind, tools_enabled: bool) -> bool {
    match when {
        BuiltinPromptWhen::Always => true,
        BuiltinPromptWhen::UserFacing => !relation.is_subagent(),
        BuiltinPromptWhen::Subagent => relation.is_subagent(),
        BuiltinPromptWhen::Tools => tools_enabled,
        BuiltinPromptWhen::UserFacingTools => tools_enabled && !relation.is_subagent(),
    }
}

use BuiltinPromptWhen::{Always, UserFacing, UserFacingTools};

fn split_rich_output_prompt() -> (&'static str, &'static str) {
    let marker = "\n## Inline Generative UI\n";
    let index = RICH_OUTPUT_PROMPT
        .find(marker)
        .expect("rich_output.md must contain `## Inline Generative UI` heading");
    let head = RICH_OUTPUT_PROMPT[..index].trim();
    let tail = RICH_OUTPUT_PROMPT[index + 1..].trim();
    debug_assert!(tail.starts_with(INLINE_UI_HEADING));
    (head, tail)
}

/// Return the Agena-native web preview guidance (`# Rich output and previews` +
/// `## Inline web previews`) shared by user-facing sessions.
pub fn rich_output_web_previews_prompt() -> &'static str {
    split_rich_output_prompt().0
}

const BUILTIN_PROMPTS: &[PromptSpec] = &[
    PromptSpec {
        id: "agena.system.identity",
        title: "Assistant identity and shared rules",
        when: Always,
        aliases: &[
            "agena.system.evidence",
            "agena.system.authorization",
            "agena.system.context",
            "agena.system.conversation",
            "agena.system.delegation",
        ],
        sections: &[
            (Always, include_str!("identity.md")),
            (Always, include_str!("evidence.md")),
            (Always, include_str!("authorization.md")),
            (Always, include_str!("context.md")),
        ],
    },
    PromptSpec {
        id: TOOL_PROTOCOL_ID,
        title: "Tool protocol",
        when: Always,
        aliases: &[],
        sections: &[(Always, include_str!("tools.md"))],
    },
    PromptSpec {
        id: COMMUNICATION_ID,
        title: "Communication and delivery",
        when: Always,
        aliases: &["agena.system.markdown"],
        sections: &[(Always, include_str!("communication.md"))],
    },
    PromptSpec {
        id: RICH_OUTPUT_ID,
        title: "Rich output and inline UI",
        when: UserFacing,
        aliases: &[],
        sections: &[],
    },
];

/// Prompt fragment ID for the reusable investigation and evidence profile.
pub const INVESTIGATION_PROMPT_ID: &str = "agena.profile.investigation";
/// Prompt fragment ID for the reusable implementation and verification profile.
pub const IMPLEMENTATION_PROMPT_ID: &str = "agena.profile.implementation";
/// Prompt fragment ID for the reusable read-only work profile.
pub const READ_ONLY_PROMPT_ID: &str = "agena.profile.read-only";
/// Prompt fragment ID for the reusable planning and acceptance-criteria profile.
pub const PLANNING_PROMPT_ID: &str = "agena.profile.planning";
/// Prompt fragment ID for the reusable verification and evidence profile.
pub const VERIFICATION_PROMPT_ID: &str = "agena.profile.verification";

const REUSABLE_PROMPTS: &[(&str, &str, &str)] = &[
    (
        INVESTIGATION_PROMPT_ID,
        "Investigation and evidence",
        include_str!("investigation.md"),
    ),
    (
        IMPLEMENTATION_PROMPT_ID,
        "Implementation and verification",
        include_str!("implementation.md"),
    ),
    (
        READ_ONLY_PROMPT_ID,
        "Read-only work",
        include_str!("read_only.md"),
    ),
    (
        PLANNING_PROMPT_ID,
        "Planning and acceptance criteria",
        include_str!("planning.md"),
    ),
    (
        VERIFICATION_PROMPT_ID,
        "Verification and evidence",
        include_str!("verification.md"),
    ),
];

fn fragment_id(id: &str) -> FragmentId {
    FragmentId::parse(id).expect("valid built-in prompt ID")
}

/// Resolve a built-in prompt ID or legacy alias to its canonical fragment ID.
pub fn canonical_builtin_prompt_id(id: &FragmentId) -> Option<&'static str> {
    BUILTIN_PROMPTS
        .iter()
        .find(|spec| spec.id == id.as_str() || spec.aliases.contains(&id.as_str()))
        .map(|spec| spec.id)
}

/// Return `true` when `id` matches any built-in prompt ID or alias.
pub fn is_builtin_prompt(id: &FragmentId) -> bool {
    canonical_builtin_prompt_id(id).is_some()
}

/// Return the catalog of all built-in system prompt definitions.
pub fn builtin_prompt_catalog() -> Vec<BuiltinPrompt> {
    let (web_previews, inline_ui) = split_rich_output_prompt();
    BUILTIN_PROMPTS
        .iter()
        .map(|spec| {
            let dynamic_sections;
            let sections: &[(BuiltinPromptWhen, &str)] = if spec.id == RICH_OUTPUT_ID {
                dynamic_sections = [(UserFacing, web_previews), (UserFacingTools, inline_ui)];
                &dynamic_sections
            } else {
                spec.sections
            };
            BuiltinPrompt {
                id: fragment_id(spec.id),
                title: spec.title.to_owned(),
                body: sections
                    .iter()
                    .map(|(when, body)| {
                        if *when == UserFacingTools {
                            format!(
                                "> Applies to user-facing sessions with tools.\n\n{}",
                                body.trim()
                            )
                        } else {
                            body.trim().to_owned()
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("\n\n"),
                when: spec.when,
                aliases: spec.aliases.iter().map(|id| fragment_id(id)).collect(),
                reusable: false,
            }
        })
        .collect()
}

/// Iterate over reusable profile prompt fragments bundled with Agena.
pub fn reusable_prompt_fragments() -> impl Iterator<Item = PromptFragment> {
    REUSABLE_PROMPTS
        .iter()
        .map(|&(id, title, body)| PromptFragment {
            title: title.to_owned(),
            ..PromptFragment::new(fragment_id(id), body.trim())
        })
}

/// Iterate over reusable profile prompts formatted as `BuiltinPrompt` catalog entries.
pub fn reusable_prompt_catalog() -> impl Iterator<Item = BuiltinPrompt> {
    reusable_prompt_fragments().map(|fragment| BuiltinPrompt {
        id: fragment.id,
        title: fragment.title,
        body: fragment.body,
        when: Always,
        aliases: Vec::new(),
        reusable: true,
    })
}

/// Build the required prompt fragments. Append live capability guidance to the
/// tool protocol when the tool API is enabled.
pub fn builtin_prompt_sections(
    relation: SessionRelationKind,
    tools_enabled: bool,
    sections: &[String],
) -> Vec<ResolvedFragment> {
    builtin_prompt_sections_with_rich_output(relation, tools_enabled, sections, None)
}

/// Build the required prompt fragments with an optional runtime-tailored rich
/// output body (for example, filtered to the session's live `inline_ui` tools).
pub fn builtin_prompt_sections_with_rich_output(
    relation: SessionRelationKind,
    tools_enabled: bool,
    sections: &[String],
    rich_output_override: Option<&str>,
) -> Vec<ResolvedFragment> {
    let (web_previews, inline_ui) = split_rich_output_prompt();
    BUILTIN_PROMPTS
        .iter()
        .map(|spec| {
            if spec.id == RICH_OUTPUT_ID {
                let text = if !applies(UserFacing, relation, tools_enabled) {
                    String::new()
                } else if let Some(custom) = rich_output_override {
                    custom.trim().to_owned()
                } else if applies(UserFacingTools, relation, tools_enabled) {
                    format!("{web_previews}\n\n{inline_ui}")
                } else {
                    web_previews.to_owned()
                };
                return ResolvedFragment::new(
                    fragment_id(spec.id),
                    spec.title,
                    PromptScope::Builtin,
                    text,
                );
            }
            let mut body: Vec<_> = spec
                .sections
                .iter()
                .filter(|(when, _)| applies(*when, relation, tools_enabled))
                .map(|(_, body)| body.trim())
                .collect();
            if spec.id == TOOL_PROTOCOL_ID && tools_enabled {
                body.extend(
                    sections
                        .iter()
                        .map(|text| text.trim())
                        .filter(|text| !text.is_empty()),
                );
            }
            ResolvedFragment::new(
                fragment_id(spec.id),
                spec.title,
                PromptScope::Builtin,
                body.join("\n\n"),
            )
        })
        .collect()
}

/// Build the required prompt fragments for Agena's MCP server `instructions`.
///
/// Reuses Agena's built-in tool protocol (`tools.md`), execution discipline
/// (`authorization.md`, `context.md`), and universal communication/Markdown
/// guidance (`communication.md`), while omitting host-only assistant identity,
/// Agena-proprietary Inline UI / Web Preview contracts (`rich_output.md`), and
/// session-relationship rules that belong to the calling MCP client.
pub fn mcp_builtin_prompt_sections() -> Vec<ResolvedFragment> {
    vec![
        ResolvedFragment::new(
            fragment_id("agena.system.identity"),
            "Shared execution rules",
            PromptScope::Builtin,
            [
                include_str!("authorization.md").trim(),
                include_str!("context.md").trim(),
            ]
            .join("\n\n"),
        ),
        ResolvedFragment::new(
            fragment_id(TOOL_PROTOCOL_ID),
            "Tool protocol",
            PromptScope::Builtin,
            include_str!("tools.md").trim().to_owned(),
        ),
        ResolvedFragment::new(
            fragment_id(COMMUNICATION_ID),
            "Communication and delivery",
            PromptScope::Builtin,
            include_str!("communication.md").trim().to_owned(),
        ),
        // Known built-in ID kept inactive (empty text) so global/workspace
        // layers that reorder built-in IDs still resolve cleanly for MCP.
        ResolvedFragment::new(
            fragment_id(RICH_OUTPUT_ID),
            "Rich output and inline UI",
            PromptScope::Builtin,
            String::new(),
        ),
    ]
}

/// Choose the recipient and authorization workflow for the current session.
pub fn session_relation_prompt(relation: SessionRelationKind) -> ResolvedFragment {
    let body = if relation.is_subagent() {
        include_str!("delegation.md")
    } else {
        include_str!("conversation.md")
    };
    ResolvedFragment::new(
        fragment_id("agena.runtime.session-relation"),
        "Session relationship",
        PromptScope::Runtime,
        body.trim().to_owned(),
    )
}

/// Build the user-facing execution foundation without profile instructions.
pub fn system_prompt() -> String {
    system_prompt_with_sections(&[])
}

/// Build the root user-facing system prompt with optional extra tool-protocol sections.
pub fn system_prompt_with_sections(sections: &[String]) -> String {
    system_prompt_for_session(SessionRelationKind::Root, true, sections)
}

/// Assemble the full system prompt for a session with the given relation, tool flag, and extra sections.
pub fn system_prompt_for_session(
    relation: SessionRelationKind,
    tools_enabled: bool,
    sections: &[String],
) -> String {
    let mut fragments = builtin_prompt_sections(relation, tools_enabled, sections);
    fragments.push(session_relation_prompt(relation));
    PromptResolution::from_fragments(fragments, Vec::new()).text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_catalog_separates_universal_markdown_from_agena_rich_output() {
        let catalog = builtin_prompt_catalog();
        let ids: Vec<_> = catalog.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "agena.system.identity",
                "agena.system.tools",
                "agena.system.communication",
                "agena.system.rich-output",
            ]
        );

        let communication = catalog
            .iter()
            .find(|p| p.id.as_str() == "agena.system.communication")
            .unwrap();
        assert_eq!(communication.when, BuiltinPromptWhen::Always);
        assert!(communication.body.contains("# Communication and delivery"));
        assert!(communication.body.contains("## Markdown"));
        assert!(communication.body.contains("`mermaid`"));
        assert!(!communication.body.contains("agena-preview"));
        assert!(!communication.body.contains("inline-ui"));

        let rich = catalog
            .iter()
            .find(|p| p.id.as_str() == "agena.system.rich-output")
            .unwrap();
        assert_eq!(rich.when, BuiltinPromptWhen::UserFacing);
        assert!(rich.body.contains("# Rich output and previews"));
        assert!(rich.body.contains("## Inline web previews"));
        assert!(rich.body.contains("## Inline Generative UI"));

        assert_eq!(
            canonical_builtin_prompt_id(&fragment_id("agena.system.markdown")),
            Some("agena.system.communication")
        );
        assert_eq!(
            canonical_builtin_prompt_id(&fragment_id("agena.system.rich-output")),
            Some("agena.system.rich-output")
        );
    }

    #[test]
    fn mcp_builtins_keep_universal_markdown_and_exclude_proprietary_rich_output() {
        let mcp = mcp_builtin_prompt_sections();
        let comm = mcp
            .iter()
            .find(|f| f.id.as_str() == "agena.system.communication")
            .unwrap();
        assert!(comm.text.contains("## Markdown"));
        assert!(!comm.text.contains("agena-preview"));
        assert!(!comm.text.contains("inline-ui"));

        let rich = mcp
            .iter()
            .find(|f| f.id.as_str() == "agena.system.rich-output")
            .unwrap();
        assert!(rich.text.is_empty());
    }
}
