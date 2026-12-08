//! Ephemeral runtime live signals (v2, design 14.3).
//!
//! Durable session updates use the bounded
//! `agena_storage::kernel::KernelChange` feed. This module carries
//! runtime signals that are not session parts: background-activity changes,
//! plugin-published events, and tool-registry changes. They are observer
//! notification only: never persisted, never replayed, no causality chain.
//! A consumer must never rely on receiving every signal (the channel is
//! bounded; overflow surfaces as [`RuntimeLiveSignalItem::Lagged`]).

use std::future::Future;
use std::pin::Pin;
use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

use agena_domain::BackgroundActivityChangedEvent;
use agena_plugin_host::PluginKey;
use tokio::sync::broadcast;

/// One ephemeral runtime signal for in-process presentation consumers.
#[derive(Debug, Clone)]
pub enum RuntimeLiveSignal {
    /// A background activity started, updated, or finished.
    Activity(Box<BackgroundActivityChangedEvent>),
    /// A plugin published an event for presentation consumers.
    Plugin {
        session_id: Option<i64>,
        plugin_id: PluginKey,
        kind_label: String,
        payload: serde_json::Value,
    },
    /// The plugin tool registry changed.
    ToolRegistryChanged(Box<agena_plugin_host::sdk::host_api::ToolRegistryChangedEvent>),
}

/// Item received on a live signal subscription.
#[derive(Debug, Clone)]
pub enum RuntimeLiveSignalItem {
    Signal(RuntimeLiveSignal),
    /// The signal channel overflowed; consumers must re-read state (14.4).
    Lagged(u64),
}

/// A live subscription to runtime signals.
pub trait RuntimeLiveSignalSubscription: Send {
    fn recv<'a>(
        &'a mut self,
    ) -> Pin<Box<dyn Future<Output = Option<RuntimeLiveSignalItem>> + Send + 'a>>;
}

/// Stable live-signal port replacing the v1 runtime event stream for
/// ephemeral signals (14.3, D11). Session data does not flow through here —
/// it uses the kernel change feed.
pub trait RuntimeLiveSignalService: Send + Sync {
    fn subscribe(&self) -> Box<dyn RuntimeLiveSignalSubscription>;
    /// Cheap mutation observers run before publication. Resource clocks must
    /// not depend on an asynchronous consumer keeping up with the stream.
    fn observe(
        &self,
        _observer: RuntimeLiveSignalObserver,
    ) -> Option<RuntimeLiveSignalObservation> {
        None
    }
}

/// Callback invoked synchronously when a runtime live signal is broadcast.
pub type RuntimeLiveSignalObserver = Arc<dyn Fn(&RuntimeLiveSignal) + Send + Sync>;

/// RAII guard that unregisters a `RuntimeLiveSignalObserver` when dropped.
pub struct RuntimeLiveSignalObservation {
    cleanup: Box<dyn Fn() + Send + Sync>,
}

impl Drop for RuntimeLiveSignalObservation {
    fn drop(&mut self) {
        (self.cleanup)();
    }
}

/// A `tokio::sync::broadcast`-backed live signal stream.
#[derive(Clone)]
pub(crate) struct LiveSignalHub {
    tx: broadcast::Sender<RuntimeLiveSignal>,
    observers: Arc<Mutex<BTreeMap<u64, RuntimeLiveSignalObserver>>>,
    next_observer: Arc<AtomicU64>,
}

impl std::fmt::Debug for LiveSignalHub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiveSignalHub")
            .field("subscribers", &self.tx.receiver_count())
            .finish_non_exhaustive()
    }
}

impl LiveSignalHub {
    pub(crate) fn new(capacity: usize) -> Self {
        let (tx, _rx) = broadcast::channel(capacity);
        Self {
            tx,
            observers: Arc::new(Mutex::new(BTreeMap::new())),
            next_observer: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Publish one signal to every subscriber. If the channel is full the
    /// oldest unread signals are dropped and subscribers observe `Lagged`
    /// (14.4); the signal itself is never persisted.
    pub(crate) fn emit(&self, signal: RuntimeLiveSignal) {
        self.observe_mutation(&signal);
        self.broadcast(signal);
    }

    /// Advance synchronous resource clocks even when presentation updates are
    /// coalesced. A fresh HTTP read must never inherit an old ETag while a log
    /// notification is waiting for its publication window.
    pub(crate) fn observe_mutation(&self, signal: &RuntimeLiveSignal) {
        let observers = self
            .observers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .cloned()
            .collect::<Vec<_>>();
        for observer in observers {
            observer(signal);
        }
    }

    /// Deliver an already-observed mutation. Callers must preserve order for
    /// a resource and must not replay obsolete updates after terminal events.
    pub(crate) fn broadcast(&self, signal: RuntimeLiveSignal) {
        if self.tx.send(signal).is_err() {
            tracing::debug!("runtime live signal had no active subscribers");
        }
    }

    pub(crate) fn observe(
        &self,
        observer: RuntimeLiveSignalObserver,
    ) -> RuntimeLiveSignalObservation {
        let id = self.next_observer.fetch_add(1, Ordering::Relaxed);
        self.observers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, observer);
        let observers = Arc::downgrade(&self.observers);
        RuntimeLiveSignalObservation {
            cleanup: Box::new(move || {
                if let Some(observers) = observers.upgrade() {
                    observers
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .remove(&id);
                }
            }),
        }
    }

    /// Subscribe to the stream. Returns `None` when no Tokio runtime is
    /// available (CLI one-shot compositions stay safe).
    pub(crate) fn subscribe(&self) -> Option<Box<dyn RuntimeLiveSignalSubscription + Send>> {
        tokio::runtime::Handle::try_current().ok()?;
        Some(Box::new(LiveSignalSubscription {
            rx: self.tx.subscribe(),
        }))
    }
}

struct LiveSignalSubscription {
    rx: broadcast::Receiver<RuntimeLiveSignal>,
}

impl RuntimeLiveSignalSubscription for LiveSignalSubscription {
    fn recv<'a>(
        &'a mut self,
    ) -> Pin<Box<dyn Future<Output = Option<RuntimeLiveSignalItem>> + Send + 'a>> {
        Box::pin(async move {
            match self.rx.recv().await {
                Ok(signal) => Some(RuntimeLiveSignalItem::Signal(signal)),
                Err(broadcast::error::RecvError::Lagged(skipped)) => {
                    Some(RuntimeLiveSignalItem::Lagged(skipped))
                }
                Err(broadcast::error::RecvError::Closed) => None,
            }
        })
    }
}
