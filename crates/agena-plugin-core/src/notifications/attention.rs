//! Canonical attention policy owned by `agena.notifications`. Both delivery
//! adapters consume the same persisted, plugin-emitted `host.notify` events.
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    path::Path,
    sync::{Arc, Mutex, OnceLock, Weak},
    time::Duration,
};

use agena_domain::{ExecutionId, SessionRelationKind, SessionStateKind};
use agena_plugin_host::sdk::{
    AttentionKind, AttentionNotification,
    host_api::{HostClient, PluginNotifyRequest},
};
use agena_storage::{
    instance_state::InstanceStateRepository,
    kernel::{
        AttemptGeneration, BackgroundActivityKind, ChangeKind, ExecutionPhase, ExecutionView,
        InteractionRequest, KernelChange, KernelError, KernelReader, KernelWatch, ReadView,
        SessionId, SummaryQuery, WatchCursor, WatchError,
    },
};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use tokio::task::JoinHandle;

const STATE_KEY: &str = "notifications.attention";
pub(super) const HISTORY_LIMIT: usize = 512;
const TTL_MS: i64 = 24 * 60 * 60 * 1000;
const PAGE_SIZE: usize = 128;
const CHANGE_BATCH_SIZE: usize = 64;

// Runtime snapshots overlap briefly during a reload. Only one plugin task
// may write an instance's attention history; its successor loads the latest
// state after the predecessor releases ownership on shutdown.
fn observer_ownership(path: &Path) -> Arc<tokio::sync::Mutex<()>> {
    type Owners = BTreeMap<std::path::PathBuf, Weak<tokio::sync::Mutex<()>>>;
    static OWNERS: OnceLock<Mutex<Owners>> = OnceLock::new();
    let mut owners = OWNERS
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    owners.retain(|_, owner| owner.strong_count() > 0);
    if let Some(owner) = owners.get(path).and_then(Weak::upgrade) {
        return owner;
    }
    let owner = Arc::new(tokio::sync::Mutex::new(()));
    owners.insert(path.to_owned(), Arc::downgrade(&owner));
    owner
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// Predicate probing whether a session currently owns any live waking background
/// process (such as a detached `shell.exec` or monitor process) in the runtime
/// process registry, including ACP client-tool launches that do not create a
/// kernel `BackgroundActivity` row.
pub type BackgroundProcessProbe = Arc<dyn Fn(SessionId, bool) -> bool + Send + Sync>;

/// Runtime capabilities supplied at the bundled-plugin composition boundary.
#[derive(Clone)]
pub struct NotificationSource {
    /// Read-only kernel observer used to watch durable session execution and interaction events.
    pub reader: KernelReader,
    /// Optional read-only kernel observer for process-local ACP external-agent sessions.
    pub acp_reader: Option<KernelReader>,
    /// Persistent instance-state repository used to store attention leases and cursors.
    pub state: Arc<dyn InstanceStateRepository>,
    /// Optional probe for live waking background processes owned by a session.
    pub background_processes: Option<BackgroundProcessProbe>,
}

impl NotificationSource {
    fn reader_for(&self, sid: SessionId) -> Option<&KernelReader> {
        if agena_domain::is_acp_session_id(sid.get()) {
            self.acp_reader.as_ref()
        } else {
            Some(&self.reader)
        }
    }

    fn all_readers(&self) -> impl Iterator<Item = &KernelReader> {
        std::iter::once(&self.reader).chain(self.acp_reader.iter())
    }
}

#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct AttentionState {
    active: BTreeMap<ExecutionId, SessionId>,
    seen: VecDeque<String>,
    recent: VecDeque<PluginNotifyRequest>,
    pending: BTreeMap<SessionId, BTreeMap<String, PluginNotifyRequest>>,
    unpublished: BTreeMap<String, PluginNotifyRequest>,
    cursor: Option<WatchCursor>,
    /// Time sampled before subscribing or before observing a drained watch.
    /// A lagged backlog must never advance this based on processing time.
    reconcile_since_ms: Option<i64>,
}

impl AttentionState {
    fn seed_new_host(&mut self) {
        let now = now_ms();
        for notification in self
            .recent
            .iter()
            .chain(self.pending.values().flat_map(BTreeMap::values))
        {
            let event = attention(notification);
            if event.kind.is_request() || event.created_at_ms.saturating_add(TTL_MS) >= now {
                self.unpublished
                    .entry(event.id.clone())
                    .or_insert_with(|| notification.clone());
            }
        }
    }

    fn record(&mut self, notification: PluginNotifyRequest) {
        let event = attention(&notification);
        let id = event.id.clone();
        if event.kind.is_request() {
            let sid = SessionId::try_from(notification.session_id.expect("request session"))
                .expect("valid request session");
            if !event.resolved {
                let pending = self.pending.entry(sid).or_default();
                if pending.contains_key(&id) {
                    return;
                }
                pending.insert(id.clone(), notification.clone());
                self.unpublished.insert(id, notification);
                return;
            }
            if let Some(pending) = self.pending.get_mut(&sid) {
                pending.remove(&id);
                if pending.is_empty() {
                    self.pending.remove(&sid);
                }
            }
        }
        if self.seen.contains(&id) {
            return;
        }
        self.seen.push_back(id.clone());
        if self.seen.len() > 4096 {
            self.seen.pop_front();
        }
        self.recent.push_back(notification.clone());
        if self.recent.len() > HISTORY_LIMIT {
            self.recent.pop_front();
        }
        self.unpublished.insert(id, notification);
    }

    fn resolve_requests(&mut self, sid: SessionId, pending: &BTreeSet<String>) {
        let resolved: Vec<_> = self
            .pending
            .get(&sid)
            .into_iter()
            .flat_map(BTreeMap::iter)
            .filter(|(id, _)| !pending.contains(*id))
            .map(|(_, notification)| {
                let mut notification = notification.clone();
                notification
                    .attention
                    .as_mut()
                    .expect("canonical attention event")
                    .resolved = true;
                notification
            })
            .collect();
        for notification in resolved {
            // Legacy seen histories included pending request IDs.
            self.seen.retain(|id| id != &attention(&notification).id);
            self.record(notification);
        }
    }

    fn mark_seen(&mut self, id: String) {
        if self.seen.contains(&id) {
            return;
        }
        self.seen.push_back(id);
        if self.seen.len() > 4096 {
            self.seen.pop_front();
        }
    }

    fn suppress_completed(&mut self, execution: &ExecutionView) {
        self.active.remove(&execution.id);
        self.mark_seen(format!(
            "execution:{}:{}",
            execution.id,
            execution.generation.get()
        ));
    }

    fn track_execution(&mut self, execution: &ExecutionView, title: &str) {
        if execution.phase.is_terminal() {
            self.active.remove(&execution.id);
            if let Some(notification) = terminal_notification(
                execution.id,
                execution.generation.get(),
                execution.phase,
                execution.session_id,
                title,
            ) {
                self.record(notification);
            }
        } else {
            self.active.insert(execution.id, execution.session_id);
        }
    }
}

struct Observer {
    source: NotificationSource,
    state: AttentionState,
    /// Ephemeral process-local watch cursor for the in-memory ACP kernel.
    /// Never persisted to `AttentionState.cursor`, which belongs solely to the durable kernel.
    acp_cursor: Option<WatchCursor>,
    acp_reconcile_since_ms: Option<i64>,
    host: Arc<dyn HostClient>,
}

#[derive(Default)]
struct SessionChanges {
    execution_changed: bool,
    requires_snapshot: bool,
    entries: BTreeSet<i64>,
}

impl Observer {
    async fn load(source: NotificationSource, host: Arc<dyn HostClient>) -> Result<Self> {
        let state: AttentionState = match source.state.get_payload(STATE_KEY).await? {
            Some(payload) => serde_json::from_str(&payload)?,
            None => AttentionState::default(),
        };
        Ok(Self {
            source,
            state,
            acp_cursor: None,
            acp_reconcile_since_ms: None,
            host,
        })
    }

    async fn commit(&mut self, next: AttentionState) -> Result<()> {
        if next != self.state {
            self.source
                .state
                .set_payload(STATE_KEY, serde_json::to_string(&next)?)
                .await?;
            self.state = next;
        }
        Ok(())
    }

    async fn flush(&mut self) -> Result<()> {
        if self.state.unpublished.is_empty() {
            return Ok(());
        }
        let mut intents: Vec<_> = self.state.unpublished.values().collect();
        intents.sort_by_key(|intent| attention(intent).created_at_ms);
        let mut published = Vec::new();
        for intent in intents {
            if let Err(error) = self.host.notify(intent.clone()).await {
                tracing::warn!(diagnostic = %error.diagnostic.message, "attention notification publication deferred");
            } else {
                published.push(attention(intent).id.clone());
            }
        }
        if !published.is_empty() {
            // Signal after notifying so clients cannot refresh ahead of the
            // queue mutation. Retain intents if the invalidation fails.
            self.host
                .publish_event(agena_plugin_host::sdk::EventEnvelope {
                    kind: "attention.changed".into(),
                    timestamp_ms: now_ms(),
                    session_id: None,
                    payload: serde_json::json!({}),
                })
                .await?;
            let mut next = self.state.clone();
            for id in published {
                next.unpublished.remove(&id);
            }
            self.commit(next).await?;
        }
        Ok(())
    }

    async fn observe_batch<'a>(
        &mut self,
        is_acp: bool,
        changes: impl IntoIterator<Item = &'a KernelChange>,
        caught_up_at_ms: Option<i64>,
    ) -> Result<()> {
        let mut sessions = BTreeMap::<SessionId, SessionChanges>::new();
        let mut next = self.state.clone();
        let mut next_acp_cursor = None;
        for change in changes {
            if is_acp {
                next_acp_cursor = Some(change.cursor.clone());
            } else {
                next.cursor = Some(change.cursor.clone());
            }
            if !matches!(
                change.kind,
                ChangeKind::Execution | ChangeKind::Interaction | ChangeKind::Membership
            ) {
                continue;
            }
            if !change.include_in_lists {
                if change.kind == ChangeKind::Membership {
                    next.active.retain(|_, sid| *sid != change.session);
                    next.resolve_requests(change.session, &BTreeSet::new());
                }
                continue;
            }
            if change
                .list_change
                .as_ref()
                .and_then(|change| change.after.as_ref())
                .is_some_and(|session| session.is_subagent)
            {
                continue;
            }
            let pending = sessions.entry(change.session).or_default();
            if change.kind == ChangeKind::Execution {
                pending.execution_changed = true;
                pending.requires_snapshot |= change.requires_snapshot;
                pending
                    .entries
                    .extend(change.affected_entries.iter().map(|id| id.get()));
            }
        }
        if !is_acp && let Some(caught_up_at_ms) = caught_up_at_ms {
            next.reconcile_since_ms = Some(caught_up_at_ms);
        }
        for (sid, changes) in sessions {
            let Some(reader) = self.source.reader_for(sid) else {
                next.active.retain(|_, owner| *owner != sid);
                next.resolve_requests(sid, &BTreeSet::new());
                continue;
            };
            let Some(title) = session_title(reader, sid).await? else {
                next.active.retain(|_, owner| *owner != sid);
                next.resolve_requests(sid, &BTreeSet::new());
                continue;
            };
            if changes.execution_changed {
                observe_executions(
                    reader,
                    self.source.background_processes.as_ref(),
                    &mut next,
                    sid,
                    &title,
                    changes,
                )
                .await?;
            }
            reconcile_requests(reader, &mut next, sid, &title).await?;
        }
        self.commit(next).await?;
        if is_acp {
            if let Some(cursor) = next_acp_cursor {
                self.acp_cursor = Some(cursor);
            }
            if let Some(caught_up_at_ms) = caught_up_at_ms {
                self.acp_reconcile_since_ms = Some(caught_up_at_ms);
            }
        }
        Ok(())
    }

    async fn recover(
        &mut self,
        durable_snapshot: Option<(Option<WatchCursor>, i64)>,
        acp_snapshot: Option<(Option<WatchCursor>, i64)>,
        new_host: bool,
    ) -> Result<()> {
        let mut next = self.state.clone();
        if let Some((head, opened_at)) = durable_snapshot {
            if let Some(since) = next.reconcile_since_ms {
                reconcile_terminals(
                    &self.source.reader,
                    self.source.background_processes.as_ref(),
                    &mut next,
                    since.min(opened_at),
                )
                .await?;
            }
            next.cursor = head;
            next.reconcile_since_ms = Some(opened_at);
        }
        if let Some((_, opened_at)) = &acp_snapshot
            && let (Some(acp_reader), Some(since)) =
                (&self.source.acp_reader, self.acp_reconcile_since_ms)
        {
            reconcile_terminals(
                acp_reader,
                self.source.background_processes.as_ref(),
                &mut next,
                since.min(*opened_at),
            )
            .await?;
        }
        let mut titles = BTreeMap::new();
        let mut live = BTreeSet::new();
        for reader in self.source.all_readers() {
            let mut before = None;
            loop {
                let page = reader
                    .query_summaries(SummaryQuery {
                        states: vec![
                            SessionStateKind::Running,
                            SessionStateKind::AwaitingInteraction,
                        ],
                        include_global: true,
                        exclude_subagents: true,
                        limit: PAGE_SIZE,
                        before,
                        ..Default::default()
                    })
                    .await?;
                for summary in &page.sessions {
                    titles.insert(summary.id, Some(summary.title.clone()));
                    let mut cursor = None;
                    loop {
                        let work = reader
                            .active_executions(summary.id, cursor, PAGE_SIZE)
                            .await?;
                        for execution in &work.executions {
                            live.insert(execution.id);
                            next.active.insert(execution.id, summary.id);
                        }
                        if !work.has_more {
                            break;
                        }
                        cursor = work.next;
                    }
                }
                if !page.has_more {
                    break;
                }
                before = page.next;
            }
        }
        let mut sessions: BTreeSet<_> = titles.keys().copied().collect();
        sessions.extend(next.pending.keys().copied());
        let mut previous = BTreeMap::<SessionId, Vec<ExecutionId>>::new();
        for (&id, &sid) in &next.active {
            if !live.contains(&id) {
                sessions.insert(sid);
                previous.entry(sid).or_default().push(id);
            }
        }
        for sid in sessions {
            let reader = self.source.reader_for(sid);
            let title = match titles.remove(&sid) {
                Some(title) => title,
                None => match reader {
                    Some(reader) => session_title(reader, sid).await?,
                    None => None,
                },
            };
            let ids = previous.remove(&sid).unwrap_or_default();
            if let (Some(reader), Some(title)) = (reader, title) {
                for id in ids {
                    reconcile_execution(
                        reader,
                        self.source.background_processes.as_ref(),
                        &mut next,
                        sid,
                        id,
                        &title,
                    )
                    .await?;
                }
                reconcile_requests(reader, &mut next, sid, &title).await?;
            } else {
                for id in ids {
                    next.active.remove(&id);
                }
                next.resolve_requests(sid, &BTreeSet::new());
            }
        }
        if new_host {
            next.seed_new_host();
        }
        self.commit(next).await?;
        if let Some((head, opened_at)) = acp_snapshot {
            self.acp_cursor = head;
            self.acp_reconcile_since_ms = Some(opened_at);
        }
        Ok(())
    }

    async fn watch(&mut self, new_host: bool) -> Result<(KernelWatch, Option<KernelWatch>)> {
        let opened_at = now_ms();
        let watch = self.source.reader.watch_all(self.state.cursor.clone())?;
        let acp_watch = self
            .source
            .acp_reader
            .as_ref()
            .map(|reader| reader.watch_all(self.acp_cursor.clone()))
            .transpose()?;
        let durable_snapshot = watch
            .needs_snapshot()
            .then(|| (watch.head().cloned(), opened_at));
        let acp_snapshot = acp_watch.as_ref().and_then(|watch| {
            watch
                .needs_snapshot()
                .then(|| (watch.head().cloned(), opened_at))
        });
        if durable_snapshot.is_some() || acp_snapshot.is_some() || new_host {
            self.recover(durable_snapshot, acp_snapshot, new_host)
                .await?;
        }
        if acp_watch.is_some() && self.acp_reconcile_since_ms.is_none() {
            self.acp_reconcile_since_ms = Some(opened_at);
        }
        Ok((watch, acp_watch))
    }
}

async fn recv_optional(
    watch: &mut Option<KernelWatch>,
) -> std::result::Result<ReadView<KernelChange>, WatchError> {
    match watch.as_mut() {
        Some(watch) => watch.recv().await,
        None => std::future::pending().await,
    }
}

pub(super) async fn start(
    source: NotificationSource,
    host: Arc<dyn HostClient>,
) -> Result<JoinHandle<()>> {
    let ownership = observer_ownership(source.state.path());
    Ok(tokio::spawn(async move {
        let _ownership = ownership.lock().await;
        let mut observer = loop {
            match Observer::load(source.clone(), host.clone()).await {
                Ok(current) => break current,
                Err(error) => tracing::warn!(%error, "attention history reload deferred"),
            }
            tokio::time::sleep(Duration::from_secs(5)).await;
        };
        let mut new_host = true;
        let mut recovery = tokio::time::interval_at(
            tokio::time::Instant::now() + Duration::from_secs(30),
            Duration::from_secs(30),
        );
        recovery.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            let (mut watch, mut acp_watch) = match observer.watch(new_host).await {
                Ok(watches) => watches,
                Err(error) => {
                    tracing::warn!(%error, "attention watch recovery deferred");
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    continue;
                }
            };
            new_host = false;
            flush_attention(&mut observer).await;
            loop {
                tokio::select! {
                    _ = recovery.tick() => {
                        if let Err(error) = observer.recover(None, None, false).await {
                            tracing::warn!(%error, "attention reconciliation deferred");
                        }
                    }
                    change = watch.recv() => match change {
                        Ok(change) => {
                            let (batch, caught_up_at_ms) = collect_changes(&mut watch, change);
                            if let Err(error) = observer.observe_batch(false, batch.iter().map(|change| &**change), caught_up_at_ms).await {
                                tracing::warn!(%error, "attention observation deferred");
                                // Reopen from the last committed cursor so a read
                                // or persistence failure never skips a change.
                                tokio::time::sleep(Duration::from_secs(1)).await;
                                break;
                            }
                        }
                        Err(WatchError::Closed) => return,
                        Err(WatchError::Reset { .. }) => break,
                    },
                    change = recv_optional(&mut acp_watch) => match change {
                        Ok(change) => {
                            let Some(active_acp_watch) = acp_watch.as_mut() else {
                                continue;
                            };
                            let (batch, caught_up_at_ms) = collect_changes(active_acp_watch, change);
                            if let Err(error) = observer.observe_batch(true, batch.iter().map(|change| &**change), caught_up_at_ms).await {
                                tracing::warn!(%error, "ACP attention observation deferred");
                                tokio::time::sleep(Duration::from_secs(1)).await;
                                break;
                            }
                        }
                        Err(WatchError::Closed) => {
                            acp_watch = None;
                        }
                        Err(WatchError::Reset { .. }) => break,
                    }
                }
                flush_attention(&mut observer).await;
            }
        }
    }))
}

fn collect_changes(
    watch: &mut KernelWatch,
    first: ReadView<KernelChange>,
) -> (Vec<ReadView<KernelChange>>, Option<i64>) {
    let mut changes = vec![first];
    while changes.len() < CHANGE_BATCH_SIZE {
        let checked_at = now_ms();
        match watch.try_recv() {
            Ok(Some(change)) => changes.push(change),
            Ok(None) => return (changes, Some(checked_at)),
            Err(_) => break,
        }
    }
    (changes, None)
}

async fn flush_attention(observer: &mut Observer) {
    if let Err(error) = observer.flush().await {
        tracing::warn!(%error, "attention publication checkpoint deferred");
    }
}

async fn session_title(reader: &KernelReader, sid: SessionId) -> Result<Option<String>> {
    match reader.summary(sid).await {
        Ok(summary) if summary.relation_kind != SessionRelationKind::Subagent => {
            Ok(Some(summary.title.clone()))
        }
        Ok(_) | Err(KernelError::NotFound(_)) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

async fn observe_executions(
    reader: &KernelReader,
    background_processes: Option<&BackgroundProcessProbe>,
    state: &mut AttentionState,
    sid: SessionId,
    title: &str,
    changes: SessionChanges,
) -> Result<()> {
    let mut ids = BTreeSet::new();
    let entries = changes.entries.into_iter().collect::<Vec<_>>();
    for chunk in entries.chunks(32) {
        let batch = reader.history_by_ids(sid, chunk).await?;
        ids.extend(
            batch
                .entries
                .iter()
                .filter_map(|entry| (entry.origin_session_id == sid).then_some(entry.execution_id)),
        );
    }
    if changes.requires_snapshot || ids.is_empty() {
        ids.extend(
            state
                .active
                .iter()
                .filter_map(|(id, owner)| (*owner == sid).then_some(*id)),
        );
        let mut cursor = None;
        loop {
            let work = reader.active_executions(sid, cursor, PAGE_SIZE).await?;
            for execution in &work.executions {
                state.active.insert(execution.id, sid);
                ids.remove(&execution.id);
            }
            if !work.has_more {
                break;
            }
            cursor = work.next;
        }
    }
    for id in ids {
        reconcile_execution(reader, background_processes, state, sid, id, title).await?;
    }
    Ok(())
}

async fn awaiting_background_work(
    reader: &KernelReader,
    background_processes: Option<&BackgroundProcessProbe>,
    sid: SessionId,
) -> Result<bool> {
    let is_acp = agena_domain::is_acp_session_id(sid.get());
    if background_processes.is_some_and(|probe| probe(sid, is_acp)) {
        return Ok(true);
    }
    let activities = reader
        .background_activities(Some(sid), None, true, 64)
        .await?;
    if activities.iter().any(|activity| {
        matches!(
            activity.start.kind,
            BackgroundActivityKind::Process
                | BackgroundActivityKind::Agent
                | BackgroundActivityKind::Monitor
        )
    }) {
        return Ok(true);
    }
    let deliveries = reader.pending_deliveries(sid, None, 32).await?;
    if deliveries.iter().any(|delivery| {
        delivery.target_execution.is_none()
            && delivery
                .payload
                .get("kind")
                .and_then(serde_json::Value::as_str)
                != Some("agent_message")
            && delivery
                .payload
                .get("wake")
                .and_then(serde_json::Value::as_bool)
                != Some(false)
    }) {
        return Ok(true);
    }
    let active = reader.active_executions(sid, None, 1).await?;
    Ok(!active.executions.is_empty())
}

/// Native external-agent history imported via `ImportExternalAgent` writes
/// pre-succeeded attempts directly with `owner_epoch = None` and
/// `created_at_ms = now`. Live executions claimed by Agena always retain a
/// non-null `owner_epoch` through completion.
async fn is_imported_history_attempt(
    reader: &KernelReader,
    sid: SessionId,
    id: ExecutionId,
    generation: AttemptGeneration,
) -> Result<bool> {
    match reader.execution_attempt(sid, id, generation).await {
        Ok(attempt) => Ok(attempt.owner_epoch.is_none()),
        Err(KernelError::NotFound(_)) => Ok(true),
        Err(error) => Err(error.into()),
    }
}

async fn reconcile_execution(
    reader: &KernelReader,
    background_processes: Option<&BackgroundProcessProbe>,
    state: &mut AttentionState,
    sid: SessionId,
    id: ExecutionId,
    title: &str,
) -> Result<()> {
    match reader.execution(sid, id).await {
        Ok(execution) => {
            if execution.phase == ExecutionPhase::Succeeded {
                if is_imported_history_attempt(reader, sid, execution.id, execution.generation)
                    .await?
                {
                    state.active.remove(&execution.id);
                    return Ok(());
                }
                if awaiting_background_work(reader, background_processes, sid).await? {
                    state.suppress_completed(&execution);
                    return Ok(());
                }
            }
            state.track_execution(&execution, title);
        }
        Err(KernelError::NotFound(_)) => {
            state.active.remove(&id);
        }
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

async fn reconcile_terminals(
    reader: &KernelReader,
    background_processes: Option<&BackgroundProcessProbe>,
    state: &mut AttentionState,
    since_ms: i64,
) -> Result<()> {
    let mut before = None;
    loop {
        let page = reader
            .query_summaries(SummaryQuery {
                include_global: true,
                exclude_subagents: true,
                limit: PAGE_SIZE,
                before,
                ..Default::default()
            })
            .await?;
        for summary in &page.sessions {
            if summary.updated_at_ms < since_ms {
                return Ok(());
            }
            let awaiting_background =
                awaiting_background_work(reader, background_processes, summary.id).await?;
            let mut cursor = None;
            let mut checked = BTreeSet::new();
            loop {
                let history = reader.history(summary.id, cursor, PAGE_SIZE).await?;
                for entry in &history.entries {
                    if entry.origin_session_id == summary.id && entry.created_at_ms >= since_ms {
                        if !entry.execution_phase.is_terminal() {
                            continue;
                        }
                        if !checked.insert((entry.execution_id, entry.execution_generation)) {
                            continue;
                        }
                        let notification_id = format!(
                            "execution:{}:{}",
                            entry.execution_id,
                            entry.execution_generation.get()
                        );
                        if state.seen.contains(&notification_id) {
                            continue;
                        }
                        if entry.execution_phase == ExecutionPhase::Succeeded {
                            if is_imported_history_attempt(
                                reader,
                                summary.id,
                                entry.execution_id,
                                entry.execution_generation,
                            )
                            .await?
                            {
                                continue;
                            }
                            if awaiting_background {
                                state.mark_seen(notification_id);
                                continue;
                            }
                        }
                        if let Some(notification) = terminal_notification(
                            entry.execution_id,
                            entry.execution_generation.get(),
                            entry.execution_phase,
                            summary.id,
                            &summary.title,
                        ) {
                            state.record(notification);
                        }
                    }
                }
                // History is newest first across pages. An older, previously
                // active execution is reconciled by ID in recover().
                if !history.has_more
                    || history
                        .entries
                        .iter()
                        .all(|entry| entry.created_at_ms < since_ms)
                {
                    break;
                }
                cursor = history.next;
            }
        }
        if !page.has_more {
            return Ok(());
        }
        before = page.next;
    }
}

fn attention(notification: &PluginNotifyRequest) -> &AttentionNotification {
    notification
        .attention
        .as_ref()
        .expect("canonical attention event")
}
fn notification(
    id: String,
    kind: AttentionKind,
    sid: SessionId,
    title: &str,
    created_at_ms: i64,
) -> PluginNotifyRequest {
    PluginNotifyRequest {
        attention: Some(AttentionNotification {
            id,
            kind,
            created_at_ms,
            resolved: false,
        }),
        session_id: Some(sid.get()),
        title: title.chars().take(120).collect(),
        body: match kind {
            AttentionKind::Completed => "AI has finished replying.",
            AttentionKind::Failed => "AI stopped with an error.",
            AttentionKind::Cancelled => "AI execution was interrupted.",
            AttentionKind::Permission => "AI needs your approval to continue.",
            AttentionKind::Question => "AI is waiting for your answer.",
            AttentionKind::Custom => "Agena notification.",
        }
        .to_owned(),
        severity: match kind {
            AttentionKind::Completed => "success",
            AttentionKind::Failed => "error",
            _ => "warning",
        }
        .to_owned(),
        actions: Vec::new(),
    }
}

fn terminal_notification(
    id: ExecutionId,
    generation: i64,
    phase: ExecutionPhase,
    sid: SessionId,
    title: &str,
) -> Option<PluginNotifyRequest> {
    let kind = match phase {
        ExecutionPhase::Succeeded => AttentionKind::Completed,
        ExecutionPhase::Failed | ExecutionPhase::Interrupted => AttentionKind::Failed,
        ExecutionPhase::Cancelled => AttentionKind::Cancelled,
        _ => return None,
    };
    Some(notification(
        format!("execution:{id}:{generation}"),
        kind,
        sid,
        title,
        now_ms(),
    ))
}

async fn reconcile_requests(
    reader: &KernelReader,
    state: &mut AttentionState,
    sid: SessionId,
    title: &str,
) -> Result<()> {
    let mut pending = BTreeSet::new();
    let mut cursor = None;
    loop {
        let page = reader.pending_interactions(sid, cursor, PAGE_SIZE).await?;
        for request in &page.interactions {
            if request.decision.is_some() {
                continue;
            }
            let id = format!("request:{}:{}", sid.get(), request.id.get());
            pending.insert(id.clone());
            let kind = match request.request {
                InteractionRequest::Permission { .. } => AttentionKind::Permission,
                InteractionRequest::Input { .. } => AttentionKind::Question,
            };
            state.record(notification(id, kind, sid, title, request.created_at_ms));
        }
        if !page.has_more {
            break;
        }
        cursor = page.next;
    }
    state.resolve_requests(sid, &pending);
    Ok(())
}

#[cfg(test)]
mod tests;
