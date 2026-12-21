//! Prompt-window prefix snapshot and prefix-cache drift auditing.
//!
//! Within one prompt window (`window_generation`), Tier 0 + Tier 1 system
//! instructions are frozen after their first resolution, and each subsequent
//! provider round is audited to ensure tools, system text, and historical turns
//! remain strictly append-only.

use std::collections::HashMap;
use std::sync::Mutex;

use agena_prompt_layers::ResolvedFragment;
use agena_provider::{CompletionInputRun, ToolApiDefinition};
use agena_storage::kernel::SessionId;
use serde::Serialize;
use sha2::{Digest, Sha256};

/// Compute a deterministic scope hash for a frozen `WindowPrefixSnapshot`
/// covering the model route, tool availability, and request-level system
/// override. Changing any of these invalidates the cached snapshot within the
/// same `window_generation`.
pub(super) fn compute_scope_hash(
    model: &str,
    tools_enabled: bool,
    request_system: Option<&str>,
) -> u64 {
    let mut hasher = Sha256::new();
    hasher.update(b"scope:v1");
    hasher.update((model.len() as u64).to_le_bytes());
    hasher.update(model.as_bytes());
    hasher.update([u8::from(tools_enabled)]);
    match request_system {
        None => hasher.update([0u8]),
        Some(text) => {
            hasher.update([1u8]);
            hasher.update((text.len() as u64).to_le_bytes());
            hasher.update(text.as_bytes());
        }
    }
    let digest = hasher.finalize();
    u64::from_le_bytes(digest[..8].try_into().expect("sha256 yields 32 bytes"))
}

/// Frozen Tier 0 + Tier 1 system prompt for a single `window_generation` and
/// request scope. Rebuilt only when the prompt window generation advances (for
/// example, after compaction) or the cache scope changes.
#[derive(Debug, Clone)]
pub(super) struct WindowPrefixSnapshot {
    pub(super) window_generation: u64,
    pub(super) cache_scope_hash: u64,
    pub(super) system_text: String,
    pub(super) fragments: Vec<ResolvedFragment>,
}

impl WindowPrefixSnapshot {
    pub(super) fn new(
        window_generation: u64,
        cache_scope_hash: u64,
        system_text: String,
        fragments: Vec<ResolvedFragment>,
    ) -> Self {
        Self {
            window_generation,
            cache_scope_hash,
            system_text,
            fragments,
        }
    }

    pub(super) fn matches(&self, window_generation: u64, cache_scope_hash: u64) -> bool {
        self.window_generation == window_generation && self.cache_scope_hash == cache_scope_hash
    }
}

#[derive(Debug, Default)]
struct SessionPrefixCacheState {
    snapshot: Option<WindowPrefixSnapshot>,
    auditor: PrefixCacheAuditor,
    mcp_app_catalog_reminded_generation: Option<u64>,
}

/// Session-scoped store for frozen prompt-window prefix snapshots, prefix-cache
/// drift auditing, and per-window one-shot reminder tracking across turns.
#[derive(Debug, Default)]
pub(super) struct SessionPrefixCacheStore {
    sessions: Mutex<HashMap<SessionId, SessionPrefixCacheState>>,
}

impl SessionPrefixCacheStore {
    pub(super) fn snapshot_for(
        &self,
        session: SessionId,
        generation: u64,
        scope_hash: u64,
    ) -> Option<WindowPrefixSnapshot> {
        let guard = self
            .sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard
            .get(&session)
            .and_then(|state| state.snapshot.as_ref())
            .filter(|snapshot| snapshot.matches(generation, scope_hash))
            .cloned()
    }

    pub(super) fn store_snapshot(&self, session: SessionId, snapshot: WindowPrefixSnapshot) {
        let mut guard = self
            .sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.entry(session).or_default().snapshot = Some(snapshot);
    }

    pub(super) fn audit_round(
        &self,
        session: SessionId,
        generation: u64,
        tools: &[ToolApiDefinition],
        system: Option<&str>,
        turns: &[CompletionInputRun],
    ) -> Option<PrefixCacheDrift> {
        let mut guard = self
            .sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard
            .entry(session)
            .or_default()
            .auditor
            .audit_round(generation, tools, system, turns)
    }

    pub(super) fn mcp_app_catalog_reminded(&self, session: SessionId, generation: u64) -> bool {
        let guard = self
            .sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard
            .get(&session)
            .and_then(|state| state.mcp_app_catalog_reminded_generation)
            == Some(generation)
    }

    pub(super) fn mark_mcp_app_catalog_reminded(&self, session: SessionId, generation: u64) {
        let mut guard = self
            .sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard
            .entry(session)
            .or_default()
            .mcp_app_catalog_reminded_generation = Some(generation);
    }
}

/// Unexpected prefix mutation detected between two provider rounds in the same
/// `window_generation`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum PrefixCacheDrift {
    ToolsChanged,
    SystemChanged,
    HistoryPrefixMutated { index: usize },
}

#[derive(Debug)]
struct WindowAuditState {
    generation: u64,
    tools_hash: u64,
    system_hash: u64,
    turn_hashes: Vec<u64>,
}

/// Tracks deterministic prefix hashes per `window_generation` and reports any
/// unexpected prefix break between rounds.
#[derive(Debug, Default)]
pub(super) struct PrefixCacheAuditor {
    state: Option<WindowAuditState>,
}

impl PrefixCacheAuditor {
    #[cfg(test)]
    pub(super) fn new() -> Self {
        Self::default()
    }

    pub(super) fn audit_round(
        &mut self,
        generation: u64,
        tools: &[ToolApiDefinition],
        system: Option<&str>,
        turns: &[CompletionInputRun],
    ) -> Option<PrefixCacheDrift> {
        let tools_hash = hash_json(tools);
        let system_hash = hash_system(system);
        let turn_hashes = turns.iter().map(hash_json).collect::<Vec<_>>();

        let next = WindowAuditState {
            generation,
            tools_hash,
            system_hash,
            turn_hashes,
        };

        let Some(prev) = self.state.as_mut() else {
            self.state = Some(next);
            return None;
        };

        if prev.generation != generation {
            *prev = next;
            return None;
        }

        let drift = if prev.tools_hash != next.tools_hash {
            Some(PrefixCacheDrift::ToolsChanged)
        } else if prev.system_hash != next.system_hash {
            Some(PrefixCacheDrift::SystemChanged)
        } else {
            prev.turn_hashes
                .iter()
                .zip(next.turn_hashes.iter())
                .enumerate()
                .find_map(|(index, (&prev_hash, &curr_hash))| {
                    (prev_hash != curr_hash)
                        .then_some(PrefixCacheDrift::HistoryPrefixMutated { index })
                })
                .or_else(|| {
                    (next.turn_hashes.len() < prev.turn_hashes.len()).then_some(
                        PrefixCacheDrift::HistoryPrefixMutated {
                            index: next.turn_hashes.len(),
                        },
                    )
                })
        };

        *prev = next;
        drift
    }
}

fn hash_bytes(tag: u8, bytes: &[u8]) -> u64 {
    let mut hasher = Sha256::new();
    hasher.update([tag]);
    hasher.update(bytes);
    let digest = hasher.finalize();
    u64::from_le_bytes(digest[..8].try_into().expect("sha256 yields 32 bytes"))
}

fn hash_json<T: Serialize + ?Sized>(value: &T) -> u64 {
    let bytes = serde_json::to_vec(value).expect("prefix cache audit payload must serialize");
    hash_bytes(1, &bytes)
}

fn hash_system(system: Option<&str>) -> u64 {
    match system {
        None => hash_bytes(0, &[]),
        Some(text) => hash_bytes(1, text.as_bytes()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agena_domain::Role;
    use agena_prompt_layers::{FragmentId, PromptScope};
    use agena_provider::{CompletionInputPart, CompletionInputProviderState};
    use serde_json::json;

    fn sample_tool(name: &str) -> ToolApiDefinition {
        ToolApiDefinition {
            name: name.to_owned(),
            description: format!("Description for {name}"),
            input_schema: json!({"type": "object"}),
            output_schema: json!({}),
        }
    }

    fn text_turn(role: Role, text: &str) -> CompletionInputRun {
        CompletionInputRun {
            role,
            parts: vec![CompletionInputPart::Text {
                text: text.to_owned(),
            }],
            provider_state: CompletionInputProviderState::default(),
        }
    }

    #[test]
    fn window_prefix_snapshot_matches_only_its_generation_and_scope() {
        let fragment = ResolvedFragment::new(
            FragmentId::parse("agena.system.core").unwrap(),
            "Core",
            PromptScope::Builtin,
            "System core".to_owned(),
        );
        let scope = compute_scope_hash("openai/gpt-5", true, None);
        let other_scope = compute_scope_hash("openai/gpt-5", false, None);
        let snapshot =
            WindowPrefixSnapshot::new(3, scope, "System core".to_owned(), vec![fragment]);
        assert!(snapshot.matches(3, scope));
        assert!(!snapshot.matches(4, scope));
        assert!(!snapshot.matches(3, other_scope));
        assert_eq!(snapshot.system_text, "System core");
        assert_eq!(snapshot.fragments.len(), 1);
    }

    #[test]
    fn store_reuses_snapshot_across_turns_and_invalidates_on_scope_or_generation_change() {
        let store = SessionPrefixCacheStore::default();
        let session_a = SessionId::try_from(1).unwrap();
        let session_b = SessionId::try_from(2).unwrap();
        let scope_base = compute_scope_hash("anthropic/claude-sonnet", true, None);
        let scope_model = compute_scope_hash("openai/gpt-5", true, None);
        let scope_tools = compute_scope_hash("anthropic/claude-sonnet", false, None);
        let scope_override = compute_scope_hash(
            "anthropic/claude-sonnet",
            true,
            Some("custom request system"),
        );

        assert!(store.snapshot_for(session_a, 1, scope_base).is_none());

        let snapshot = WindowPrefixSnapshot::new(
            1,
            scope_base,
            "Frozen Tier 0 + Tier 1".to_owned(),
            Vec::new(),
        );
        store.store_snapshot(session_a, snapshot);

        // Same session, generation, and scope reuses the frozen snapshot across turns.
        let reused = store
            .snapshot_for(session_a, 1, scope_base)
            .expect("expected snapshot reuse across turns");
        assert_eq!(reused.system_text, "Frozen Tier 0 + Tier 1");

        // Isolated per session.
        assert!(store.snapshot_for(session_b, 1, scope_base).is_none());

        // Invalidated when model, tools_enabled, or request_system override changes.
        assert!(store.snapshot_for(session_a, 1, scope_model).is_none());
        assert!(store.snapshot_for(session_a, 1, scope_tools).is_none());
        assert!(store.snapshot_for(session_a, 1, scope_override).is_none());

        // Invalidated when window_generation advances (e.g., after compaction).
        assert!(store.snapshot_for(session_a, 2, scope_base).is_none());
    }

    #[test]
    fn store_tracks_mcp_app_catalog_reminder_per_session_and_generation() {
        let store = SessionPrefixCacheStore::default();
        let session_a = SessionId::try_from(10).unwrap();
        let session_b = SessionId::try_from(20).unwrap();

        assert!(!store.mcp_app_catalog_reminded(session_a, 1));
        assert!(!store.mcp_app_catalog_reminded(session_b, 1));

        store.mark_mcp_app_catalog_reminded(session_a, 1);
        assert!(store.mcp_app_catalog_reminded(session_a, 1));
        assert!(!store.mcp_app_catalog_reminded(session_a, 2));
        assert!(!store.mcp_app_catalog_reminded(session_b, 1));

        store.mark_mcp_app_catalog_reminded(session_a, 2);
        assert!(store.mcp_app_catalog_reminded(session_a, 2));
        assert!(!store.mcp_app_catalog_reminded(session_a, 1));
    }

    #[test]
    fn auditor_allows_stable_append_only_rounds() {
        let mut auditor = PrefixCacheAuditor::new();
        let tools = vec![sample_tool("tools_list"), sample_tool("tools_call")];
        let system = Some("Stable system prompt");

        let round1 = vec![text_turn(Role::User, "hello")];
        assert_eq!(auditor.audit_round(1, &tools, system, &round1), None);

        let round2 = vec![
            text_turn(Role::User, "hello"),
            text_turn(Role::Assistant, "calling tool"),
            text_turn(Role::User, "tool output"),
        ];
        assert_eq!(auditor.audit_round(1, &tools, system, &round2), None);

        let round3 = vec![
            text_turn(Role::User, "hello"),
            text_turn(Role::Assistant, "calling tool"),
            text_turn(Role::User, "tool output"),
            text_turn(Role::Assistant, "done"),
        ];
        assert_eq!(auditor.audit_round(1, &tools, system, &round3), None);
    }

    #[test]
    fn auditor_detects_tools_change() {
        let mut auditor = PrefixCacheAuditor::new();
        let tools1 = vec![sample_tool("tools_list")];
        let tools2 = vec![sample_tool("tools_list"), sample_tool("tools_help")];
        let turns = vec![text_turn(Role::User, "hi")];

        assert_eq!(auditor.audit_round(1, &tools1, Some("sys"), &turns), None);
        assert_eq!(
            auditor.audit_round(1, &tools2, Some("sys"), &turns),
            Some(PrefixCacheDrift::ToolsChanged)
        );
    }

    #[test]
    fn auditor_detects_system_text_change() {
        let mut auditor = PrefixCacheAuditor::new();
        let tools = vec![sample_tool("tools_list")];
        let turns = vec![text_turn(Role::User, "hi")];

        assert_eq!(
            auditor.audit_round(1, &tools, Some("system v1"), &turns),
            None
        );
        assert_eq!(
            auditor.audit_round(1, &tools, Some("system v2"), &turns),
            Some(PrefixCacheDrift::SystemChanged)
        );
        assert_eq!(
            auditor.audit_round(1, &tools, None, &turns),
            Some(PrefixCacheDrift::SystemChanged)
        );
    }

    #[test]
    fn auditor_detects_historical_turn_mutation_and_truncation() {
        let mut auditor = PrefixCacheAuditor::new();
        let tools = vec![sample_tool("tools_list")];
        let turns1 = vec![
            text_turn(Role::User, "first"),
            text_turn(Role::Assistant, "second"),
        ];
        assert_eq!(auditor.audit_round(1, &tools, Some("sys"), &turns1), None);

        let mutated = vec![
            text_turn(Role::User, "first"),
            text_turn(Role::Assistant, "second-edited"),
            text_turn(Role::User, "third"),
        ];
        assert_eq!(
            auditor.audit_round(1, &tools, Some("sys"), &mutated),
            Some(PrefixCacheDrift::HistoryPrefixMutated { index: 1 })
        );

        let truncated = vec![text_turn(Role::User, "first")];
        assert_eq!(
            auditor.audit_round(1, &tools, Some("sys"), &truncated),
            Some(PrefixCacheDrift::HistoryPrefixMutated { index: 1 })
        );
    }

    #[test]
    fn auditor_resets_cleanly_on_compaction_generation_change() {
        let mut auditor = PrefixCacheAuditor::new();
        let tools1 = vec![sample_tool("tools_list")];
        let tools2 = vec![sample_tool("tools_call")];
        let turns1 = vec![
            text_turn(Role::User, "old turn 1"),
            text_turn(Role::Assistant, "old turn 2"),
        ];
        assert_eq!(
            auditor.audit_round(1, &tools1, Some("pre-compaction"), &turns1),
            None
        );

        // Compaction advances window_generation to 2 with a new checkpoint summary
        // and potentially rebuilt system prompt; this must not be flagged as drift.
        let turns2 = vec![text_turn(Role::User, "compacted summary")];
        assert_eq!(
            auditor.audit_round(2, &tools2, Some("post-compaction"), &turns2),
            None
        );

        // Subsequent append-only rounds in the new generation remain clean.
        let turns3 = vec![
            text_turn(Role::User, "compacted summary"),
            text_turn(Role::Assistant, "continuing"),
        ];
        assert_eq!(
            auditor.audit_round(2, &tools2, Some("post-compaction"), &turns3),
            None
        );
    }
}
