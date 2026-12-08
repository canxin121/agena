//! Session and global change-feed subscriptions with bounded replay and reset signaling.

use std::{collections::VecDeque, sync::Mutex};

use agena_domain::KernelEpoch;
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

use super::{CommitPosition, ReadBudget, ReadLease, ReadView, SessionId, WatchCursor};

/// Coarse category of committed kernel mutation published on a `ChangeFeed`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ChangeKind {
    Metadata,
    Membership,
    Execution,
    Round,
    Tool,
    Interaction,
    Content,
    Activity,
    ExternalAgentState,
}

/// Bounded listing facts captured in the same transaction as a command.
/// These describe resource scopes without loading transcript or configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionListState {
    pub session: SessionId,
    pub workspace_id: Option<i64>,
    /// Bot ownership is independent of the execution workspace.
    #[serde(default)]
    pub bot_owned: bool,
    pub parent_session_id: Option<SessionId>,
    pub favorite: bool,
    pub pinned: bool,
    pub include_in_lists: bool,
    pub is_subagent: bool,
    pub processing_state: agena_domain::SessionStateKind,
    pub queued_executions: u64,
    pub running_executions: u64,
    pub metadata_version: i64,
    pub updated_at_ms: i64,
    pub user_message_count: u64,
    pub last_message_at_ms: Option<i64>,
}

/// Before/after session list projection diff emitted alongside a `KernelChange`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionListChange {
    pub before: Option<SessionListState>,
    pub after: Option<SessionListState>,
    /// At most two parent rows whose child count changed. Their own list
    /// membership and bucket counts remain unchanged.
    pub parents: Vec<SessionListState>,
}

/// Single committed change notification delivered over `KernelWatch`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KernelChange {
    pub cursor: WatchCursor,
    pub session: SessionId,
    pub kind: ChangeKind,
    pub workspace_id: Option<i64>,
    /// False for temporary side conversations, including their deletion event.
    pub include_in_lists: bool,
    pub list_change: Option<SessionListChange>,
    /// Real visible entry identities, capped at 128. A client can refresh an
    /// older loaded entry without scanning a transcript tail.
    pub affected_entries: Vec<super::EntryId>,
    /// Membership removal or a change exceeding the identity budget requires
    /// a fresh bounded snapshot before applying subsequent events.
    pub requires_snapshot: bool,
}

/// Error returned when consuming a `KernelWatch` stream.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum WatchError {
    /// Subscriber lagged behind the replay buffer or the feed was invalidated;
    /// caller must take a fresh snapshot.
    #[error("change feed requires a new snapshot for server epoch {epoch}")]
    Reset { epoch: KernelEpoch },
    /// Underlying kernel has shut down and closed the feed.
    #[error("change feed has closed")]
    Closed,
}

/// Live subscription to committed `KernelChange` notifications for one session or all sessions.
pub struct KernelWatch {
    pub(crate) head: Option<WatchCursor>,
    pub(crate) needs_snapshot: bool,
    epoch: KernelEpoch,
    session: Option<SessionId>,
    replay: VecDeque<ReadView<KernelChange>>,
    receiver: broadcast::Receiver<Notice>,
    lagged: bool,
    _lease: Option<ReadLease>,
}

impl KernelWatch {
    /// Attaches a `ReadLease` keeping this subscription accounted in the read budget.
    pub fn with_lease(mut self, lease: ReadLease) -> Self {
        self._lease = Some(lease);
        self
    }

    /// Returns the feed head cursor observed when this watch was opened.
    pub fn head(&self) -> Option<&WatchCursor> {
        self.head.as_ref()
    }
    /// True when the supplied cursor could not be resumed from the replay buffer
    /// and the caller must fetch a fresh snapshot.
    pub fn needs_snapshot(&self) -> bool {
        self.needs_snapshot
    }

    /// Drain the bounded committed feed without waiting for a future write.
    pub fn try_recv(&mut self) -> std::result::Result<Option<ReadView<KernelChange>>, WatchError> {
        if self.lagged {
            return Err(WatchError::Reset { epoch: self.epoch });
        }
        if let Some(change) = self.replay.pop_front() {
            return Ok(Some(change));
        }
        loop {
            match self.receiver.try_recv() {
                Ok(Notice::Change(change))
                    if self.session.is_none_or(|session| change.session == session) =>
                {
                    return Ok(Some(change));
                }
                Ok(Notice::Change(_)) => {}
                Ok(Notice::Reset) | Err(broadcast::error::TryRecvError::Lagged(_)) => {
                    self.lagged = true;
                    return Err(WatchError::Reset { epoch: self.epoch });
                }
                Err(broadcast::error::TryRecvError::Empty) => return Ok(None),
                Err(broadcast::error::TryRecvError::Closed) => return Err(WatchError::Closed),
            }
        }
    }

    /// Awaits the next committed `KernelChange` matching this watch's scope.
    pub async fn recv(&mut self) -> std::result::Result<ReadView<KernelChange>, WatchError> {
        if self.lagged {
            return Err(WatchError::Reset { epoch: self.epoch });
        }
        if let Some(change) = self.replay.pop_front() {
            return Ok(change);
        }
        loop {
            match self.receiver.recv().await {
                Ok(Notice::Change(change))
                    if self.session.is_none_or(|session| change.session == session) =>
                {
                    return Ok(change);
                }
                Ok(Notice::Change(_)) => {}
                Ok(Notice::Reset) => {
                    self.lagged = true;
                    return Err(WatchError::Reset { epoch: self.epoch });
                }
                Err(broadcast::error::RecvError::Closed) => return Err(WatchError::Closed),
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    self.lagged = true;
                    return Err(WatchError::Reset { epoch: self.epoch });
                }
            }
        }
    }
}

#[derive(Clone)]
enum Notice {
    Change(ReadView<KernelChange>),
    Reset,
}

struct FeedState {
    head: Option<CommitPosition>,
    floor: Option<CommitPosition>,
    /// A reset may follow the change at this exact position. A cursor that
    /// received that change does not prove that it also received the reset.
    reset_floor: Option<CommitPosition>,
    replay: VecDeque<ReadView<KernelChange>>,
    sender: Option<broadcast::Sender<Notice>>,
}

/// Infrastructure-only publisher. It invokes no user callback and never waits
/// for a receiver. The one bounded ring is shared by all subscribers.
pub struct ChangeFeed {
    epoch: KernelEpoch,
    capacity: usize,
    budget: ReadBudget,
    state: Mutex<FeedState>,
}

impl ChangeFeed {
    /// Creates a new change feed for `epoch` with a bounded replay ring of `capacity` items.
    pub fn new(epoch: KernelEpoch, capacity: usize) -> Self {
        Self::with_budget(epoch, capacity, ReadBudget::default())
    }

    /// Creates a change feed backed by an explicit `ReadBudget`.
    pub fn with_budget(epoch: KernelEpoch, capacity: usize, budget: ReadBudget) -> Self {
        let capacity = capacity.max(1);
        let (sender, _) = broadcast::channel(capacity);
        Self {
            epoch,
            capacity,
            budget,
            state: Mutex::new(FeedState {
                head: None,
                floor: None,
                reset_floor: None,
                replay: VecDeque::new(),
                sender: Some(sender),
            }),
        }
    }

    /// Publishes a minimal change notification for `session` at `position`.
    pub fn publish(&self, position: CommitPosition, session: SessionId, kind: ChangeKind) {
        self.publish_entries(position, session, kind, Vec::new(), false);
    }

    /// Publishes a change notification with bounded affected entry IDs and snapshot flag.
    pub fn publish_entries(
        &self,
        position: CommitPosition,
        session: SessionId,
        kind: ChangeKind,
        affected_entries: Vec<super::EntryId>,
        requires_snapshot: bool,
    ) {
        self.publish_scoped(
            position,
            session,
            None,
            true,
            kind,
            affected_entries,
            requires_snapshot,
            None,
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub fn publish_session(
        &self,
        position: CommitPosition,
        session: SessionId,
        workspace_id: i64,
        include_in_lists: bool,
        kind: ChangeKind,
        affected_entries: Vec<super::EntryId>,
        requires_snapshot: bool,
    ) {
        self.publish_scoped(
            position,
            session,
            Some(workspace_id),
            include_in_lists,
            kind,
            affected_entries,
            requires_snapshot,
            None,
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub fn publish_scoped(
        &self,
        position: CommitPosition,
        session: SessionId,
        workspace_id: Option<i64>,
        include_in_lists: bool,
        kind: ChangeKind,
        affected_entries: Vec<super::EntryId>,
        requires_snapshot: bool,
        list_change: Option<SessionListChange>,
    ) {
        let change = KernelChange {
            cursor: WatchCursor {
                session,
                epoch: self.epoch,
                position,
            },
            session,
            kind,
            workspace_id,
            include_in_lists,
            list_change,
            affected_entries,
            requires_snapshot,
        };
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        if state.sender.is_none() {
            return;
        }
        state.head = Some(position);
        let change = match self.budget.wrap(session, change) {
            Ok(change) => change,
            Err(_) => {
                // Post-commit resource pressure is a reset, never a failed
                // business receipt. No observer can retain unaccounted changes.
                state.replay.clear();
                state.floor = Some(position);
                state.reset_floor = Some(position);
                if let Some(sender) = &state.sender {
                    let _ = sender.send(Notice::Reset);
                }
                return;
            }
        };
        state.replay.push_back(change.clone());
        while state.replay.len() > self.capacity {
            state.floor = state
                .replay
                .pop_front()
                .map(|change| change.cursor.position);
        }
        if let Some(sender) = &state.sender {
            let _ = sender.send(Notice::Change(change));
        }
    }

    /// Opens a watch scoped to a single `session`, optionally resuming `after` a prior cursor.
    pub fn watch(&self, session: SessionId, after: Option<WatchCursor>) -> KernelWatch {
        self.watch_inner(Some(session), after)
    }
    /// Opens a global watch across all sessions, optionally resuming `after` a prior cursor.
    pub fn watch_all(&self, after: Option<WatchCursor>) -> KernelWatch {
        self.watch_inner(None, after)
    }
    /// Clears the replay ring and forces all active subscribers to take a fresh snapshot.
    pub fn invalidate(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.replay.clear();
        state.floor = state.head;
        state.reset_floor = state.head;
        if let Some(sender) = &state.sender {
            let _ = sender.send(Notice::Reset);
        }
    }
    fn watch_inner(&self, session: Option<SessionId>, after: Option<WatchCursor>) -> KernelWatch {
        let state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        let receiver = match &state.sender {
            Some(sender) => sender.subscribe(),
            None => {
                let (sender, receiver) = broadcast::channel(1);
                drop(sender);
                receiver
            }
        };
        let resumable = after.as_ref().is_some_and(|cursor| {
            session.is_none_or(|session| cursor.session == session)
                && cursor.epoch == self.epoch
                && state.head.is_some_and(|head| cursor.position <= head)
                && state.floor.is_none_or(|floor| cursor.position >= floor)
                && state
                    .reset_floor
                    .is_none_or(|floor| cursor.position > floor)
        });
        let replay = if resumable {
            let position = after.as_ref().expect("resumable cursor").position;
            state
                .replay
                .iter()
                .filter(|change| {
                    session.is_none_or(|session| change.session == session)
                        && change.cursor.position > position
                })
                .cloned()
                .collect()
        } else {
            VecDeque::new()
        };
        KernelWatch {
            head: state.head.map(|position| WatchCursor {
                session: session
                    .or_else(|| state.replay.back().map(|change| change.session))
                    .unwrap_or_else(|| {
                        SessionId::try_from(1).expect("positive global cursor placeholder")
                    }),
                epoch: self.epoch,
                position,
            }),
            needs_snapshot: !resumable,
            epoch: self.epoch,
            session,
            replay,
            receiver,
            lagged: false,
            _lease: None,
        }
    }

    /// Permanently closes the feed and drops all buffered replay items.
    pub fn close(&self) {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        state.sender = None;
        state.replay.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session() -> SessionId {
        SessionId::try_from(1).unwrap()
    }

    fn position(sequence: i64) -> CommitPosition {
        CommitPosition {
            sequence: super::super::CommitSequence::try_from(sequence).unwrap(),
            ordinal: 0,
        }
    }

    #[test]
    fn reconnect_at_the_invalidated_head_requires_a_snapshot_without_a_reset_loop() {
        let feed = ChangeFeed::new(KernelEpoch::new(), 8);
        let session = session();
        let mut original = feed.watch(session, None);
        feed.publish(position(1), session, ChangeKind::Execution);
        let delivered = original.try_recv().unwrap().unwrap().cursor.clone();
        // The transport may disconnect after this change but before the
        // following reset notice reaches it.
        feed.invalidate();
        drop(original);
        let mut resumed = feed.watch(session, Some(delivered));
        assert!(resumed.needs_snapshot());
        // Snapshot bootstrap is a flag, not an endlessly replayed Reset.
        assert!(matches!(resumed.try_recv(), Ok(None)));
        let same_head = resumed.head().cloned().unwrap();
        let mut again = feed.watch(session, Some(same_head));
        assert!(again.needs_snapshot());
        assert!(matches!(again.try_recv(), Ok(None)));
        feed.publish(position(2), session, ChangeKind::Execution);
        let next = again.try_recv().unwrap().unwrap().cursor.clone();
        assert!(!feed.watch(session, Some(next)).needs_snapshot());
    }

    #[test]
    fn normal_replay_eviction_still_accepts_its_inclusive_floor() {
        let feed = ChangeFeed::new(KernelEpoch::new(), 1);
        let session = session();
        feed.publish(position(1), session, ChangeKind::Execution);
        let after_first = feed.watch(session, None).head().cloned().unwrap();
        feed.publish(position(2), session, ChangeKind::Content);
        let mut resumed = feed.watch(session, Some(after_first));
        assert!(!resumed.needs_snapshot());
        assert_eq!(
            resumed.try_recv().unwrap().unwrap().cursor.position,
            position(2)
        );
        assert!(matches!(resumed.try_recv(), Ok(None)));
    }
}
