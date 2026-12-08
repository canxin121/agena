//! Effect-owned typed event pipelines inspired by Cordis composition modes.
//!
//! Pipelines define composition semantics only. They do not grant authority:
//! Runtime permission checks remain authoritative, and live events are not
//! durable state. Handler registrations belong to exact plugin generations and
//! disappear automatically when the owning `PluginEffectScope` disposes.

use portable_atomic::AtomicU64;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, Weak};

use serde::{Deserialize, Serialize};

use crate::effect_scope::{PluginEffectHandle, PluginEffectScope};
use crate::sdk::PluginKey;

/// Boxed future returned by an event pipeline handler.
pub type PluginEventFuture<T> = Pin<Box<dyn Future<Output = T> + Send + 'static>>;

/// Composition mode describing how handlers on an event pipeline combine results.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginEventMode {
    /// Run handlers sequentially, collecting errors without short-circuiting.
    Observe,
    /// Run handlers concurrently, collecting errors after all complete.
    ParallelObserve,
    /// Run handlers sequentially until the first returns `Some(value)`.
    Bail,
    /// Thread a value sequentially through handlers that each transform it.
    Transform,
    /// Thread a value through handlers that may either transform it or bail early.
    TransformBail,
    /// Wrap a terminal action in nested middleware handlers.
    Around,
    /// Run guard handlers sequentially until one denies the action.
    Guard,
}

/// Metadata describing a named event pipeline exposed by the host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginEventDefinition {
    /// Stable event identifier.
    pub id: String,
    /// Composition semantics used to dispatch handlers.
    pub mode: PluginEventMode,
    /// Whether events emitted on this pipeline are durably persisted.
    #[serde(default)]
    pub durable: bool,
    /// Whether handlers can be scoped to a subset of sessions or contexts.
    #[serde(default)]
    pub scoped: bool,
}

/// Error-handling strategy for transform pipelines when a handler returns `Err`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginPipelineFailurePolicy {
    /// Stop dispatch immediately and return the handler error.
    Abort,
    /// Record the failure, restore the pre-handler value, and continue with remaining handlers.
    Continue,
}

/// Error-handling strategy for [`PluginGuardPipeline`] when a guard handler returns `Err`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginGuardErrorPolicy {
    /// Fail closed by converting the handler error into a guard denial.
    Deny,
    /// Record the failure and continue evaluating subsequent guards.
    Ignore,
}

/// Inspection metadata describing one registered pipeline handler.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginPipelineHandlerDescriptor {
    /// Canonical key of the plugin owning the handler.
    pub owner: PluginKey,
    /// Label identifying the handler within its plugin.
    pub id: String,
    /// Higher-priority handlers run before lower-priority handlers.
    pub priority: i32,
    /// Monotonic registration sequence used as a deterministic tie-breaker.
    pub registration: u64,
}

impl PluginPipelineHandlerDescriptor {
    fn sort_key(&self) -> (std::cmp::Reverse<i32>, u64, String, &str) {
        (
            std::cmp::Reverse(self.priority),
            self.registration,
            self.owner.to_string(),
            self.id.as_str(),
        )
    }
}

/// Diagnostic record of a single handler failure during pipeline dispatch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginPipelineFailure {
    /// Canonical key of the plugin whose handler failed.
    pub owner: PluginKey,
    /// Label of the failing handler.
    pub handler_id: String,
    /// Failure message returned by the handler or scope registration.
    pub message: String,
}

impl PluginPipelineFailure {
    fn new(meta: &PluginPipelineHandlerDescriptor, message: String) -> Self {
        Self {
            owner: meta.owner.clone(),
            handler_id: meta.id.clone(),
            message,
        }
    }
}

/// Error returned when pipeline registration fails or an abort-on-error pipeline halts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginPipelineError {
    /// Structured details of the failing handler.
    pub failure: PluginPipelineFailure,
}

impl std::fmt::Display for PluginPipelineError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "pipeline handler `{}/{}` failed: {}",
            self.failure.owner, self.failure.handler_id, self.failure.message
        )
    }
}

impl std::error::Error for PluginPipelineError {}

type RemoveHandler = Box<dyn FnOnce() + Send + 'static>;

/// Handle for a registered pipeline handler that can be explicitly disposed.
pub struct PluginPipelineRegistration {
    descriptor: PluginPipelineHandlerDescriptor,
    owner: Weak<PluginEffectScope>,
    effect: PluginEffectHandle,
    remove: Mutex<Option<RemoveHandler>>,
}

impl std::fmt::Debug for PluginPipelineRegistration {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PluginPipelineRegistration")
            .field("descriptor", &self.descriptor)
            .finish_non_exhaustive()
    }
}

impl PluginPipelineRegistration {
    /// Return the handler's [`PluginPipelineHandlerDescriptor`].
    pub fn descriptor(&self) -> &PluginPipelineHandlerDescriptor {
        &self.descriptor
    }

    /// Return the monotonic registration sequence number for this handler.
    pub fn generation(&self) -> u64 {
        self.descriptor.registration
    }

    /// Unregister the handler immediately and release its owning effect handle.
    pub async fn dispose(self) -> Result<(), String> {
        if let Some(remove) = self
            .remove
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
        {
            remove();
        }
        if let Some(owner) = self.owner.upgrade() {
            owner.release_handle(&self.effect);
        }
        Ok(())
    }
}

/// Outcome summary from dispatching a [`PluginObservePipeline`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginObserveReport {
    /// Total number of handlers invoked.
    pub attempted: usize,
    /// Number of handlers that returned `Ok(())`.
    pub completed: usize,
    /// Failures returned by handlers that errored or panicked.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failures: Vec<PluginPipelineFailure>,
}

/// Outcome summary from dispatching a [`PluginBailPipeline`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginBailReport<O> {
    /// First `Some(value)` returned by a handler, or `None` if none bailed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<O>,
    /// Failures recorded before bailing or completing.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failures: Vec<PluginPipelineFailure>,
}

/// Outcome summary from dispatching a [`PluginTransformPipeline`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginTransformReport<T> {
    /// Final transformed value.
    pub value: T,
    /// Non-fatal failures recorded under [`PluginPipelineFailurePolicy::Continue`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failures: Vec<PluginPipelineFailure>,
}

/// Control flow returned by a [`PluginTransformBailPipeline`] handler.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PluginTransformBailControl<T, B> {
    /// Pass the transformed value to the next handler.
    Continue(T),
    /// Short-circuit the pipeline immediately with bail value `B`.
    Bail(B),
}

/// Terminal outcome of a [`PluginTransformBailPipeline`] dispatch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PluginTransformBailOutcome<T, B> {
    /// All handlers ran to completion, producing the final value `T`.
    Continue(T),
    /// A handler short-circuited the pipeline with bail value `B`.
    Bail(B),
}

/// Outcome summary from dispatching a [`PluginTransformBailPipeline`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginTransformBailReport<T, B> {
    /// Whether the pipeline completed with a transformed value or bailed early.
    pub outcome: PluginTransformBailOutcome<T, B>,
    /// Non-fatal failures recorded under [`PluginPipelineFailurePolicy::Continue`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failures: Vec<PluginPipelineFailure>,
}

/// Decision returned by a [`PluginGuardPipeline`] handler.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum PluginGuardDecision {
    /// Allow evaluation to proceed to the next guard.
    Abstain,
    /// Block the guarded operation with a machine-readable `code` and `reason`.
    Deny { code: String, reason: String },
}

/// Outcome summary from dispatching a [`PluginGuardPipeline`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginGuardReport {
    /// First denial emitted by a guard (or error under fail-closed policy), if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub denial: Option<PluginGuardDenial>,
    /// Handler errors encountered during evaluation.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failures: Vec<PluginPipelineFailure>,
}

/// Details of a denial produced by a [`PluginGuardPipeline`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginGuardDenial {
    /// Canonical key of the plugin whose guard denied the operation.
    pub owner: PluginKey,
    /// Label of the denying guard handler.
    pub handler_id: String,
    /// Machine-readable denial code.
    pub code: String,
    /// Human-readable denial reason.
    pub reason: String,
}

struct Handler<Cb> {
    meta: PluginPipelineHandlerDescriptor,
    callback: Cb,
}

fn sort_handlers<Cb>(handlers: &mut [Handler<Cb>]) {
    handlers.sort_by(|left, right| left.meta.sort_key().cmp(&right.meta.sort_key()));
}

fn next_registration(counter: &AtomicU64) -> u64 {
    counter.fetch_add(1, Ordering::AcqRel)
}

fn register_owned<Cb: Send + Sync + 'static>(
    handlers: &Arc<Mutex<Vec<Handler<Cb>>>>,
    counter: &AtomicU64,
    owner: &Arc<PluginEffectScope>,
    priority: i32,
    label: impl Into<String>,
    callback: Cb,
) -> Result<PluginPipelineRegistration, PluginPipelineError> {
    let label = label.into();
    let registration = next_registration(counter);
    let descriptor = PluginPipelineHandlerDescriptor {
        owner: owner.plugin_id().clone(),
        id: label.clone(),
        priority,
        registration,
    };
    handlers
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .push(Handler {
            meta: descriptor.clone(),
            callback,
        });

    let weak_handlers = Arc::downgrade(handlers);
    let remove_for_effect: RemoveHandler = Box::new(move || {
        if let Some(handlers) = weak_handlers.upgrade() {
            handlers
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .retain(|handler| handler.meta.registration != registration);
        }
    });
    let shared_remove = Arc::new(Mutex::new(Some(remove_for_effect)));
    let effect_remove = Arc::clone(&shared_remove);
    let effect = match owner.own_sync("event.handler", label, move || {
        if let Some(remove) = effect_remove
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
        {
            remove();
        }
        Ok(())
    }) {
        Ok(effect) => effect,
        Err(error) => {
            handlers
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .retain(|handler| handler.meta.registration != registration);
            return Err(PluginPipelineError {
                failure: PluginPipelineFailure::new(&descriptor, error.to_string()),
            });
        }
    };
    let manual_remove = Arc::clone(&shared_remove);
    Ok(PluginPipelineRegistration {
        descriptor,
        owner: Arc::downgrade(owner),
        effect,
        remove: Mutex::new(Some(Box::new(move || {
            if let Some(remove) = manual_remove
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take()
            {
                remove();
            }
        }))),
    })
}

type ObserveCallback<I> = Arc<dyn Fn(I) -> PluginEventFuture<Result<(), String>> + Send + Sync>;

/// Fan-out observation pipeline running handlers either sequentially or in parallel.
pub struct PluginObservePipeline<I> {
    handlers: Arc<Mutex<Vec<Handler<ObserveCallback<I>>>>>,
    next: AtomicU64,
    parallel: bool,
}

impl<I> PluginObservePipeline<I>
where
    I: Clone + Send + 'static,
{
    /// Create a new observe pipeline; set `parallel = true` for concurrent dispatch.
    pub fn new(parallel: bool) -> Self {
        Self {
            handlers: Arc::new(Mutex::new(Vec::new())),
            next: AtomicU64::new(1),
            parallel,
        }
    }

    /// Register an observe handler owned by `owner` at the given `priority`.
    pub fn register<F, Fut>(
        &self,
        owner: &Arc<PluginEffectScope>,
        priority: i32,
        label: impl Into<String>,
        callback: F,
    ) -> Result<PluginPipelineRegistration, PluginPipelineError>
    where
        F: Fn(I) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<(), String>> + Send + 'static,
    {
        register_owned(
            &self.handlers,
            &self.next,
            owner,
            priority,
            label,
            Arc::new(move |input| Box::pin(callback(input))),
        )
    }

    /// Dispatch `input` to all registered handlers and return the aggregate report.
    pub async fn dispatch(&self, input: I) -> PluginObserveReport {
        let mut handlers = self
            .handlers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .map(|handler| Handler {
                meta: handler.meta.clone(),
                callback: Arc::clone(&handler.callback),
            })
            .collect::<Vec<_>>();
        sort_handlers(&mut handlers);
        let attempted = handlers.len();
        if !self.parallel {
            let mut report = PluginObserveReport {
                attempted,
                ..Default::default()
            };
            for handler in handlers {
                match (handler.callback)(input.clone()).await {
                    Ok(()) => report.completed += 1,
                    Err(error) => report
                        .failures
                        .push(PluginPipelineFailure::new(&handler.meta, error)),
                }
            }
            return report;
        }
        let mut tasks = tokio::task::JoinSet::new();
        for handler in handlers {
            let input = input.clone();
            tasks.spawn(async move {
                let result = (handler.callback)(input).await;
                (handler.meta, result)
            });
        }
        let mut report = PluginObserveReport {
            attempted,
            ..Default::default()
        };
        while let Some(result) = tasks.join_next().await {
            match result {
                Ok((_, Ok(()))) => report.completed += 1,
                Ok((meta, Err(error))) => report
                    .failures
                    .push(PluginPipelineFailure::new(&meta, error)),
                Err(error) => report.failures.push(PluginPipelineFailure {
                    owner: "agena.host".parse().expect("host key"),
                    handler_id: "parallel_join".into(),
                    message: error.to_string(),
                }),
            }
        }
        report
            .failures
            .sort_by(|a, b| a.owner.cmp(&b.owner).then(a.handler_id.cmp(&b.handler_id)));
        report
    }

    /// Return descriptors of all currently registered handlers in dispatch order.
    pub fn inventory(&self) -> Vec<PluginPipelineHandlerDescriptor> {
        inventory(&self.handlers)
    }
}

type BailCallback<I, O> =
    Arc<dyn Fn(I) -> PluginEventFuture<Result<Option<O>, String>> + Send + Sync>;

/// Short-circuiting pipeline that returns the first `Some(O)` produced by a handler.
pub struct PluginBailPipeline<I, O> {
    handlers: Arc<Mutex<Vec<Handler<BailCallback<I, O>>>>>,
    next: AtomicU64,
}

impl<I, O> Default for PluginBailPipeline<I, O>
where
    I: Clone + Send + 'static,
    O: Send + 'static,
{
    fn default() -> Self {
        Self::new()
    }
}

impl<I, O> PluginBailPipeline<I, O>
where
    I: Clone + Send + 'static,
    O: Send + 'static,
{
    /// Create an empty bail pipeline.
    pub fn new() -> Self {
        Self {
            handlers: Arc::new(Mutex::new(Vec::new())),
            next: AtomicU64::new(1),
        }
    }

    /// Register a bail handler owned by `owner` at the given `priority`.
    pub fn register<F, Fut>(
        &self,
        owner: &Arc<PluginEffectScope>,
        priority: i32,
        label: impl Into<String>,
        callback: F,
    ) -> Result<PluginPipelineRegistration, PluginPipelineError>
    where
        F: Fn(I) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Option<O>, String>> + Send + 'static,
    {
        register_owned(
            &self.handlers,
            &self.next,
            owner,
            priority,
            label,
            Arc::new(move |input| Box::pin(callback(input))),
        )
    }

    /// Dispatch `input` in priority order until a handler returns `Some(value)` or all finish.
    pub async fn dispatch(&self, input: I) -> PluginBailReport<O> {
        let mut handlers = clone_handlers(&self.handlers);
        sort_handlers(&mut handlers);
        let mut failures = Vec::new();
        for handler in handlers {
            match (handler.callback)(input.clone()).await {
                Ok(Some(value)) => {
                    return PluginBailReport {
                        value: Some(value),
                        failures,
                    };
                }
                Ok(None) => {}
                Err(error) => failures.push(PluginPipelineFailure::new(&handler.meta, error)),
            }
        }
        PluginBailReport {
            value: None,
            failures,
        }
    }

    /// Return descriptors of all currently registered handlers in dispatch order.
    pub fn inventory(&self) -> Vec<PluginPipelineHandlerDescriptor> {
        inventory(&self.handlers)
    }
}

type TransformCallback<T> = Arc<dyn Fn(T) -> PluginEventFuture<Result<T, String>> + Send + Sync>;

/// Sequential pipeline threading a value `T` through transforming handlers.
pub struct PluginTransformPipeline<T> {
    handlers: Arc<Mutex<Vec<Handler<TransformCallback<T>>>>>,
    next: AtomicU64,
    failure_policy: PluginPipelineFailurePolicy,
}

impl<T> PluginTransformPipeline<T>
where
    T: Clone + Send + 'static,
{
    /// Create a transform pipeline with the given `failure_policy`.
    pub fn new(failure_policy: PluginPipelineFailurePolicy) -> Self {
        Self {
            handlers: Arc::new(Mutex::new(Vec::new())),
            next: AtomicU64::new(1),
            failure_policy,
        }
    }
    /// Register a transform handler owned by `owner` at the given `priority`.
    pub fn register<F, Fut>(
        &self,
        owner: &Arc<PluginEffectScope>,
        priority: i32,
        label: impl Into<String>,
        callback: F,
    ) -> Result<PluginPipelineRegistration, PluginPipelineError>
    where
        F: Fn(T) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<T, String>> + Send + 'static,
    {
        register_owned(
            &self.handlers,
            &self.next,
            owner,
            priority,
            label,
            Arc::new(move |input| Box::pin(callback(input))),
        )
    }
    /// Thread `value` sequentially through all registered handlers in priority order.
    pub async fn dispatch(
        &self,
        mut value: T,
    ) -> Result<PluginTransformReport<T>, PluginPipelineError> {
        let mut handlers = clone_handlers(&self.handlers);
        sort_handlers(&mut handlers);
        let mut failures = Vec::new();
        for handler in handlers {
            let backup = value.clone();
            match (handler.callback)(value).await {
                Ok(next) => value = next,
                Err(error) => {
                    let failure = PluginPipelineFailure::new(&handler.meta, error);
                    if self.failure_policy == PluginPipelineFailurePolicy::Abort {
                        return Err(PluginPipelineError { failure });
                    }
                    failures.push(failure);
                    value = backup;
                }
            }
        }
        Ok(PluginTransformReport { value, failures })
    }
    /// Return descriptors of all currently registered handlers in dispatch order.
    pub fn inventory(&self) -> Vec<PluginPipelineHandlerDescriptor> {
        inventory(&self.handlers)
    }
}

type TransformBailCallback<T, B> = Arc<
    dyn Fn(T) -> PluginEventFuture<Result<PluginTransformBailControl<T, B>, String>> + Send + Sync,
>;

/// Sequential pipeline allowing handlers to transform `T` or bail early with `B`.
pub struct PluginTransformBailPipeline<T, B> {
    handlers: Arc<Mutex<Vec<Handler<TransformBailCallback<T, B>>>>>,
    next: AtomicU64,
    failure_policy: PluginPipelineFailurePolicy,
}
impl<T, B> PluginTransformBailPipeline<T, B>
where
    T: Clone + Send + 'static,
    B: Send + 'static,
{
    /// Create a transform-bail pipeline with the given `failure_policy`.
    pub fn new(failure_policy: PluginPipelineFailurePolicy) -> Self {
        Self {
            handlers: Arc::new(Mutex::new(Vec::new())),
            next: AtomicU64::new(1),
            failure_policy,
        }
    }
    /// Register a transform-bail handler owned by `owner` at the given `priority`.
    pub fn register<F, Fut>(
        &self,
        owner: &Arc<PluginEffectScope>,
        priority: i32,
        label: impl Into<String>,
        callback: F,
    ) -> Result<PluginPipelineRegistration, PluginPipelineError>
    where
        F: Fn(T) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<PluginTransformBailControl<T, B>, String>> + Send + 'static,
    {
        register_owned(
            &self.handlers,
            &self.next,
            owner,
            priority,
            label,
            Arc::new(move |input| Box::pin(callback(input))),
        )
    }
    /// Thread `value` through handlers in priority order until completion or an early bail.
    pub async fn dispatch(
        &self,
        mut value: T,
    ) -> Result<PluginTransformBailReport<T, B>, PluginPipelineError> {
        let mut handlers = clone_handlers(&self.handlers);
        sort_handlers(&mut handlers);
        let mut failures = Vec::new();
        for handler in handlers {
            let backup = value.clone();
            match (handler.callback)(value).await {
                Ok(PluginTransformBailControl::Continue(next)) => value = next,
                Ok(PluginTransformBailControl::Bail(answer)) => {
                    return Ok(PluginTransformBailReport {
                        outcome: PluginTransformBailOutcome::Bail(answer),
                        failures,
                    });
                }
                Err(error) => {
                    let failure = PluginPipelineFailure::new(&handler.meta, error);
                    if self.failure_policy == PluginPipelineFailurePolicy::Abort {
                        return Err(PluginPipelineError { failure });
                    }
                    failures.push(failure);
                    value = backup;
                }
            }
        }
        Ok(PluginTransformBailReport {
            outcome: PluginTransformBailOutcome::Continue(value),
            failures,
        })
    }
    /// Return descriptors of all currently registered handlers in dispatch order.
    pub fn inventory(&self) -> Vec<PluginPipelineHandlerDescriptor> {
        inventory(&self.handlers)
    }
}

type GuardCallback<I> =
    Arc<dyn Fn(I) -> PluginEventFuture<Result<PluginGuardDecision, String>> + Send + Sync>;
/// Guard pipeline evaluating handlers in priority order until one denies or all abstain.
pub struct PluginGuardPipeline<I> {
    handlers: Arc<Mutex<Vec<Handler<GuardCallback<I>>>>>,
    next: AtomicU64,
    error_policy: PluginGuardErrorPolicy,
}
impl<I> PluginGuardPipeline<I>
where
    I: Clone + Send + 'static,
{
    /// Create a guard pipeline with the given `error_policy`.
    pub fn new(error_policy: PluginGuardErrorPolicy) -> Self {
        Self {
            handlers: Arc::new(Mutex::new(Vec::new())),
            next: AtomicU64::new(1),
            error_policy,
        }
    }
    /// Register a guard handler owned by `owner` at the given `priority`.
    pub fn register<F, Fut>(
        &self,
        owner: &Arc<PluginEffectScope>,
        priority: i32,
        label: impl Into<String>,
        callback: F,
    ) -> Result<PluginPipelineRegistration, PluginPipelineError>
    where
        F: Fn(I) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<PluginGuardDecision, String>> + Send + 'static,
    {
        register_owned(
            &self.handlers,
            &self.next,
            owner,
            priority,
            label,
            Arc::new(move |input| Box::pin(callback(input))),
        )
    }
    /// Evaluate registered guards against `input`, stopping at the first denial.
    pub async fn dispatch(&self, input: I) -> PluginGuardReport {
        let mut handlers = clone_handlers(&self.handlers);
        sort_handlers(&mut handlers);
        let mut failures = Vec::new();
        for handler in handlers {
            match (handler.callback)(input.clone()).await {
                Ok(PluginGuardDecision::Abstain) => {}
                Ok(PluginGuardDecision::Deny { code, reason }) => {
                    return PluginGuardReport {
                        denial: Some(PluginGuardDenial {
                            owner: handler.meta.owner,
                            handler_id: handler.meta.id,
                            code,
                            reason,
                        }),
                        failures,
                    };
                }
                Err(error) => {
                    let failure = PluginPipelineFailure::new(&handler.meta, error.clone());
                    failures.push(failure);
                    if self.error_policy == PluginGuardErrorPolicy::Deny {
                        return PluginGuardReport {
                            denial: Some(PluginGuardDenial {
                                owner: handler.meta.owner,
                                handler_id: handler.meta.id,
                                code: "guard_handler_failed".into(),
                                reason: error,
                            }),
                            failures,
                        };
                    }
                }
            }
        }
        PluginGuardReport {
            denial: None,
            failures,
        }
    }
    /// Return descriptors of all currently registered handlers in dispatch order.
    pub fn inventory(&self) -> Vec<PluginPipelineHandlerDescriptor> {
        inventory(&self.handlers)
    }
}

/// Boxed future returned by an around-middleware handler or terminal callback.
pub type PluginAroundFuture<O, E> = Pin<Box<dyn Future<Output = Result<O, E>> + Send + 'static>>;
type AroundCallback<C, O, E> =
    Arc<dyn Fn(C, PluginAroundNext<C, O, E>) -> PluginAroundFuture<O, E> + Send + Sync>;
type AroundTerminal<C, O, E> = Arc<dyn Fn(C) -> PluginAroundFuture<O, E> + Send + Sync>;
struct AroundHandler<C, O, E> {
    meta: PluginPipelineHandlerDescriptor,
    callback: AroundCallback<C, O, E>,
}
impl<C, O, E> Clone for AroundHandler<C, O, E> {
    fn clone(&self) -> Self {
        Self {
            meta: self.meta.clone(),
            callback: Arc::clone(&self.callback),
        }
    }
}

/// Continuation handle passed to [`PluginAroundPipeline`] middleware to invoke
/// the next middleware or the terminal action.
#[derive(Clone)]
pub struct PluginAroundNext<C, O, E> {
    index: usize,
    handlers: Arc<Vec<AroundHandler<C, O, E>>>,
    terminal: AroundTerminal<C, O, E>,
}
impl<C, O, E> PluginAroundNext<C, O, E>
where
    C: Send + 'static,
    O: Send + 'static,
    E: Send + 'static,
{
    /// Invoke the remaining middleware chain (or terminal callback) with `context`.
    pub fn run(self, context: C) -> PluginAroundFuture<O, E> {
        Box::pin(async move {
            if let Some(handler) = self.handlers.get(self.index).cloned() {
                let next = Self {
                    index: self.index + 1,
                    handlers: Arc::clone(&self.handlers),
                    terminal: Arc::clone(&self.terminal),
                };
                (handler.callback)(context, next).await
            } else {
                (self.terminal)(context).await
            }
        })
    }
}

/// Middleware pipeline wrapping a terminal operation in priority-ordered `around` handlers.
pub struct PluginAroundPipeline<C, O, E> {
    handlers: Arc<Mutex<Vec<AroundHandler<C, O, E>>>>,
    next: AtomicU64,
}

impl<C, O, E> Default for PluginAroundPipeline<C, O, E>
where
    C: Send + 'static,
    O: Send + 'static,
    E: Send + 'static,
{
    fn default() -> Self {
        Self::new()
    }
}

impl<C, O, E> PluginAroundPipeline<C, O, E>
where
    C: Send + 'static,
    O: Send + 'static,
    E: Send + 'static,
{
    /// Create an empty around-middleware pipeline.
    pub fn new() -> Self {
        Self {
            handlers: Arc::new(Mutex::new(Vec::new())),
            next: AtomicU64::new(1),
        }
    }
    /// Register an around-middleware handler owned by `owner` at the given `priority`.
    pub fn register<F, Fut>(
        &self,
        owner: &Arc<PluginEffectScope>,
        priority: i32,
        label: impl Into<String>,
        callback: F,
    ) -> Result<PluginPipelineRegistration, PluginPipelineError>
    where
        F: Fn(C, PluginAroundNext<C, O, E>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<O, E>> + Send + 'static,
    {
        let label = label.into();
        let registration = next_registration(&self.next);
        let descriptor = PluginPipelineHandlerDescriptor {
            owner: owner.plugin_id().clone(),
            id: label.clone(),
            priority,
            registration,
        };
        self.handlers
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(AroundHandler {
                meta: descriptor.clone(),
                callback: Arc::new(move |context, next| Box::pin(callback(context, next))),
            });
        let weak = Arc::downgrade(&self.handlers);
        let remove: RemoveHandler = Box::new(move || {
            if let Some(handlers) = weak.upgrade() {
                handlers
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .retain(|handler| handler.meta.registration != registration);
            }
        });
        let shared = Arc::new(Mutex::new(Some(remove)));
        let effect_shared = Arc::clone(&shared);
        let effect = match owner.own_sync("event.handler", label, move || {
            if let Some(remove) = effect_shared
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .take()
            {
                remove();
            }
            Ok(())
        }) {
            Ok(effect) => effect,
            Err(error) => {
                self.handlers
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .retain(|handler| handler.meta.registration != registration);
                return Err(PluginPipelineError {
                    failure: PluginPipelineFailure::new(&descriptor, error.to_string()),
                });
            }
        };
        let manual = Arc::clone(&shared);
        Ok(PluginPipelineRegistration {
            descriptor,
            owner: Arc::downgrade(owner),
            effect,
            remove: Mutex::new(Some(Box::new(move || {
                if let Some(remove) = manual.lock().unwrap_or_else(|p| p.into_inner()).take() {
                    remove();
                }
            }))),
        })
    }
    /// Execute the middleware chain around `terminal` starting with `context`.
    pub async fn dispatch<F, Fut>(&self, context: C, terminal: F) -> Result<O, E>
    where
        F: Fn(C) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<O, E>> + Send + 'static,
    {
        let mut handlers = self
            .handlers
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .cloned()
            .collect::<Vec<_>>();
        handlers.sort_by(|a, b| a.meta.sort_key().cmp(&b.meta.sort_key()));
        PluginAroundNext {
            index: 0,
            handlers: Arc::new(handlers),
            terminal: Arc::new(move |context| Box::pin(terminal(context))),
        }
        .run(context)
        .await
    }
    /// Return descriptors of all currently registered middleware handlers in dispatch order.
    pub fn inventory(&self) -> Vec<PluginPipelineHandlerDescriptor> {
        let mut items = self
            .handlers
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .map(|h| h.meta.clone())
            .collect::<Vec<_>>();
        items.sort_by(|a, b| a.sort_key().cmp(&b.sort_key()));
        items
    }
}

fn clone_handlers<Cb: Clone>(handlers: &Arc<Mutex<Vec<Handler<Cb>>>>) -> Vec<Handler<Cb>> {
    handlers
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .iter()
        .map(|h| Handler {
            meta: h.meta.clone(),
            callback: h.callback.clone(),
        })
        .collect()
}
fn inventory<Cb>(handlers: &Arc<Mutex<Vec<Handler<Cb>>>>) -> Vec<PluginPipelineHandlerDescriptor> {
    let mut items = handlers
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .iter()
        .map(|h| h.meta.clone())
        .collect::<Vec<_>>();
    items.sort_by(|a, b| a.sort_key().cmp(&b.sort_key()));
    items
}
