//! Concurrent HTML search, conservative URL deduplication and rank fusion.

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::time::Duration;

use agena_plugin_host::PluginError;
use agena_plugin_host::sdk::{
    PluginErrorKind, Result as SdkResult, ToolInvokeOutput, permission_wait::Deadline,
};
use agena_web::{WebSearchEngine, WebSearchResponse, WebSearchResult, canonicalize_url};
use futures_util::{StreamExt, stream::FuturesUnordered};
use serde::Serialize;

use super::{
    CrawlWebSearchInput, WebSearchConfig, WebSearchEngineSelection, clamp_limit, domain_allowed,
};

#[derive(Debug, Clone, Copy, Serialize)]
pub(super) struct HtmlSearchLimits {
    pub(super) max_results: usize,
    pub(super) max_results_per_engine: usize,
    pub(super) max_pages_per_engine: usize,
}

impl HtmlSearchLimits {
    pub(super) fn from_input(input: &CrawlWebSearchInput, config: &WebSearchConfig) -> Self {
        Self {
            max_results: clamp_limit(
                input.max_results,
                config.default_limit as usize,
                config.max_limit as usize,
            ),
            max_results_per_engine: clamp_limit(
                input.max_results_per_engine,
                config.default_results_per_engine as usize,
                config.max_results_per_engine as usize,
            ),
            max_pages_per_engine: clamp_limit(
                input.max_pages_per_engine,
                config.default_pages_per_engine as usize,
                config.max_pages_per_engine as usize,
            ),
        }
    }
}

#[derive(Debug, Serialize)]
pub(super) struct HtmlSearchOutput {
    query: String,
    engine: String,
    attempted_engines: Vec<String>,
    successful_engines: Vec<String>,
    limits: HtmlSearchLimits,
    results: Vec<MergedResult>,
    partial: bool,
    engine_errors: Vec<String>,
    engine_reports: Vec<EngineReport>,
}

#[derive(Debug, Serialize)]
struct EngineReport {
    engine: String,
    status: &'static str,
    result_count: usize,
    pages_fetched: usize,
    cache_hit: bool,
    rendered: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    issue: Option<agena_web::SearchIssue>,
}

#[derive(Debug, Serialize)]
struct MergedResult {
    // Keep the existing title/url/description/source/engine fields. `engine`
    // identifies the best-ranked appearance supplying the displayed metadata.
    #[serde(flatten)]
    result: WebSearchResult,
    engines: Vec<String>,
}

pub(super) async fn search<F, Fut, Batch>(
    input: &CrawlWebSearchInput,
    limits: HtmlSearchLimits,
    timeout: Duration,
    grace: Option<Duration>,
    search_engine: F,
) -> SdkResult<HtmlSearchOutput>
where
    F: Fn(WebSearchEngine, usize, usize, Duration) -> Fut,
    Fut: Future<Output = SdkResult<Batch>>,
    Batch: Into<WebSearchResponse>,
{
    let selection = input
        .engine
        .as_ref()
        .unwrap_or(&WebSearchEngineSelection::Auto);
    let engines = selection.engines();
    let automatic = selection.is_auto();
    let deadline = Deadline::new(timeout);
    // Keep each future in the calling task to preserve its host authority.
    let make_search = |index: usize| {
        let engine = engines[index];
        let search_engine = &search_engine;
        let deadline = &deadline;
        async move {
            let outcome = deadline
                .run(search_engine(
                    engine,
                    limits.max_results_per_engine,
                    limits.max_pages_per_engine,
                    deadline.remaining(),
                ))
                .await
                .unwrap_or_else(|_| {
                    Err(super::search_error_to_plugin(
                        agena_web::CrawlError::SearchUnavailable {
                            provider: engine.label(),
                            issue: agena_web::SearchIssue {
                                kind: agena_web::SearchIssueKind::Timeout,
                                message: "Search source exceeded the active deadline.".into(),
                                http_status: None,
                                retry_after_secs: None,
                            },
                        },
                    ))
                })
                .map(Into::into);
            (index, outcome)
        }
    };
    let first_wave = if automatic {
        3.min(engines.len())
    } else {
        engines.len()
    };
    let mut pending = FuturesUnordered::new();
    for index in 0..first_wave {
        pending.push(make_search(index));
    }
    let mut launched = first_wave;
    let mut outcomes = vec![None; engines.len()];
    let mut distinct = BTreeSet::new();
    let mut finish: Option<Deadline> = None;
    loop {
        let next = if let Some(deadline) = &finish {
            deadline.run(pending.next()).await.ok().flatten()
        } else if automatic && launched < engines.len() {
            match agena_plugin_host::sdk::permission_wait::timeout(
                Duration::from_millis(300),
                pending.next(),
            )
            .await
            {
                Ok(next) => next,
                Err(_) => {
                    pending.push(make_search(launched));
                    launched += 1;
                    continue;
                }
            }
        } else {
            pending.next().await
        };
        let Some((index, outcome)) = next else { break };
        let outcome = outcome.map(|mut batch: WebSearchResponse| {
            let raw_count = batch.results.len();
            let rows =
                normalize_candidates(std::mem::take(&mut batch.results), input, engines[index]);
            if automatic && finish.is_none() && grace.is_some() {
                distinct.extend(rows.iter().map(|row| row.result.url.clone()));
            }
            (batch, raw_count, rows)
        });
        outcomes[index] = Some(outcome);
        if automatic && finish.is_none() {
            if let Some(grace) = grace
                && distinct.len() >= limits.max_results
            {
                finish = Some(Deadline::new(grace));
            } else if launched < engines.len() && pending.len() < first_wave {
                pending.push(make_search(launched));
                launched += 1;
            }
        }
    }
    drop(pending);

    // Process completed sources in selection order for stable ranking and diagnostics.
    let mut batches = Vec::new();
    let mut successful_engines = Vec::new();
    let mut engine_errors = Vec::new();
    let mut engine_reports = Vec::new();
    let mut permission_error = None;
    let mut timeout_error = None;
    let mut unavailable = false;
    let mut skipped = false;
    for (engine, outcome) in engines.iter().copied().zip(outcomes) {
        match outcome {
            Some(Ok((batch, raw_count, rows))) => {
                engine_reports.push(EngineReport {
                    engine: engine.to_string(),
                    status: if !batch.warnings.is_empty() {
                        "partial"
                    } else if raw_count == 0 {
                        "empty"
                    } else {
                        "ok"
                    },
                    result_count: raw_count,
                    pages_fetched: batch.pages_fetched,
                    cache_hit: batch.cache_hit,
                    rendered: batch.rendered,
                    issue: batch.warnings.first().cloned(),
                });
                engine_errors.extend(
                    batch
                        .warnings
                        .iter()
                        .map(|issue| format!("{engine}: {:?}", issue.kind)),
                );
                successful_engines.push(engine.to_string());
                batches.push((engine, rows));
            }
            Some(Err(error)) if engines.len() == 1 => return Err(error),
            Some(Err(error)) => {
                engine_reports.push(EngineReport {
                    engine: engine.to_string(),
                    status: "unavailable",
                    result_count: 0,
                    pages_fetched: 0,
                    cache_hit: false,
                    rendered: false,
                    issue: error
                        .diagnostic
                        .data
                        .as_ref()
                        .and_then(|data| data.get("search_issue"))
                        .and_then(|value| serde_json::from_value(value.clone()).ok()),
                });
                tracing::debug!(%engine, diagnostic = %error.diagnostic_message(), "search source failed");
                engine_errors.push(format!("{engine}: unavailable"));
                match error.kind {
                    PluginErrorKind::PolicyDenied | PluginErrorKind::UserDeclined => {
                        permission_error.get_or_insert(error);
                    }
                    PluginErrorKind::Timeout => {
                        timeout_error.get_or_insert(error);
                    }
                    _ => unavailable = true,
                }
            }
            None => {
                skipped = true;
                engine_reports.push(EngineReport {
                    engine: engine.to_string(),
                    status: "skipped",
                    result_count: 0,
                    pages_fetched: 0,
                    cache_hit: false,
                    rendered: false,
                    issue: None,
                });
            }
        }
    }
    if successful_engines.is_empty()
        && let Some(error) = permission_error
    {
        return Err(error);
    }
    if successful_engines.is_empty()
        && !unavailable
        && let Some(error) = timeout_error
    {
        return Err(error);
    }
    super::ensure_search_available(successful_engines.len(), &engine_errors).map_err(
        |mut error| {
            error.diagnostic.data = Some(serde_json::json!({"engine_reports": engine_reports}));
            error
        },
    )?;
    let mut results = merge_results(batches, limits.max_results);
    super::search_output::bound_snippets(results.iter_mut().map(|row| &mut row.result));
    Ok(HtmlSearchOutput {
        query: input.query.trim().to_owned(),
        engine: selection.label(),
        attempted_engines: engines
            .iter()
            .take(launched)
            .map(ToString::to_string)
            .collect(),
        successful_engines,
        limits,
        results,
        partial: skipped || !engine_errors.is_empty(),
        engine_errors,
        engine_reports,
    })
}

#[derive(Clone)]
struct Candidate {
    position: usize,
    result: WebSearchResult,
}

fn normalize_candidates(
    results: Vec<WebSearchResult>,
    input: &CrawlWebSearchInput,
    engine: WebSearchEngine,
) -> Vec<Candidate> {
    let mut seen = BTreeSet::new();
    results
        .into_iter()
        .enumerate()
        .filter_map(|(index, mut result)| {
            let url = canonicalize_url(&result.url).ok()?.to_string();
            if !domain_allowed(&url, &input.allowed_domains, &input.blocked_domains)
                || !seen.insert(url.clone())
            {
                return None;
            }
            result.url = url;
            result.engine = engine.to_string();
            Some(Candidate {
                position: index + 1,
                result,
            })
        })
        .collect()
}

struct RankedResult {
    merged: MergedResult,
    score: f64,
    best_position: (usize, usize),
}

fn merge_results(
    batches: Vec<(WebSearchEngine, Vec<Candidate>)>,
    limit: usize,
) -> Vec<MergedResult> {
    // Reciprocal rank fusion: sum 1/(60 + rank), with one vote per engine/URL.
    // Scores are ranking signals, not probabilities or factual confidence.
    const RRF_K: f64 = 60.0;
    let mut merged: BTreeMap<String, RankedResult> = BTreeMap::new();
    for (engine_index, (engine, results)) in batches.into_iter().enumerate() {
        for Candidate { position, result } in results {
            let position = (position, engine_index);
            let url = result.url.clone();
            let score = 1.0 / (RRF_K + position.0 as f64);
            match merged.entry(url) {
                std::collections::btree_map::Entry::Vacant(entry) => {
                    entry.insert(RankedResult {
                        merged: MergedResult {
                            result,
                            engines: vec![engine.to_string()],
                        },
                        score,
                        best_position: position,
                    });
                }
                std::collections::btree_map::Entry::Occupied(mut entry) => {
                    let existing = entry.get_mut();
                    existing.score += score;
                    existing.merged.engines.push(engine.to_string());
                    if position < existing.best_position {
                        existing.best_position = position;
                        existing.merged.result = result;
                    }
                }
            }
        }
    }
    let mut ranked: Vec<_> = merged.into_values().collect();
    ranked.sort_by(|left, right| {
        right
            .score
            .total_cmp(&left.score)
            .then_with(|| left.best_position.cmp(&right.best_position))
            .then_with(|| left.merged.result.url.cmp(&right.merged.result.url))
    });
    ranked
        .into_iter()
        .take(limit)
        .map(|ranked| ranked.merged)
        .collect()
}

impl HtmlSearchOutput {
    pub(super) fn into_tool_output(self) -> SdkResult<ToolInvokeOutput> {
        let text = self.to_text();
        let summary = format!("{} results", self.results.len());
        let title = format!("web search {}", self.query);
        let payload =
            serde_json::to_value(self).map_err(|error| PluginError::internal_error(&error))?;
        Ok(ToolInvokeOutput::from_parts(
            title,
            summary,
            text,
            Some(payload),
            BTreeMap::new(),
            Vec::new(),
        ))
    }

    fn to_text(&self) -> String {
        if self.results.is_empty() {
            return if self.partial {
                "No matches from the available search sources.".into()
            } else {
                "No matching pages found.".into()
            };
        }
        let mut text =
            super::search_output::ranked_rows(self.results.iter().map(|row| &row.result));
        if !self.engine_errors.is_empty() {
            text.push_str("\nSome search sources were unavailable or returned partial results.");
        }
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn result(url: &str) -> WebSearchResult {
        WebSearchResult {
            title: "Fixture".into(),
            url: url.into(),
            description: String::new(),
            source: String::new(),
            engine: String::new(),
        }
    }

    #[tokio::test]
    async fn auto_does_not_launch_later_engines_when_primary_results_suffice() {
        let input: CrawlWebSearchInput = serde_json::from_value(serde_json::json!({
            "query": "fixture", "max_results": 1
        }))
        .unwrap();
        let limits = HtmlSearchLimits::from_input(&input, &WebSearchConfig::default());
        let output = search(
            &input,
            limits,
            Duration::from_secs(2),
            Some(Duration::from_millis(10)),
            |engine, _, _, _| async move {
                assert!(WebSearchEngine::ALL[..3].contains(&engine));
                Ok(vec![result("https://example.org/found")])
            },
        )
        .await
        .unwrap();
        assert_eq!(output.attempted_engines.len(), 3);
        assert_eq!(output.results.len(), 1);
    }

    #[tokio::test]
    async fn auto_grace_counts_distinct_filtered_results_and_releases_slow_sources() {
        let input: CrawlWebSearchInput = serde_json::from_value(serde_json::json!({
            "query": "fixture", "max_results": 2, "allowed_domains": ["example.org"]
        }))
        .unwrap();
        let limits = HtmlSearchLimits::from_input(&input, &WebSearchConfig::default());
        let output = tokio::time::timeout(
            Duration::from_secs(2),
            search(
                &input,
                limits,
                Duration::from_secs(20),
                Some(Duration::from_millis(15)),
                |engine, _, _, _| async move {
                    let rows = match engine {
                        WebSearchEngine::DuckDuckGo => vec![
                            result("https://example.org/1"),
                            result("https://excluded.example/page"),
                        ],
                        WebSearchEngine::Bing => vec![result("https://example.org/1#duplicate")],
                        WebSearchEngine::Naver => {
                            tokio::time::sleep(Duration::from_millis(60)).await;
                            vec![result("https://example.org/2")]
                        }
                        WebSearchEngine::Google => std::future::pending().await,
                        _ => Vec::new(),
                    };
                    Ok(rows)
                },
            ),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(output.results.len(), 2);
        assert_eq!(output.results[0].engines, ["duckduckgo", "bing"]);
        assert_eq!(
            output
                .engine_reports
                .iter()
                .find(|entry| entry.engine == "google")
                .unwrap()
                .status,
            "skipped"
        );
        assert!(output.partial);
        assert!(output.engine_errors.is_empty());
    }
}
