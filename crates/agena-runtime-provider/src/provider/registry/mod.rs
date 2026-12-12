pub(super) use agena_domain::ModelMetadata;
use agena_domain::*;
use agena_provider::{CompletionUsage, StreamResumePolicy};

use std::{
    collections::{BTreeMap, HashMap},
    future::Future,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use async_trait::async_trait;
use futures_core::Stream;
use tracing::Instrument;

use super::{CompletionResponse, ModelRuntime, utils, wire_message};
use crate::ProviderError;
use agena_domain::{
    AdapterId, Model, ModelId, ModelRef, ModelSpeedMode, ModelThinkingMode, ProviderId,
};
use agena_domain::{AttachmentItem, AttachmentKind};
use agena_plugin_host::ProviderDescriptor;
use agena_provider::CompletionRequest;
use agena_provider::CompletionStreamEvent;
use agena_provider::ProviderErrorKind;
use agena_provider::{CompletionInputAttachment, CompletionInputPart};

/// How many times a retryable provider request is retried before the request
/// fails. 10 mirrors codex's `stream_max_retries` default and is deliberately
/// generous: transient network failures (timeout, connect, 429/5xx) are the
/// most common reason a reply would otherwise be interrupted, and the circuit
/// breaker below keeps us from hammering a provider that is actually down.
const REQUEST_MAX_RETRIES: u32 = 10;
const RETRY_BASE_DELAY_MS: u64 = 250;
const RETRY_MAX_DELAY_MS: u64 = 2_000;
const DEFAULT_LOGICAL_REQUEST_TIMEOUT: Duration = Duration::from_secs(300);
type RequestDeadline = tokio::time::Instant;
const STREAM_REPLAY_MAX_RETRIES_AFTER_OUTPUT: u32 = 5;
const STREAM_REPLAY_MAX_TRACKED_EVENTS: usize = 2048;

/// Circuit-breaker trip threshold: after this many consecutive request-level
/// failures for one provider, the breaker opens and new requests fail fast
/// instead of burning the full retry budget against a provider that is down.
const BREAKER_TRIP_THRESHOLD: u32 = 3;
/// How long the circuit stays open before the next request is allowed to try
/// again (half-open probe).
const BREAKER_COOLDOWN: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Copy)]
struct RequestRetryPolicy {
    max_retries: u32,
    base_delay: Duration,
    max_delay: Duration,
}

impl Default for RequestRetryPolicy {
    fn default() -> Self {
        Self {
            max_retries: REQUEST_MAX_RETRIES,
            base_delay: Duration::from_millis(RETRY_BASE_DELAY_MS),
            max_delay: Duration::from_millis(RETRY_MAX_DELAY_MS),
        }
    }
}

impl RequestRetryPolicy {
    fn delay_for_retry(&self, retry_index: u32) -> Duration {
        use std::sync::atomic::{AtomicU64, Ordering};
        static JITTER: AtomicU64 = AtomicU64::new(0);
        let multiplier = 1_u32 << retry_index.min(20);
        let ceiling = self
            .base_delay
            .saturating_mul(multiplier)
            .min(self.max_delay);
        let seed = JITTER.fetch_add(1, Ordering::Relaxed).wrapping_add(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |now| now.as_nanos() as u64),
        );
        let sample = seed.wrapping_mul(0x9e3779b97f4a7c15).rotate_left(17) % 1_000;
        ceiling.mul_f64(0.5 + sample as f64 / 2_000.0)
    }

    fn retry_delay(
        &self,
        retry_index: u32,
        error: &ProviderError,
        deadline: Option<RequestDeadline>,
    ) -> Option<Duration> {
        if retry_index >= self.max_retries || !error.retryable() {
            return None;
        }
        let delay = self
            .delay_for_retry(retry_index)
            .max(error.retry_after().unwrap_or_default());
        fits_deadline(delay, deadline).then_some(delay)
    }
}

fn request_deadline() -> RequestDeadline {
    RequestDeadline::now() + DEFAULT_LOGICAL_REQUEST_TIMEOUT
}

fn fits_deadline(delay: Duration, deadline: Option<RequestDeadline>) -> bool {
    deadline
        .is_none_or(|deadline| delay < deadline.saturating_duration_since(RequestDeadline::now()))
}

async fn within_request_deadline<T>(
    provider_id: &str,
    deadline: Option<RequestDeadline>,
    operation: impl Future<Output = Result<T, ProviderError>>,
) -> Result<T, ProviderError> {
    let Some(deadline) = deadline else {
        return operation.await;
    };
    let expired = || {
        ProviderError::classified(
            provider_id,
            ProviderErrorKind::Timeout,
            "provider request deadline exceeded",
            true,
        )
    };
    if deadline <= RequestDeadline::now() {
        return Err(expired());
    }
    tokio::time::timeout_at(deadline, operation)
        .await
        .map_err(|_| expired())?
}

fn assign_catalog_model_id(model: &mut Model) {
    model.catalog_model_id = catalog_model_id_for(&model.id);
}

fn catalog_model_id_for(model_id: &ModelId) -> Option<ModelId> {
    let catalog_model_id = agena_provider::normalized_catalog_model_id(model_id.as_ref());
    (!catalog_model_id.is_empty()).then(|| ModelId::new(catalog_model_id))
}

fn provider_not_found_error(provider_id: &str) -> ProviderError {
    ProviderError::Config(format!("provider not found: {provider_id}"))
}

fn hydrate_model_from_provider(
    provider: &dyn ModelRuntime,
    model: &mut Model,
    adapter_id: Option<&AdapterId>,
) {
    let adapter_id = adapter_id.or(model.adapter_id.as_ref()).cloned();
    let fallback = provider.model_capabilities_for_adapter(adapter_id.as_ref(), &model.id);
    let current_capabilities = std::mem::take(&mut model.capabilities);
    model.capabilities = if current_capabilities.is_default_placeholder() {
        fallback
    } else {
        current_capabilities.merged_with_fallbacks_from(&fallback)
    };

    let metadata_fallback = provider.model_metadata_for_adapter(adapter_id.as_ref(), &model.id);
    model.metadata = model
        .metadata
        .clone()
        .merged_with_fallbacks_from(&metadata_fallback);
    model.native_compaction =
        provider.native_compaction_enabled_for_adapter(adapter_id.as_ref(), &model.id);

    let thinking_modes = provider.model_thinking_modes_for_adapter(adapter_id.as_ref(), &model.id);
    let speed_modes = provider.model_speed_modes_for_adapter(adapter_id.as_ref(), &model.id);
    if model.thinking_modes.is_empty() {
        model.thinking_modes = thinking_modes;
    }
    model
        .thinking_modes
        .sort_by(agena_domain::compare_thinking_mode_strength);
    if model.speed_modes.is_empty() {
        model.speed_modes = speed_modes;
    }
}

fn prepare_listed_model(
    provider: &dyn ModelRuntime,
    provider_id: &str,
    model: &mut Model,
    assign_catalog_id: bool,
) {
    model.provider_id = ProviderId::new(provider_id.to_owned());
    if assign_catalog_id {
        assign_catalog_model_id(model);
    }
    hydrate_model_from_provider(provider, model, None);
}

#[derive(Debug, Clone, Copy, Default)]
struct PricingRates {
    input: Option<f64>,
    output: Option<f64>,
    cache_read: Option<f64>,
    cache_write: Option<f64>,
}

impl PricingRates {
    fn from_pricing(pricing: &ModelPricing) -> Self {
        Self {
            input: parse_pricing_rate(pricing.input_usd_per_million_tokens.as_deref()),
            output: parse_pricing_rate(pricing.output_usd_per_million_tokens.as_deref()),
            cache_read: parse_pricing_rate(pricing.cache_read_usd_per_million_tokens.as_deref()),
            cache_write: parse_pricing_rate(pricing.cache_write_usd_per_million_tokens.as_deref()),
        }
    }

    fn apply_tier(&mut self, tier: &ModelPricingTier) {
        if let Some(value) = parse_pricing_rate(tier.input_usd_per_million_tokens.as_deref()) {
            self.input = Some(value);
        }
        if let Some(value) = parse_pricing_rate(tier.output_usd_per_million_tokens.as_deref()) {
            self.output = Some(value);
        }
        if let Some(value) = parse_pricing_rate(tier.cache_read_usd_per_million_tokens.as_deref()) {
            self.cache_read = Some(value);
        }
        if let Some(value) = parse_pricing_rate(tier.cache_write_usd_per_million_tokens.as_deref())
        {
            self.cache_write = Some(value);
        }
    }

    fn is_empty(self) -> bool {
        self.input.is_none()
            && self.output.is_none()
            && self.cache_read.is_none()
            && self.cache_write.is_none()
    }
}

fn parse_pricing_rate(value: Option<&str>) -> Option<f64> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .and_then(|value| value.parse::<f64>().ok())
        .filter(|value| value.is_finite() && *value >= 0.0)
}

fn estimate_total_cost_from_metadata(
    metadata: &ModelMetadata,
    usage: &CompletionUsage,
) -> Option<(f64, bool)> {
    let pricing = metadata.pricing.as_ref()?;
    let context_tokens = usage
        .input_tokens
        .saturating_add(usage.cache_read_tokens)
        .saturating_add(usage.cache_write_tokens);
    let matching_context_tier = pricing
        .tiers
        .iter()
        .filter(|tier| tier.tier_type.as_deref() == Some("context"))
        .filter_map(|tier| tier.size_tokens.map(|size| (u64::from(size), tier)))
        .filter(|(size, _)| context_tokens > *size)
        .max_by_key(|(size, _)| *size)
        .map(|(_, tier)| tier);

    let mut rates = PricingRates::from_pricing(pricing);
    if let Some(tier) = matching_context_tier {
        rates.apply_tier(tier);
    }
    if rates.is_empty() {
        return None;
    }

    let dimensions = [
        (usage.input_tokens, rates.input),
        (
            usage.output_tokens.saturating_add(usage.reasoning_tokens),
            rates.output,
        ),
        (usage.cache_read_tokens, rates.cache_read),
        (
            usage
                .cache_write_tokens
                .saturating_sub(usage.cache_write_30m_tokens)
                .saturating_sub(usage.cache_write_12h_tokens),
            rates.cache_write,
        ),
    ];
    let incomplete = dimensions
        .iter()
        .any(|(tokens, rate)| *tokens > 0 && rate.is_none());
    let estimated = dimensions
        .into_iter()
        .filter_map(|(tokens, rate)| Some(tokens as f64 * rate? / 1_000_000.0))
        .sum::<f64>();
    estimated.is_finite().then_some((estimated, incomplete))
}

fn hydrate_usage_cost_from_provider_metadata(
    provider: &dyn ModelRuntime,
    model: &ModelRef,
    usage: &mut Option<CompletionUsage>,
) {
    let Some(usage) = usage.as_mut() else {
        return;
    };
    usage.requests = usage.requests.max(1);
    if usage.recorded_cost_available || !usage.attempt_costs.is_empty() {
        return;
    }
    let model_id = model.model_id.as_ref();
    let metadata = provider.model_metadata_for_adapter(model.adapter_id.as_ref(), &model.model_id);
    let built_in =
        agena_provider::estimate_completion_usage_cost_usd(provider.id(), model_id, usage)
            .map(|cost| (cost, false));
    let metadata_estimate = estimate_total_cost_from_metadata(&metadata, usage);

    // A generic cache-write price cannot encode Anthropic's TTL multipliers.
    let ttl_needs_builtin = usage.cache_write_5m_tokens > 0 || usage.cache_write_1h_tokens > 0;
    let estimated = if ttl_needs_builtin {
        built_in.or(metadata_estimate)
    } else {
        metadata_estimate.or(built_in)
    };
    let unpriced_dimensions = agena_provider::unpriced_usage_dimensions(usage)
        || usage
            .billable_items
            .iter()
            .any(|item| item.quantity > 0.0 && item.cost_usd.is_none())
        || (ttl_needs_builtin && built_in.is_none());
    let priced_units = usage
        .billable_items
        .iter()
        .filter_map(|item| item.cost_usd)
        .filter(|cost| cost.is_finite() && *cost >= 0.0)
        .sum::<f64>();
    if usage.estimated_cost > 0.0 {
        usage.cost_estimate_incomplete |= unpriced_dimensions;
    } else if let Some((estimated, incomplete)) = estimated {
        usage.estimated_cost = estimated + priced_units;
        usage.cost_estimate_incomplete |= incomplete || unpriced_dimensions;
        if usage.estimated_cost == 0.0 {
            // Preserve a known zero, even when the model has no public rate.
            usage
                .attempt_costs
                .push(agena_provider::CompletionAttemptCost {
                    unpriced_requests: u64::from(usage.cost_estimate_incomplete),
                    ..Default::default()
                });
        }
    } else if usage.has_own_usage() {
        usage.estimated_cost = priced_units;
        usage.cost_estimate_incomplete |=
            unpriced_dimensions || usage.own_total_tokens() > 0 || usage.billable_items.is_empty();
    }
}

#[derive(Debug, Clone, Copy)]
struct StreamReplayPolicy {
    max_retries_after_output: u32,
    max_tracked_events: usize,
}

impl Default for StreamReplayPolicy {
    fn default() -> Self {
        Self {
            max_retries_after_output: STREAM_REPLAY_MAX_RETRIES_AFTER_OUTPUT,
            max_tracked_events: STREAM_REPLAY_MAX_TRACKED_EVENTS,
        }
    }
}

impl StreamReplayPolicy {
    fn enabled(self, provider_policy: StreamResumePolicy) -> bool {
        matches!(provider_policy, StreamResumePolicy::ReplaySafePrefix)
            && self.max_retries_after_output > 0
            && self.max_tracked_events > 0
    }
}

/// Registry of model providers.
pub struct ProviderRegistry {
    providers: HashMap<String, Arc<dyn ModelRuntime>>,
    request_timeouts: HashMap<String, Duration>,
    inventory: Mutex<HashMap<String, HashMap<Option<AdapterId>, Arc<[Model]>>>>,
    retry_policy: RequestRetryPolicy,
    stream_replay_policy: StreamReplayPolicy,
    breaker: CircuitBreaker,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Dependency {
    Generation,
    Images,
    Discovery,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct BreakerKey {
    provider_id: String,
    adapter_id: Option<AdapterId>,
    dependency: Dependency,
}

impl BreakerKey {
    fn new(
        provider_id: impl Into<String>,
        adapter_id: Option<AdapterId>,
        dependency: Dependency,
    ) -> Self {
        Self {
            provider_id: provider_id.into(),
            adapter_id,
            dependency,
        }
    }
}

#[derive(Debug, Default)]
struct BreakerState {
    consecutive_failures: u32,
    open_until: Option<RequestDeadline>,
    probe_active: bool,
    generation: u64,
}

type CircuitBreaker = Arc<Mutex<HashMap<BreakerKey, BreakerState>>>;

struct BreakerPermit {
    breaker: CircuitBreaker,
    key: BreakerKey,
    generation: u64,
    half_open: bool,
}

impl BreakerPermit {
    fn acquire(breaker: &CircuitBreaker, key: &BreakerKey) -> Result<Self, ProviderError> {
        let mut states = breaker.lock().unwrap_or_else(|error| error.into_inner());
        let state = states.entry(key.clone()).or_default();
        let half_open = if let Some(open_until) = state.open_until {
            if RequestDeadline::now() < open_until || state.probe_active {
                return Err(ProviderError::classified(
                    &key.provider_id,
                    ProviderErrorKind::Unavailable,
                    "provider request skipped because the route circuit breaker is open",
                    false,
                ));
            }
            state.probe_active = true;
            true
        } else {
            false
        };
        Ok(Self {
            breaker: breaker.clone(),
            key: key.clone(),
            generation: state.generation,
            half_open,
        })
    }

    fn allows_attempt(&self) -> bool {
        self.breaker
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(&self.key)
            .is_some_and(|state| {
                state.generation == self.generation
                    && (state.open_until.is_none() || (self.half_open && state.probe_active))
            })
    }

    fn allows_retry(&self) -> bool {
        !self.half_open && self.allows_attempt()
    }

    fn finish(self, error: Option<&ProviderError>) {
        let mut states = self
            .breaker
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let Some(state) = states
            .get_mut(&self.key)
            .filter(|state| state.generation == self.generation)
        else {
            return;
        };
        match error {
            None => {
                if self.half_open {
                    state.generation = state.generation.wrapping_add(1);
                }
                state.open_until = None;
                state.probe_active = false;
                state.consecutive_failures = 0;
            }
            Some(error) if dependency_failure(error) => {
                state.consecutive_failures = state.consecutive_failures.saturating_add(1);
                if self.half_open || state.consecutive_failures >= BREAKER_TRIP_THRESHOLD {
                    state.open_until = Some(RequestDeadline::now() + BREAKER_COOLDOWN);
                    state.probe_active = false;
                    state.generation = state.generation.wrapping_add(1);
                    tracing::warn!(provider_id = %self.key.provider_id, adapter = ?self.key.adapter_id,
                        dependency = ?self.key.dependency, "provider route circuit breaker opened");
                }
            }
            _ => {}
        }
    }
}

impl Drop for BreakerPermit {
    fn drop(&mut self) {
        if self.half_open {
            let mut states = self
                .breaker
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if let Some(state) = states
                .get_mut(&self.key)
                .filter(|state| state.generation == self.generation)
            {
                state.probe_active = false;
            }
        }
    }
}

fn dependency_failure(error: &ProviderError) -> bool {
    use ProviderErrorKind::{
        Authentication, Connection, QuotaExceeded, RateLimited, Timeout, Unavailable,
    };
    match error {
        ProviderError::Http(error) => {
            let classified = crate::provider::utils::classify_reqwest_error(error);
            (classified.retryable
                && matches!(
                    classified.kind,
                    Connection | RateLimited | Timeout | Unavailable
                ))
                || error.status().is_some_and(|status| {
                    (status.is_server_error() && !matches!(status.as_u16(), 501 | 505))
                        || status.as_u16() == 429
                })
        }
        ProviderError::HttpStatus { status, kind, .. } => {
            !matches!(kind, Authentication | QuotaExceeded)
                && ((status.is_server_error() && !matches!(status.as_u16(), 501 | 505))
                    || matches!(status.as_u16(), 408 | 429)
                    || (status.is_success()
                        && matches!(kind, Connection | RateLimited | Timeout | Unavailable)))
        }
        ProviderError::ProviderClassified {
            kind, retryable, ..
        } => *retryable && matches!(kind, Connection | RateLimited | Timeout | Unavailable),
        _ => false,
    }
}

struct PluginRegisteredProvider {
    id: String,
    display_name: String,
    default_model: ModelId,
    models: Vec<ModelId>,
}

#[async_trait]
impl ModelRuntime for PluginRegisteredProvider {
    fn id(&self) -> &str {
        self.id.as_ref()
    }

    fn default_model(&self) -> &ModelId {
        &self.default_model
    }

    fn configured_models(&self) -> Vec<Model> {
        self.models
            .iter()
            .map(|model| Model {
                provider_id: ProviderId::new(self.id.as_str()),
                adapter_id: None,
                id: ModelId::new(model.as_ref()),
                catalog_model_id: None,
                display_name: Some(self.display_name.clone()),
                native_compaction: true,
                capabilities: ModelCapabilities::default(),
                metadata: ModelMetadata::default(),
                thinking_modes: Vec::new(),
                speed_modes: std::collections::BTreeMap::new(),
            })
            .collect()
    }

    async fn list_models(&self) -> Result<Vec<Model>, ProviderError> {
        Ok(self.configured_models())
    }

    async fn complete(
        &self,
        _request: CompletionRequest,
    ) -> Result<CompletionResponse, ProviderError> {
        Err(ProviderError::Provider(format!(
            "plugin-registered provider `{}` does not implement completions",
            self.id
        )))
    }
}

mod completion;
mod listing;
mod performance;
mod rejected_media_retry;
mod reply_loop_guard;
mod resolution;
pub(crate) mod stream_watchdog;

pub use stream_watchdog::record_stream_activity;

impl Default for ProviderRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl ProviderRegistry {
    /// Creates an empty `ProviderRegistry` with default retry, replay, and circuit-breaker policies.
    pub fn new() -> Self {
        Self {
            providers: HashMap::new(),
            request_timeouts: HashMap::new(),
            inventory: Mutex::new(HashMap::new()),
            retry_policy: RequestRetryPolicy::default(),
            stream_replay_policy: StreamReplayPolicy::default(),
            breaker: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Builds a `reqwest::Client` configured with Agena's user agent, same-origin redirect policy, and timeouts.
    ///
    /// `config.timeout` is applied via `read_timeout` (response headers and
    /// inter-chunk body reads) rather than a total wall-clock cap so healthy
    /// long-running streaming completions (SSE/NDJSON/event-stream) are never
    /// aborted mid-response while actively transferring bytes.
    pub fn build_http_client(
        config: agena_provider::ProviderHttpClientConfig,
    ) -> Result<reqwest::Client, ProviderError> {
        if config.timeout.is_zero() {
            return Err(ProviderError::Config(
                "provider http timeout must be greater than 0".to_owned(),
            ));
        }
        if config.connect_timeout.is_zero() {
            return Err(ProviderError::Config(
                "provider connect timeout must be greater than 0".to_owned(),
            ));
        }
        reqwest::Client::builder()
            .user_agent(agena_domain::AGENA_USER_AGENT)
            .redirect(utils::same_origin_redirect_policy())
            .read_timeout(config.timeout)
            .connect_timeout(config.connect_timeout)
            .build()
            .map_err(ProviderError::from)
    }

    /// Registers a concrete `ModelRuntime` implementation with the default logical request timeout.
    pub fn register<P>(&mut self, provider: P)
    where
        P: ModelRuntime + 'static,
    {
        self.register_arc(Arc::new(provider));
    }

    /// Registers a shared `ModelRuntime` with the default logical request timeout.
    pub fn register_arc(&mut self, provider: Arc<dyn ModelRuntime>) {
        let provider_id = provider.id().to_owned();
        self.inventory
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&provider_id);
        self.request_timeouts.remove(&provider_id);
        self.providers.insert(provider_id, provider);
    }

    /// Register a provider and retain the configured transport timeout as a floor
    /// for the deadline shared by requests and their retries.
    pub fn register_arc_with_timeout(
        &mut self,
        provider: Arc<dyn ModelRuntime>,
        request_timeout: Duration,
    ) {
        let provider_id = provider.id().to_owned();
        self.inventory
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&provider_id);
        self.request_timeouts
            .insert(provider_id.clone(), request_timeout);
        self.providers.insert(provider_id, provider);
    }

    /// Removes `provider_id` and its cached model inventory from the registry.
    pub fn remove(&mut self, provider_id: &str) {
        self.inventory
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(provider_id);
        self.providers.remove(provider_id);
        self.request_timeouts.remove(provider_id);
    }

    /// Registers a placeholder plugin-backed provider descriptor if its ID is not already registered.
    pub fn register_plugin_provider(
        &mut self,
        descriptor: ProviderDescriptor,
    ) -> Result<(), ProviderError> {
        let id = descriptor.id.trim();
        if id.is_empty() {
            return Err(ProviderError::Config(
                "plugin provider id cannot be empty".to_owned(),
            ));
        }
        if self.providers.contains_key(id) {
            return Ok(());
        }
        let models = descriptor
            .models
            .iter()
            .map(|model| ModelId::try_new(model.as_str()))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|err| {
                ProviderError::Config(format!("invalid plugin provider model: {err}"))
            })?;
        let default_model = models
            .first()
            .cloned()
            .unwrap_or_else(|| ModelId::new("default"));
        self.register(PluginRegisteredProvider {
            id: id.to_owned(),
            display_name: descriptor.display_name,
            default_model,
            models,
        });
        Ok(())
    }

    /// Looks up a registered `ModelRuntime` by `provider_id`.
    pub fn get(&self, provider_id: &str) -> Option<Arc<dyn ModelRuntime>> {
        self.providers.get(provider_id).cloned()
    }

    pub(super) fn require_provider(
        &self,
        provider_id: &str,
    ) -> Result<Arc<dyn ModelRuntime>, ProviderError> {
        self.get(provider_id)
            .ok_or_else(|| provider_not_found_error(provider_id))
    }

    pub(super) fn provider_for_model_ref(
        &self,
        model: &ModelRef,
    ) -> Result<Arc<dyn ModelRuntime>, ProviderError> {
        self.require_provider(model.provider_id.as_ref())
    }

    pub(super) fn use_model_ref_provider<T>(
        &self,
        model: &ModelRef,
        map: impl FnOnce(&dyn ModelRuntime, Option<&AdapterId>, &ModelId) -> T,
    ) -> Result<T, ProviderError> {
        let provider = self.provider_for_model_ref(model)?;
        Ok(map(
            provider.as_ref(),
            model.adapter_id.as_ref(),
            &model.model_id,
        ))
    }

    fn configured_request_deadline(
        &self,
        provider_id: &str,
        default_deadline: RequestDeadline,
    ) -> Option<RequestDeadline> {
        let extension = self
            .request_timeouts
            .get(provider_id)
            .copied()
            .unwrap_or_default()
            .saturating_sub(DEFAULT_LOGICAL_REQUEST_TIMEOUT);
        // Extend the deadline from the original request start across retries and repairs.
        default_deadline.checked_add(extension)
    }

    async fn call_with_retry<T, F, Fut>(
        &self,
        key: &BreakerKey,
        operation: &str,
        default_deadline: RequestDeadline,
        mut op: F,
    ) -> Result<T, ProviderError>
    where
        F: FnMut() -> Fut,
        Fut: Future<Output = Result<T, ProviderError>>,
    {
        let permit = BreakerPermit::acquire(&self.breaker, key)?;
        let provider_id = key.provider_id.as_str();
        let deadline = self.configured_request_deadline(provider_id, default_deadline);
        let request_span = tracing::info_span!("provider.request", provider_id, operation);
        let mut retry_index = 0_u32;
        loop {
            let started_at = Instant::now();
            let outcome = within_request_deadline(
                provider_id,
                deadline,
                op().instrument(request_span.clone()),
            )
            .await;
            match outcome {
                Ok(value) => {
                    permit.finish(None);
                    tracing::info!(
                        provider_id,
                        operation,
                        retries = retry_index,
                        latency_ms = elapsed_ms(started_at),
                        "provider operation succeeded"
                    );
                    return Ok(value);
                }
                Err(error) => {
                    let diagnostic = utils::provider_error_diagnostic(&error);
                    if permit.allows_retry()
                        && let Some(delay) =
                            self.retry_policy.retry_delay(retry_index, &error, deadline)
                    {
                        tracing::warn!(
                            provider_id,
                            operation,
                            retries = retry_index,
                            reason = retry_reason(&error),
                            delay_ms = delay.as_millis() as u64,
                            diagnostic,
                            "provider operation retry scheduled"
                        );
                        tokio::time::sleep(delay).await;
                        if permit.allows_retry() && fits_deadline(Duration::ZERO, deadline) {
                            retry_index += 1;
                            continue;
                        }
                    }
                    tracing::error!(
                        provider_id,
                        operation,
                        retries = retry_index,
                        reason = retry_reason(&error),
                        latency_ms = elapsed_ms(started_at),
                        diagnostic,
                        "provider operation failed"
                    );
                    permit.finish(Some(&error));
                    return Err(error);
                }
            }
        }
    }
}

/// Opaque authorization scope for media, covering the selected model/adapter
/// and the adapter's endpoint/auth/profile shape. No raw credentials are exposed.
fn media_route_fingerprint(
    model: &ModelRef,
    provider: &dyn ModelRuntime,
) -> Result<String, ProviderError> {
    use sha2::{Digest, Sha256};
    let shape=provider.prompt_cache_shape_for_adapter(model.adapter_id.as_ref(),&model.model_id)
        .ok_or_else(||ProviderError::Config("selected provider cannot identify a stable media destination; use a provider cloud media tool or configure a supported adapter".into()))?;
    let bytes = serde_json::to_vec(&(model.to_string(), shape)).map_err(|error| {
        ProviderError::Config(format!("cannot bind media destination: {error}"))
    })?;
    Ok(format!(
        "media-route:{}",
        Sha256::digest(bytes)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    ))
}
impl ProviderRegistry {
    /// Computes an opaque media-route authorization fingerprint binding media uploads to `model`.
    pub fn media_route_binding(&self, model: &ModelRef) -> Result<String, ProviderError> {
        let provider = self.require_provider(model.provider_id.as_ref())?;
        media_route_fingerprint(model, provider.as_ref())
    }
    /// Validates that `attachments` are accepted by `model`'s adapter protocol and declared modalities.
    pub fn validate_media_inputs(
        &self,
        model: &ModelRef,
        attachments: &[AttachmentItem],
    ) -> Result<(), ProviderError> {
        let provider = self.require_provider(model.provider_id.as_ref())?;
        provider.validate_media_inputs_for_adapter(
            model.adapter_id.as_ref(),
            &model.model_id,
            attachments,
        )?;
        let capabilities =
            provider.model_capabilities_for_adapter(model.adapter_id.as_ref(), &model.model_id);
        for item in attachments {
            if let Some(modality) = explicit_media_requirement(item)
                && capabilities.support_for_input_modality(modality)
                    != agena_domain::CapabilitySupport::Supported
            {
                return Err(ProviderError::Config(format!(
                    "selected model {model} has no confirmed support for {modality}; choose a supported route or explicitly configure its capabilities before sending"
                )));
            }
            if let Some(modality) = unsupported_attachment_modality(&capabilities, item) {
                return Err(ProviderError::Config(format!(
                    "selected model {model} does not support {modality}; media has not been sent"
                )));
            }
        }
        Ok(())
    }
}

/// Where one request attachment lives, so it can be replaced in place.
struct AttachmentSlot {
    run: usize,
    part: usize,
    /// `None` for a standalone attachment part, `Some(index)` inside a tool
    /// result's media list.
    item: Option<usize>,
}

fn attachment_slots(request: &CompletionRequest) -> Vec<AttachmentSlot> {
    let mut slots = Vec::new();
    for (run, turn) in request.turns.iter().enumerate() {
        for (part, input) in turn.parts.iter().enumerate() {
            match input {
                CompletionInputPart::Attachment { .. } => slots.push(AttachmentSlot {
                    run,
                    part,
                    item: None,
                }),
                CompletionInputPart::ToolResult { attachments, .. } => {
                    slots.extend((0..attachments.len()).map(|item| AttachmentSlot {
                        run,
                        part,
                        item: Some(item),
                    }));
                }
                _ => {}
            }
        }
    }
    slots
}

fn attachment_at<'a>(
    request: &'a CompletionRequest,
    slot: &AttachmentSlot,
) -> &'a CompletionInputAttachment {
    let part = &request.turns[slot.run].parts[slot.part];
    match (part, slot.item) {
        (CompletionInputPart::Attachment { attachment }, None) => attachment,
        (CompletionInputPart::ToolResult { attachments, .. }, Some(item)) => &attachments[item],
        _ => unreachable!("attachment slot references a non-attachment part"),
    }
}

fn attachment_at_mut<'a>(
    request: &'a mut CompletionRequest,
    slot: &AttachmentSlot,
) -> &'a mut CompletionInputAttachment {
    let part = &mut request.turns[slot.run].parts[slot.part];
    match (part, slot.item) {
        (CompletionInputPart::Attachment { attachment }, None) => attachment,
        (CompletionInputPart::ToolResult { attachments, .. }, Some(item)) => &mut attachments[item],
        _ => unreachable!("attachment slot references a non-attachment part"),
    }
}

/// Why this route cannot deliver one attachment as media.
///
/// Every condition here is a history condition: the bytes were prepared for a
/// different destination, the selected model cannot accept their modality, or
/// the protocol cannot carry their shape. None of them may abort the request —
/// the model receives an explicit notice instead, so the conversation remains
/// usable across provider, endpoint, and model switches.
fn undeliverable_reason(
    model: &ModelRef,
    provider: &dyn ModelRuntime,
    capabilities: &ModelCapabilities,
    route: Option<&str>,
    item: &AttachmentItem,
) -> Option<String> {
    if item.source.is_unavailable() {
        return None;
    }
    if let agena_domain::AttachmentSource::ProviderData { route: bound, .. } = &item.source {
        // The bytes were prepared for one exact destination. A different
        // endpoint, account, credential scope, or protocol shape would reject
        // or misroute them, so they must not be sent.
        if route != Some(bound.as_str()) {
            return Some("it was attached through a different provider or endpoint".to_owned());
        }
        if let Some(modality) = explicit_media_requirement(item)
            && capabilities.support_for_input_modality(modality)
                != agena_domain::CapabilitySupport::Supported
        {
            return Some(format!(
                "support for {modality} input is not confirmed for the selected model"
            ));
        }
    }
    if let Some(modality) = unsupported_attachment_modality(capabilities, item) {
        return Some(format!(
            "the selected model does not accept {modality} input"
        ));
    }
    if provider
        .validate_media_inputs_for_adapter(
            model.adapter_id.as_ref(),
            &model.model_id,
            std::slice::from_ref(item),
        )
        .is_err()
    {
        return Some("the selected provider route cannot deliver this attachment".to_owned());
    }
    None
}

/// Rewrite every history attachment this route cannot deliver into an explicit
/// notice, and return the request unchanged otherwise.
///
/// History outlives the route that captured it. A provider switch, an endpoint
/// or credential change, or a switch to a model with a smaller inline media
/// budget must cost the conversation its bytes — never its readability. New
/// user attachments are validated strictly before they are ever persisted
/// (`prepare_user_media`), so an explicit send still fails loudly instead of
/// silently degrading.
fn sanitize_history_media(
    model: &ModelRef,
    provider: &dyn ModelRuntime,
    request: &mut CompletionRequest,
) -> Result<(), ProviderError> {
    let slots = attachment_slots(request)
        .into_iter()
        .filter(|slot| {
            !matches!(
                attachment_at(request, slot).source,
                agena_provider::CompletionInputAttachmentSource::LocalPath { .. }
            )
        })
        .collect::<Vec<_>>();
    if slots.is_empty() {
        return Ok(());
    }
    let capabilities =
        provider.model_capabilities_for_adapter(model.adapter_id.as_ref(), &model.model_id);
    let route = media_route_fingerprint(model, provider).ok();
    let mut inline_total = 0usize;
    let mut items = slots
        .iter()
        .map(|slot| {
            let mut item =
                wire_message::take_attachment_for_validation(attachment_at_mut(request, slot));
            if let Some(reason) =
                undeliverable_reason(model, provider, &capabilities, route.as_deref(), &item)
            {
                item.degrade(reason);
            }
            inline_total = inline_total.saturating_add(super::media_input::inline_size(&item));
            item
        })
        .collect::<Vec<_>>();

    let mut aggregate_error = None;
    if let Err(error) = provider.validate_media_inputs_for_adapter(
        model.adapter_id.as_ref(),
        &model.model_id,
        &items,
    ) {
        if let ProviderError::MediaBudgetExceeded { limit, .. } = error {
            // Keep the newest deliverable media. One pass suffices because the
            // protocol has already validated each individual attachment.
            for item in &mut items {
                if inline_total <= limit {
                    break;
                }
                let bytes = super::media_input::inline_size(item);
                if bytes > 0 {
                    inline_total = inline_total.saturating_sub(bytes);
                    item.degrade("the selected model's inline media budget cannot carry it");
                }
            }
        } else {
            aggregate_error = Some(error);
        }
    }
    for (slot, item) in slots.iter().zip(items) {
        let attachment = attachment_at_mut(request, slot);
        if let agena_domain::AttachmentSource::Unavailable { reason } = &item.source {
            tracing::warn!(
                provider_id = model.provider_id.as_ref(),
                model_id = model.model_id.as_ref(),
                label = item.summary_label(),
                reason,
                "history attachment cannot be delivered by the selected route; degrading it to an explicit notice"
            );
        }
        wire_message::restore_validated_attachment(attachment, item);
    }
    if let Some(error) = aggregate_error {
        return Err(error);
    }
    Ok(())
}

fn validate_request_capabilities(
    model: &ModelRef,
    provider: &dyn ModelRuntime,
    request: &mut CompletionRequest,
) -> Result<(), ProviderError> {
    sanitize_history_media(model, provider, request)?;
    provider.validate_provider_native_tools_request(model.adapter_id.as_ref(), request)
}

fn explicit_media_requirement(item: &AttachmentItem) -> Option<ModelInputModality> {
    match item.kind {
        AttachmentKind::Image => Some(ModelInputModality::Image),
        AttachmentKind::Pdf => Some(ModelInputModality::Document),
        AttachmentKind::Audio => Some(ModelInputModality::Audio),
        AttachmentKind::Video => Some(ModelInputModality::Video),
        AttachmentKind::File => {
            let mime = item.mime.to_ascii_lowercase();
            if mime.starts_with("text/")
                || matches!(
                    mime.as_str(),
                    "application/json"
                        | "application/xml"
                        | "application/yaml"
                        | "application/x-yaml"
                        | "application/javascript"
                )
            {
                None
            } else {
                Some(ModelInputModality::File)
            }
        }
    }
}

fn unsupported_attachment_modality(
    capabilities: &ModelCapabilities,
    attachment: &AttachmentItem,
) -> Option<ModelInputModality> {
    let required = match attachment.kind {
        AttachmentKind::Image => ModelInputModality::Image,
        AttachmentKind::Pdf => ModelInputModality::Document,
        AttachmentKind::Audio => ModelInputModality::Audio,
        AttachmentKind::Video => ModelInputModality::Video,
        AttachmentKind::File => {
            let mime = attachment.mime.trim().to_ascii_lowercase();
            let text_like = mime.starts_with("text/")
                || matches!(
                    mime.as_str(),
                    "application/json"
                        | "application/xml"
                        | "application/yaml"
                        | "application/x-yaml"
                        | "application/javascript"
                );
            (!text_like).then_some(ModelInputModality::File)?
        }
    };
    capabilities
        .support_for_input_modality(required)
        .is_unsupported()
        .then_some(required)
}

fn elapsed_ms(started_at: Instant) -> u64 {
    started_at.elapsed().as_millis() as u64
}

fn stream_resume_policy_label(policy: StreamResumePolicy) -> &'static str {
    match policy {
        StreamResumePolicy::Disabled => "disabled",
        StreamResumePolicy::ReplaySafePrefix => "replay_safe_prefix",
    }
}

fn retry_reason(err: &ProviderError) -> &'static str {
    match err {
        ProviderError::Http(inner) if inner.is_timeout() => "http_timeout",
        ProviderError::Http(inner) if inner.is_connect() => "http_connect",
        ProviderError::Http(inner) if inner.is_body() => "http_body",
        ProviderError::Http(inner) if inner.is_decode() => "http_decode",
        ProviderError::HttpStatus {
            kind, retryable, ..
        }
        | ProviderError::ProviderClassified {
            kind, retryable, ..
        } if *retryable => provider_error_kind_label(*kind),
        ProviderError::Config(_) => "config_error",
        ProviderError::MediaBudgetExceeded { .. } => "media_budget_exceeded",
        ProviderError::Provider(_) => "provider_error",
        ProviderError::Database(_) => "database_error",
        ProviderError::SerdeJson(_) => "serde_json_error",
        ProviderError::Http(_) => "http_error",
        ProviderError::Io(_) => "io_error",
        ProviderError::Internal(_) => "internal_error",
        _ => "non_retryable",
    }
}

fn provider_error_kind_label(kind: ProviderErrorKind) -> &'static str {
    match kind {
        ProviderErrorKind::Authentication => "authentication",
        ProviderErrorKind::RateLimited => "rate_limited",
        ProviderErrorKind::QuotaExceeded => "quota_exceeded",
        ProviderErrorKind::ContextOverflow => "context_overflow",
        ProviderErrorKind::InvalidRequest => "invalid_request",
        ProviderErrorKind::Unavailable => "unavailable",
        ProviderErrorKind::Timeout => "timeout",
        ProviderErrorKind::Connection => "connection",
        ProviderErrorKind::MalformedResponse => "malformed_response",
        ProviderErrorKind::ToolProtocolViolation => "tool_protocol_violation",
        ProviderErrorKind::Misconfiguration => "misconfiguration",
        ProviderErrorKind::Internal => "internal",
    }
}

#[cfg(test)]
mod circuit_breaker_tests {
    use super::*;

    #[test]
    fn logical_deadline_respects_the_selected_providers_configured_timeout() {
        let provider = |id: &str| {
            Arc::new(PluginRegisteredProvider {
                id: id.to_owned(),
                display_name: id.to_owned(),
                default_model: ModelId::new("test-model"),
                models: Vec::new(),
            })
        };
        let mut registry = ProviderRegistry::new();
        registry.register_arc_with_timeout(provider("slow"), Duration::from_secs(600));
        registry.register_arc_with_timeout(provider("fast"), Duration::from_secs(120));
        let started = RequestDeadline::now();
        let base = started + Duration::from_secs(300);
        assert_eq!(
            registry.configured_request_deadline("slow", base),
            Some(started + Duration::from_secs(600))
        );
        assert_eq!(
            registry.configured_request_deadline("fast", base),
            Some(base)
        );

        registry.register_arc(provider("slow"));
        assert_eq!(
            registry.configured_request_deadline("slow", base),
            Some(base)
        );
    }

    #[test]
    fn dependency_breaker_is_route_local_and_has_one_half_open_probe() {
        let breaker = CircuitBreaker::default();
        let first = BreakerKey::new(
            "provider",
            Some(AdapterId::new("route-a")),
            Dependency::Generation,
        );
        let second = BreakerKey::new(
            "provider",
            Some(AdapterId::new("route-b")),
            Dependency::Generation,
        );
        let unauthorized = ProviderError::classified(
            "provider",
            ProviderErrorKind::Authentication,
            "rejected",
            false,
        );
        for _ in 0..BREAKER_TRIP_THRESHOLD {
            BreakerPermit::acquire(&breaker, &first)
                .unwrap()
                .finish(Some(&unauthorized));
        }
        assert!(BreakerPermit::acquire(&breaker, &first).is_ok());
        let unavailable = ProviderError::classified(
            "provider",
            ProviderErrorKind::Unavailable,
            "unavailable",
            true,
        );
        for _ in 0..BREAKER_TRIP_THRESHOLD {
            BreakerPermit::acquire(&breaker, &first)
                .unwrap()
                .finish(Some(&unavailable));
        }
        assert!(BreakerPermit::acquire(&breaker, &first).is_err());
        assert!(BreakerPermit::acquire(&breaker, &second).is_ok());
        breaker.lock().unwrap().get_mut(&first).unwrap().open_until = Some(RequestDeadline::now());
        let probe = BreakerPermit::acquire(&breaker, &first).unwrap();
        assert!(!probe.allows_retry());
        assert!(BreakerPermit::acquire(&breaker, &first).is_err());
        drop(probe);
        BreakerPermit::acquire(&breaker, &first)
            .unwrap()
            .finish(None);
        assert!(
            BreakerPermit::acquire(&breaker, &first)
                .unwrap()
                .allows_retry()
        );
    }

    #[tokio::test]
    async fn build_http_client_allows_active_stream_past_timeout_and_rejects_stalls() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut req = [0u8; 1024];
                    let n = socket.read(&mut req).await.unwrap_or(0);
                    let head = String::from_utf8_lossy(&req[..n]);
                    if head.starts_with("GET /active ") {
                        // Active stream: 6 chunks spaced 100ms apart (600ms > 250ms read_timeout).
                        let _ = socket
                            .write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\nTransfer-Encoding: chunked\r\nContent-Type: text/event-stream\r\n\r\n")
                            .await;
                        for index in 0..6 {
                            tokio::time::sleep(Duration::from_millis(100)).await;
                            let payload = format!("chunk-{index}\n");
                            let frame = format!("{:x}\r\n{}\r\n", payload.len(), payload);
                            if socket.write_all(frame.as_bytes()).await.is_err() {
                                return;
                            }
                            let _ = socket.flush().await;
                        }
                        let _ = socket.write_all(b"0\r\n\r\n").await;
                        let _ = socket.flush().await;
                    } else if head.starts_with("GET /hung-headers ") {
                        // Hung headers: keep connection open until client disconnects.
                        let _ = socket.read(&mut req).await;
                    } else if head.starts_with("GET /stalled-body ") {
                        // Stalled body: send headers + first chunk, then stall until client disconnects.
                        let _ = socket
                            .write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n")
                            .await;
                        let _ = socket.flush().await;
                        let _ = socket.read(&mut req).await;
                    }
                });
            }
        });

        let client =
            ProviderRegistry::build_http_client(agena_provider::ProviderHttpClientConfig {
                timeout: Duration::from_millis(250),
                connect_timeout: Duration::from_secs(2),
            })
            .unwrap();

        let response = client
            .get(format!("http://{addr}/active"))
            .send()
            .await
            .unwrap();
        let body = response.text().await.unwrap();
        assert_eq!(
            body,
            "chunk-0\nchunk-1\nchunk-2\nchunk-3\nchunk-4\nchunk-5\n"
        );

        let header_err = client
            .get(format!("http://{addr}/hung-headers"))
            .send()
            .await
            .unwrap_err();
        assert!(
            header_err.is_timeout(),
            "expected header timeout, got {header_err}"
        );

        let response = client
            .get(format!("http://{addr}/stalled-body"))
            .send()
            .await
            .unwrap();
        let body_err = response.text().await.unwrap_err();
        assert!(
            body_err.is_timeout(),
            "expected stalled body timeout, got {body_err}"
        );

        server.abort();
    }
}
