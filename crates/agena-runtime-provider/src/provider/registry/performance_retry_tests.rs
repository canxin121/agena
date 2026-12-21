use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;

use super::*;
use crate::provider::core::CompletionEventStream;
use agena_domain::{Model, ModelId, ProviderId};
use agena_plugin_host::ProviderDescriptor;

struct EmptyThenText {
    model: ModelId,
    calls: Arc<AtomicUsize>,
    always_empty: bool,
}

#[async_trait::async_trait]
impl ModelRuntime for EmptyThenText {
    fn id(&self) -> &str {
        "performance-fixture"
    }
    fn default_model(&self) -> &ModelId {
        &self.model
    }
    async fn list_models(&self) -> Result<Vec<Model>, ProviderError> {
        Ok(Vec::new())
    }
    async fn complete(&self, _: CompletionRequest) -> Result<CompletionResponse, ProviderError> {
        unreachable!("the fixture only serves streaming requests")
    }
    async fn complete_stream(
        &self,
        _: CompletionRequest,
    ) -> Result<CompletionEventStream, ProviderError> {
        let attempt = self.calls.fetch_add(1, Ordering::SeqCst);
        let provider_id = ProviderId::new(self.id());
        let model = self.model.clone();
        let mut events = Vec::new();
        if attempt > 0 && !self.always_empty {
            events.push(Ok(CompletionStreamEvent::TextDelta {
                provider_id: provider_id.clone(),
                model: model.clone(),
                delta: "answer".into(),
            }));
        }
        events.push(Ok(CompletionStreamEvent::Completed {
            provider_id,
            model,
            finish_reason: Some(agena_provider::CompletionFinishReason::Stop),
            usage: Some(CompletionUsage {
                input_tokens: 10 + attempt as u64,
                output_tokens: if attempt > 0 && !self.always_empty {
                    20
                } else {
                    0
                },
                ..Default::default()
            }),
            provider_metadata: None,
            end_turn: None,
        }));
        Ok(Box::pin(futures_util::stream::iter(events)))
    }
}

#[test]
fn plugin_provider_listing_preserves_an_existing_executable() {
    let mut registry = ProviderRegistry::new();
    let runtime: Arc<dyn ModelRuntime> = Arc::new(EmptyThenText {
        model: ModelId::new("executable-model"),
        calls: Arc::new(AtomicUsize::new(0)),
        always_empty: false,
    });
    registry.register_arc_with_timeout(runtime.clone(), Duration::from_secs(600));
    registry
        .register_plugin_provider(ProviderDescriptor {
            id: runtime.id().to_owned(),
            display_name: "Plugin catalog entry".into(),
            models: vec!["stub-model".into()],
            endpoint: None,
            kind: Default::default(),
        })
        .unwrap();
    assert!(Arc::ptr_eq(&registry.get(runtime.id()).unwrap(), &runtime));
    assert_eq!(
        registry.request_timeouts[runtime.id()],
        Duration::from_secs(600)
    );
}

async fn empty_retry_events(always_empty: bool) -> (usize, Vec<CompletionStreamEvent>) {
    let calls = Arc::new(AtomicUsize::new(0));
    let mut registry = ProviderRegistry::new();
    registry.retry_policy = super::super::RequestRetryPolicy {
        max_retries: 1,
        base_delay: Duration::ZERO,
        max_delay: Duration::ZERO,
    };
    registry.register(EmptyThenText {
        model: ModelId::new("test-model"),
        calls: calls.clone(),
        always_empty,
    });
    let request = serde_json::from_value(serde_json::json!({
        "model": "test-model", "messages": [],
    }))
    .unwrap();
    let mut stream = registry
        .complete_stream(&ModelRef::new("performance-fixture", "test-model"), request)
        .await
        .unwrap();
    let mut events = Vec::new();
    while let Some(event) = stream.next().await {
        events.push(event.unwrap());
    }
    (calls.load(Ordering::SeqCst), events)
}

#[tokio::test]
async fn performance_empty_retry_preserves_every_sample_and_only_one_terminal_event() {
    let (calls, events) = empty_retry_events(false).await;
    assert_eq!(calls, 2);
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, CompletionStreamEvent::ProviderRetry { .. }))
            .count(),
        1
    );
    let terminal = events
        .iter()
        .filter_map(|event| match event {
            CompletionStreamEvent::Completed { usage, .. } => usage.as_ref(),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(terminal.len(), 1);
    let usage = terminal[0];
    assert_eq!(usage.requests, 2);
    assert_eq!(usage.input_tokens, 21);
    assert_eq!(usage.output_tokens, 20);
    assert_eq!(usage.performance.len(), 2);
    assert_eq!(
        usage
            .performance
            .iter()
            .filter(|sample| sample.generated_tokens == Some(0))
            .count(),
        1
    );
    assert_eq!(
        usage.request_performance.unwrap().generated_tokens,
        Some(20)
    );
    assert_eq!(usage.request_usage_snapshot().input_tokens, 11);
    assert_eq!(usage.request_usage_snapshot().output_tokens, 20);
}

#[tokio::test]
async fn performance_exhausted_empty_retry_keeps_usage_and_final_terminal_event() {
    let (calls, events) = empty_retry_events(true).await;
    assert_eq!(calls, 2);
    let terminal = events
        .iter()
        .filter_map(|event| match event {
            CompletionStreamEvent::Completed { usage, .. } => usage.as_ref(),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(terminal.len(), 1);
    let usage = terminal[0];
    assert_eq!(usage.requests, 2);
    assert_eq!(usage.input_tokens, 21);
    assert_eq!(usage.performance.len(), 2);
    assert_eq!(usage.request_performance.unwrap().generated_tokens, Some(0));
    assert_eq!(usage.request_usage_snapshot().input_tokens, 11);
}

#[test]
fn replay_holds_new_content_until_all_prefixes_match() {
    let event = |delta: &str| CompletionStreamEvent::TextDelta {
        provider_id: ProviderId::new("fixture"),
        model: ModelId::new("fixture-model"),
        delta: delta.to_owned(),
    };
    let reasoning = CompletionStreamEvent::ThinkingDelta {
        provider_id: ProviderId::new("fixture"),
        model: ModelId::new("fixture-model"),
        delta: "reason".to_owned(),
    };
    let structural = CompletionStreamEvent::ToolCallDelta {
        provider_id: ProviderId::new("fixture"),
        model: ModelId::new("fixture-model"),
        stream_key: "index:0".to_owned(),
        id: Some("one".to_owned()),
        name: Some("tools_call".to_owned()),
        arguments_delta: "{".to_owned(),
    };
    let history = vec![event("same"), reasoning.clone(), structural.clone()];
    let mut prefix = ReplayPrefix::new(&history);
    let mut suffix = event("same and new");
    assert!(prefix.consume(&mut suffix, &history).unwrap());
    assert_eq!(suffix, event(" and new"));
    assert!(!prefix.aligned());
    let mut reasoning = reasoning;
    assert!(!prefix.consume(&mut reasoning, &history).unwrap());
    assert!(!prefix.aligned());
    let mut structural = structural;
    assert!(!prefix.consume(&mut structural, &history).unwrap());
    assert!(prefix.aligned());
    assert_eq!(prefix.matched_events, 3);
}

struct InterruptedThenReplayedText {
    model: ModelId,
    calls: Arc<AtomicUsize>,
}

#[async_trait::async_trait]
impl ModelRuntime for InterruptedThenReplayedText {
    fn id(&self) -> &str {
        "replay-fixture"
    }
    fn default_model(&self) -> &ModelId {
        &self.model
    }
    fn stream_resume_policy(&self) -> agena_provider::StreamResumePolicy {
        agena_provider::StreamResumePolicy::ReplaySafePrefix
    }
    async fn list_models(&self) -> Result<Vec<Model>, ProviderError> {
        Ok(Vec::new())
    }
    async fn complete(&self, _: CompletionRequest) -> Result<CompletionResponse, ProviderError> {
        unreachable!("the fixture only serves streaming requests")
    }
    async fn complete_stream(
        &self,
        _: CompletionRequest,
    ) -> Result<CompletionEventStream, ProviderError> {
        let attempt = self.calls.fetch_add(1, Ordering::SeqCst);
        let provider_id = ProviderId::new(self.id());
        let model = self.model.clone();
        let delta = |text: &str| CompletionStreamEvent::TextDelta {
            provider_id: provider_id.clone(),
            model: model.clone(),
            delta: text.to_owned(),
        };
        let mut events: Vec<Result<CompletionStreamEvent, ProviderError>> = Vec::new();
        if attempt == 0 {
            events.push(Ok(delta("Hel")));
            events.push(Err(ProviderError::classified(
                self.id(),
                agena_provider::ProviderErrorKind::MalformedResponse,
                "upstream HTTP transport failed (MalformedResponse): interrupted stream",
                true,
            )));
        } else {
            events.push(Ok(delta("He")));
            events.push(Ok(delta("llo wor")));
            events.push(Ok(delta("ld")));
            events.push(Ok(CompletionStreamEvent::Completed {
                provider_id,
                model,
                finish_reason: Some(agena_provider::CompletionFinishReason::Stop),
                usage: Some(CompletionUsage::default()),
                provider_metadata: None,
                end_turn: None,
            }));
        }
        Ok(Box::pin(futures_util::stream::iter(events)))
    }
}

#[tokio::test]
async fn replay_recovers_mid_stream_interruption_with_rechunked_output() {
    let calls = Arc::new(AtomicUsize::new(0));
    let mut registry = ProviderRegistry::new();
    registry.retry_policy = super::super::RequestRetryPolicy {
        max_retries: 2,
        base_delay: Duration::ZERO,
        max_delay: Duration::ZERO,
    };
    registry.register(InterruptedThenReplayedText {
        model: ModelId::new("test-model"),
        calls: calls.clone(),
    });
    let request = serde_json::from_value(serde_json::json!({
        "model": "test-model", "messages": [],
    }))
    .unwrap();
    let mut stream = registry
        .complete_stream(&ModelRef::new("replay-fixture", "test-model"), request)
        .await
        .unwrap();
    let mut events = Vec::new();
    while let Some(event) = stream.next().await {
        events.push(event.unwrap());
    }
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    let text: String = events
        .iter()
        .filter_map(|event| match event {
            CompletionStreamEvent::TextDelta { delta, .. } => Some(delta.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(text, "Hello world");
    assert!(
        events
            .iter()
            .any(|event| matches!(event, CompletionStreamEvent::ProviderRetry { .. }))
    );
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, CompletionStreamEvent::Completed { .. }))
            .count(),
        1
    );
}

struct ReplayedReasoningVariant {
    model: ModelId,
    calls: Arc<AtomicUsize>,
    replayed_reasoning: Option<&'static str>,
}

#[async_trait::async_trait]
impl ModelRuntime for ReplayedReasoningVariant {
    fn id(&self) -> &str {
        "reasoning-replay-fixture"
    }
    fn default_model(&self) -> &ModelId {
        &self.model
    }
    fn stream_resume_policy(&self) -> agena_provider::StreamResumePolicy {
        agena_provider::StreamResumePolicy::ReplaySafePrefix
    }
    async fn list_models(&self) -> Result<Vec<Model>, ProviderError> {
        Ok(Vec::new())
    }
    async fn complete(&self, _: CompletionRequest) -> Result<CompletionResponse, ProviderError> {
        unreachable!("the fixture only serves streaming requests")
    }
    async fn complete_stream(
        &self,
        _: CompletionRequest,
    ) -> Result<CompletionEventStream, ProviderError> {
        let attempt = self.calls.fetch_add(1, Ordering::SeqCst);
        let provider_id = ProviderId::new(self.id());
        let model = self.model.clone();
        let text = |delta: &str| CompletionStreamEvent::TextDelta {
            provider_id: provider_id.clone(),
            model: model.clone(),
            delta: delta.to_owned(),
        };
        let thinking = |delta: &str| CompletionStreamEvent::ThinkingDelta {
            provider_id: provider_id.clone(),
            model: model.clone(),
            delta: delta.to_owned(),
        };
        let mut events: Vec<Result<CompletionStreamEvent, ProviderError>> = Vec::new();
        if attempt == 0 {
            events.push(Ok(thinking("old plan")));
            events.push(Ok(text("Hello")));
            events.push(Err(ProviderError::classified(
                self.id(),
                agena_provider::ProviderErrorKind::MalformedResponse,
                "upstream HTTP transport failed (MalformedResponse): interrupted stream",
                true,
            )));
        } else {
            if let Some(reasoning) = self.replayed_reasoning {
                events.push(Ok(thinking(reasoning)));
            }
            events.push(Ok(text("Hello world")));
            events.push(Ok(CompletionStreamEvent::Completed {
                provider_id,
                model,
                finish_reason: Some(agena_provider::CompletionFinishReason::Stop),
                usage: Some(CompletionUsage::default()),
                provider_metadata: None,
                end_turn: None,
            }));
        }
        Ok(Box::pin(futures_util::stream::iter(events)))
    }
}

async fn replay_reasoning_case(
    replayed_reasoning: Option<&'static str>,
) -> (usize, Vec<CompletionStreamEvent>) {
    let calls = Arc::new(AtomicUsize::new(0));
    let mut registry = ProviderRegistry::new();
    registry.retry_policy = super::super::RequestRetryPolicy {
        max_retries: 2,
        base_delay: Duration::ZERO,
        max_delay: Duration::ZERO,
    };
    registry.register(ReplayedReasoningVariant {
        model: ModelId::new("test-model"),
        calls: calls.clone(),
        replayed_reasoning,
    });
    let request = serde_json::from_value(serde_json::json!({
        "model": "test-model", "messages": [],
    }))
    .unwrap();
    let mut stream = registry
        .complete_stream(
            &ModelRef::new("reasoning-replay-fixture", "test-model"),
            request,
        )
        .await
        .unwrap();
    let mut events = Vec::new();
    while let Some(event) = stream.next().await {
        events.push(event.expect("a regenerated reasoning stream must not abort replay"));
    }
    (calls.load(Ordering::SeqCst), events)
}

#[tokio::test]
async fn replay_tolerates_regenerated_reasoning_without_duplicating_it() {
    let (calls, events) = replay_reasoning_case(Some("different plan")).await;
    assert_eq!(calls, 2);
    let reasoning: String = events
        .iter()
        .filter_map(|event| match event {
            CompletionStreamEvent::ThinkingDelta { delta, .. } => Some(delta.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(reasoning, "old plan");
    let text: String = events
        .iter()
        .filter_map(|event| match event {
            CompletionStreamEvent::TextDelta { delta, .. } => Some(delta.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(text, "Hello world");
}

#[tokio::test]
async fn replay_tolerates_omitted_reasoning_and_continues_answer() {
    let (calls, events) = replay_reasoning_case(None).await;
    assert_eq!(calls, 2);
    let reasoning: String = events
        .iter()
        .filter_map(|event| match event {
            CompletionStreamEvent::ThinkingDelta { delta, .. } => Some(delta.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(reasoning, "old plan");
    let text: String = events
        .iter()
        .filter_map(|event| match event {
            CompletionStreamEvent::TextDelta { delta, .. } => Some(delta.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(text, "Hello world");
}

struct LongActiveStream {
    model: ModelId,
}

#[async_trait::async_trait]
impl ModelRuntime for LongActiveStream {
    fn id(&self) -> &str {
        "long-active-fixture"
    }
    fn default_model(&self) -> &ModelId {
        &self.model
    }
    async fn list_models(&self) -> Result<Vec<Model>, ProviderError> {
        Ok(Vec::new())
    }
    async fn complete(&self, _: CompletionRequest) -> Result<CompletionResponse, ProviderError> {
        unreachable!("streaming fixture")
    }
    async fn complete_stream(
        &self,
        _: CompletionRequest,
    ) -> Result<CompletionEventStream, ProviderError> {
        let provider_id = ProviderId::new(self.id());
        let model = self.model.clone();
        Ok(Box::pin(async_stream::try_stream! {
            // 5 reasoning chunks * 60ms = 300ms (> 150ms configured provider timeout).
            for index in 0..5 {
                tokio::time::sleep(Duration::from_millis(60)).await;
                yield CompletionStreamEvent::ThinkingDelta {
                    provider_id: provider_id.clone(),
                    model: model.clone(),
                    delta: format!("thought-{index};"),
                };
            }
            // Simulate 300ms of buffered OpenAI Responses `function_call_arguments.delta`
            // frames (no semantic CompletionStreamEvent emitted yet, but wire activity arrives).
            for _ in 0..5 {
                tokio::time::sleep(Duration::from_millis(60)).await;
                super::super::stream_watchdog::record_stream_activity();
            }
            yield CompletionStreamEvent::ToolCallSnapshot {
                provider_id: provider_id.clone(),
                model: model.clone(),
                stream_key: "idx:1".to_owned(),
                id: Some("call_1".to_owned()),
                name: Some("tools_list".to_owned()),
                arguments_json: "{}".to_owned(),
                authoritative: true,
            };
            yield CompletionStreamEvent::Completed {
                provider_id,
                model,
                finish_reason: Some(agena_provider::CompletionFinishReason::ToolCalls),
                usage: None,
                provider_metadata: None,
                end_turn: None,
            };
        }))
    }
}

struct StalledStream {
    model: ModelId,
}

#[async_trait::async_trait]
impl ModelRuntime for StalledStream {
    fn id(&self) -> &str {
        "stalled-fixture"
    }
    fn default_model(&self) -> &ModelId {
        &self.model
    }
    async fn list_models(&self) -> Result<Vec<Model>, ProviderError> {
        Ok(Vec::new())
    }
    async fn complete(&self, _: CompletionRequest) -> Result<CompletionResponse, ProviderError> {
        unreachable!("streaming fixture")
    }
    async fn complete_stream(
        &self,
        _: CompletionRequest,
    ) -> Result<CompletionEventStream, ProviderError> {
        let provider_id = ProviderId::new(self.id());
        let model = self.model.clone();
        Ok(Box::pin(async_stream::try_stream! {
            yield CompletionStreamEvent::ThinkingDelta {
                provider_id,
                model,
                delta: "started".to_owned(),
            };
            std::future::pending::<()>().await;
        }))
    }
}

#[tokio::test]
async fn active_stream_outlives_configured_timeout_and_buffered_tool_streaming() {
    let mut registry = ProviderRegistry::new();
    registry.register_arc_with_timeout(
        Arc::new(LongActiveStream {
            model: ModelId::new("test-model"),
        }),
        Duration::from_millis(150),
    );
    let request: CompletionRequest = serde_json::from_value(serde_json::json!({
        "model": "test-model",
        "messages": [],
        "tools": [{
            "name": "tools_list",
            "description": "List tools",
            "input_schema": {"type": "object", "properties": {}},
            "output_schema": {"type": "object"}
        }]
    }))
    .unwrap();
    let mut stream = registry
        .complete_stream(&ModelRef::new("long-active-fixture", "test-model"), request)
        .await
        .unwrap();
    let mut events = Vec::new();
    while let Some(event) = stream.next().await {
        events.push(event.unwrap());
    }
    assert!(
        events
            .iter()
            .any(|event| matches!(event, CompletionStreamEvent::ToolCallSnapshot { name: Some(n), .. } if n == "tools_list")),
        "expected buffered tool call snapshot after 600ms of active streaming: {events:?}"
    );
    assert!(matches!(
        events.last(),
        Some(CompletionStreamEvent::Completed { .. })
    ));
}

#[tokio::test]
async fn stalled_stream_honors_configured_provider_request_timeout() {
    let mut registry = ProviderRegistry::new();
    registry.retry_policy = super::super::RequestRetryPolicy {
        max_retries: 0,
        base_delay: Duration::ZERO,
        max_delay: Duration::ZERO,
    };
    registry.register_arc_with_timeout(
        Arc::new(StalledStream {
            model: ModelId::new("test-model"),
        }),
        Duration::from_millis(180),
    );
    let request: CompletionRequest = serde_json::from_value(serde_json::json!({
        "model": "test-model",
        "messages": [],
    }))
    .unwrap();
    let started = tokio::time::Instant::now();
    let mut stream = registry
        .complete_stream(&ModelRef::new("stalled-fixture", "test-model"), request)
        .await
        .unwrap();
    assert!(matches!(
        stream.next().await.unwrap().unwrap(),
        CompletionStreamEvent::ThinkingDelta { .. }
    ));
    let err = stream.next().await.unwrap().unwrap_err();
    let elapsed = started.elapsed();
    assert_eq!(err.provider_error_kind(), Some(ProviderErrorKind::Timeout));
    assert!(
        elapsed >= Duration::from_millis(150) && elapsed < Duration::from_secs(2),
        "watchdog did not match configured 180ms provider timeout: {elapsed:?}"
    );
}
