use std::collections::{HashMap, HashSet};

use agena_storage::kernel::{
    ExternalAgentCursorChange, ExternalAgentCursorEntity, ExternalAgentNativeCursor,
};
use serde_json::Value;

use super::{MAX_CURSOR_BYTES, bounded_string};

pub(super) const REWIND_CAPABILITY: &str = "sessionRewind";
pub(super) const ANTIGRAVITY_FORK_MESSAGE_PREFIX: &str = "antigravity-message:";

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct Entity {
    kind: &'static str,
    id: String,
}

impl Entity {
    pub(super) fn antigravity_fork_message_id(&self) -> Option<&str> {
        matches!(self.kind, "agent_message" | "agent_thought").then_some(self.id.as_str())
    }
    fn update_kind(update: &Value) -> Option<&'static str> {
        Some(match update["sessionUpdate"].as_str()? {
            "user_message" | "user_message_chunk" => "user_message",
            "agent_message" | "agent_message_chunk" => "agent_message",
            "agent_thought" | "agent_thought_chunk" => "agent_thought",
            "session_message" | "session_message_chunk" => "session_message",
            "tool_call" | "tool_call_update" | "tool_call_content_chunk" => "tool_call",
            "compaction_update" | "compaction_summary_chunk" => "compaction",
            _ => return None,
        })
    }

    pub(super) fn from_update(update: &Value) -> Option<Self> {
        Self::new(Self::update_kind(update)?, update)
    }

    pub(super) fn message(kind: &'static str, id: &str) -> Self {
        Self {
            kind,
            id: id.to_owned(),
        }
    }

    fn new(kind: &'static str, value: &Value) -> Option<Self> {
        let field = match kind {
            "tool_call" => "toolCallId",
            "compaction" => "compactionId",
            _ => "messageId",
        };
        Some(Self {
            kind,
            id: bounded_string(&value[field], MAX_CURSOR_BYTES)?,
        })
    }

    fn kind(value: &str) -> Option<&'static str> {
        Some(match value {
            "user_message" => "user_message",
            "agent_message" => "agent_message",
            "agent_thought" => "agent_thought",
            "session_message" => "session_message",
            "tool_call" => "tool_call",
            "compaction" => "compaction",
            _ => return None,
        })
    }

    pub(super) fn restore(entity: ExternalAgentCursorEntity) -> Option<Self> {
        Some(Self {
            kind: Self::kind(&entity.kind)?,
            id: entity.id,
        })
    }

    pub(super) fn saved(self) -> ExternalAgentCursorEntity {
        ExternalAgentCursorEntity {
            kind: self.kind.to_owned(),
            id: self.id,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Anchor {
    after: bool,
    entity: Entity,
}

impl Anchor {
    fn parse(value: &Value) -> Option<Self> {
        let kind = Entity::kind(value["type"].as_str()?)?;
        let after = match value["position"].as_str()? {
            "before" => false,
            "after" => true,
            _ => return None,
        };
        Some(Self {
            after,
            entity: Entity::new(kind, value)?,
        })
    }

    fn before_user(&self) -> Option<String> {
        (!self.after && self.entity.kind == "user_message").then(|| self.entity.id.clone())
    }
}

#[derive(Default)]
pub(super) struct Tail {
    latest: Option<Entity>,
    seen: HashSet<Entity>,
}

impl Tail {
    pub(super) fn new(previous: Option<Entity>) -> Self {
        Self {
            seen: previous.iter().cloned().collect(),
            latest: previous,
        }
    }

    pub(super) fn observe(&mut self, update: &Value) {
        if Entity::update_kind(update).is_none() {
            return;
        }
        match Entity::from_update(update) {
            Some(entity) if self.seen.contains(&entity) => {}
            Some(entity) if self.seen.len() < 2048 => {
                self.seen.insert(entity.clone());
                self.latest = Some(entity);
            }
            _ => self.latest = None,
        }
    }

    pub(super) fn latest(&self) -> Option<ExternalAgentCursorEntity> {
        self.latest.clone().map(Entity::saved)
    }
}

fn cursor_id(update: &Value) -> Option<String> {
    if update["sessionUpdate"] != "cursor_update" {
        return None;
    }
    bounded_string(&update["cursorId"], MAX_CURSOR_BYTES)
}

pub(super) fn anchored_entity(update: &Value) -> Option<Entity> {
    Some(Anchor::parse(&update["anchor"])?.entity)
}

#[derive(Clone, Copy, Default)]
struct Grant {
    fork: bool,
    rewind: bool,
}

impl Grant {
    fn from_update(update: &Value, allow_rewind: bool) -> Option<Self> {
        let value = update.get("capabilities")?;
        if !value.is_null() && !value.is_object() {
            return None;
        }
        let supports = |key| value[key].is_object() || value[key] == true;
        Some(Self {
            fork: supports("fork"),
            rewind: allow_rewind && supports("rewind"),
        })
    }
}

pub(super) fn change(update: &Value, allow_rewind: bool) -> Option<ExternalAgentCursorChange> {
    let grant = Grant::from_update(update, allow_rewind)?;
    Some(ExternalAgentCursorChange {
        cursor_id: cursor_id(update)?,
        before_user: Anchor::parse(&update["anchor"]).and_then(|anchor| anchor.before_user()),
        fork: grant.fork,
        rewind: grant.rewind,
    })
}

/// Cursor anchors are immutable. Repeated updates may only replace capability
/// flags, including clearing them without sending the anchor again.
#[derive(Default)]
pub(super) struct Book {
    grants: HashMap<String, Grant>,
    anchors: HashMap<Anchor, Vec<String>>,
}

impl Book {
    pub(super) fn forget(&mut self, entity: &Entity) {
        for after in [false, true] {
            if let Some(ids) = self.anchors.remove(&Anchor {
                after,
                entity: entity.clone(),
            }) {
                for id in ids {
                    self.grants.remove(&id);
                }
            }
        }
    }

    pub(super) fn observe(&mut self, update: &Value, allow_rewind: bool, limit: usize) {
        let Some(id) = cursor_id(update) else { return };
        let grant = Grant::from_update(update, allow_rewind);
        if let Some(current) = self.grants.get_mut(&id) {
            if let Some(grant) = grant {
                *current = grant;
            }
        } else if self.grants.len() < limit
            && let Some(anchor) = Anchor::parse(&update["anchor"])
        {
            self.anchors.entry(anchor).or_default().push(id.clone());
            self.grants.insert(id, grant.unwrap_or_default());
        }
    }

    pub(super) fn for_user(
        &self,
        message: Option<&str>,
        previous: Option<&Entity>,
    ) -> Option<ExternalAgentNativeCursor> {
        let before = message.map(|id| Anchor {
            after: false,
            entity: Entity::message("user_message", id),
        });
        let after = previous.map(|entity| Anchor {
            after: true,
            entity: entity.clone(),
        });
        let mut candidates = before
            .iter()
            .chain(after.iter())
            .filter_map(|anchor| self.anchors.get(anchor))
            .flat_map(|ids| ids.iter().rev())
            .filter_map(|id| self.grants.get(id).map(|grant| (id, grant)));
        let selected = candidates
            .clone()
            .find(|(_, grant)| grant.fork || grant.rewind)
            .or_else(|| candidates.next());
        if selected.is_none() && message.is_none() {
            return None;
        }
        let (cursor_id, grant) = selected
            .map(|(id, grant)| (Some(id.clone()), *grant))
            .unwrap_or_default();
        Some(ExternalAgentNativeCursor {
            message_id: message.unwrap_or_default().to_owned(),
            cursor_id,
            fork: grant.fork,
            rewind: grant.rewind,
        })
    }

    /// Resolves a native cursor for a user turn, falling back to Antigravity's
    /// per-turn `_meta.jetbrains.air.fork.messageId` cursor when no explicit
    /// `cursor_update` grant exists and the preceding turn produced an
    /// `agent_message` or `agent_thought` `messageId`.
    pub(super) fn for_user_with_antigravity_fallback(
        &self,
        message: Option<&str>,
        previous: Option<&Entity>,
        allow_antigravity_fallback: bool,
    ) -> Option<ExternalAgentNativeCursor> {
        let base = self.for_user(message, previous);
        if !allow_antigravity_fallback {
            return base;
        }
        if base.as_ref().and_then(|c| c.cursor_id.as_ref()).is_some() {
            return base;
        }
        let Some(prev_msg_id) = previous.and_then(Entity::antigravity_fork_message_id) else {
            return base;
        };
        Some(ExternalAgentNativeCursor {
            message_id: base
                .map(|c| c.message_id)
                .unwrap_or_else(|| message.unwrap_or_default().to_owned()),
            cursor_id: Some(format!("{ANTIGRAVITY_FORK_MESSAGE_PREFIX}{prev_msg_id}")),
            fork: true,
            rewind: false,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn antigravity_fallback_synthesizes_fork_cursor_from_preceding_agent_message() {
        let book = Book::default();
        let prev_agent = Entity::message("agent_message", "step-42");
        let cursor = book
            .for_user_with_antigravity_fallback(Some("u-2"), Some(&prev_agent), true)
            .expect("antigravity fallback cursor");
        assert_eq!(cursor.message_id, "u-2");
        assert_eq!(
            cursor.cursor_id.as_deref(),
            Some("antigravity-message:step-42")
        );
        assert!(cursor.fork);
        assert!(!cursor.rewind);

        // Disabled for non-Antigravity agents.
        let non_agy = book
            .for_user_with_antigravity_fallback(Some("u-2"), Some(&prev_agent), false)
            .expect("base message id only");
        assert!(non_agy.cursor_id.is_none());
        assert!(!non_agy.fork);

        // Explicit cursor_update grant takes precedence over fallback.
        let mut with_grant = Book::default();
        with_grant.observe(
            &json!({
                "sessionUpdate": "cursor_update",
                "cursorId": "explicit-cur-1",
                "anchor": {"type": "user_message", "position": "before", "messageId": "u-2"},
                "capabilities": {"fork": true, "rewind": true}
            }),
            true,
            64,
        );
        let explicit = with_grant
            .for_user_with_antigravity_fallback(Some("u-2"), Some(&prev_agent), true)
            .expect("explicit cursor");
        assert_eq!(explicit.cursor_id.as_deref(), Some("explicit-cur-1"));
        assert!(explicit.fork);
        assert!(explicit.rewind);
    }

    #[test]
    fn tail_observe_preserves_latest_after_seen_cap_is_reached() {
        let mut tail = Tail::default();
        for i in 0..2048 {
            tail.observe(&json!({
                "sessionUpdate": "agent_message",
                "messageId": format!("msg-{i}")
            }));
        }
        assert_eq!(
            tail.latest().map(|entity| entity.id),
            Some("msg-2047".to_owned())
        );
        // Re-observing an already-seen entity at capacity must not wipe latest.
        tail.observe(&json!({
            "sessionUpdate": "agent_message_chunk",
            "messageId": "msg-2047"
        }));
        assert_eq!(
            tail.latest().map(|entity| entity.id),
            Some("msg-2047".to_owned())
        );
        // An unseen 2049th entity exceeds the cap and safely clears latest.
        tail.observe(&json!({
            "sessionUpdate": "agent_message",
            "messageId": "msg-2048"
        }));
        assert!(tail.latest().is_none());
    }
}
