//! Bounded content reads, with HTTP-first rendering and immutable continuation.
use super::*;
use agena_plugin_host::sdk::{PluginErrorKind, permission_wait::Deadline};
use agena_web::PageContentStatus;
use serde_json::json;

pub(super) fn fetch_timeout() -> PluginError {
    PluginError::timeout_with_public_detail(
        "web page active deadline elapsed during admission, transport or extraction",
        "Page fetch exceeded its time budget.",
    )
}

pub(super) async fn batch<F, Fut, T>(urls: Vec<String>, concurrency: usize, fetch: F) -> Vec<T>
where
    F: Fn(String) -> Fut,
    Fut: Future<Output = T>,
{
    // Refill each slot when it finishes. Restore input order only for the final output.
    let mut results: Vec<_> = futures_util::stream::iter(urls.into_iter().enumerate())
        .map(|(index, url)| {
            let page = fetch(url);
            async move { (index, page.await) }
        })
        .buffer_unordered(concurrency)
        .collect()
        .await;
    results.sort_unstable_by_key(|(index, _)| *index);
    results.into_iter().map(|(_, page)| page).collect()
}

pub(super) fn unique_urls(urls: &[String]) -> SdkResult<Vec<String>> {
    if !(1..=MAX_FETCH_BATCH as usize).contains(&urls.len()) {
        return Err(PluginError::invalid_params(format!(
            "urls must contain between 1 and {MAX_FETCH_BATCH} entries"
        )));
    }
    let mut seen = BTreeSet::new();
    Ok(urls
        .iter()
        .map(|raw| {
            prepare_fetch_url(raw.trim())
                .map(|url| url.to_string())
                .unwrap_or_else(|_| raw.trim().to_owned())
        })
        .filter(|url| seen.insert(url.clone()))
        .collect())
}

pub(super) fn bounded(
    value: Option<u32>,
    default: u32,
    maximum: u32,
    label: &str,
) -> SdkResult<usize> {
    let value = value.unwrap_or(default);
    if !(1..=maximum).contains(&value) {
        return Err(PluginError::invalid_params(format!(
            "{label} must be between 1 and {maximum}"
        )));
    }
    Ok(value as usize)
}

impl WebPlugin {
    pub(super) async fn fetch_selected(
        &self,
        url: &url::Url,
        use_cache: bool,
        render_js: Option<bool>,
        extractor: Option<agena_web::ExtractionBackend>,
    ) -> SdkResult<Arc<FetchedPage>> {
        let state = self.state()?;
        let config = &state.config;
        if !config.fetch.enabled {
            return Err(PluginError::configuration_required(
                "web.fetch",
                "Enable fetch.enabled to retrieve web pages.",
            ));
        }
        if render_js == Some(true) && !config.browser.enabled {
            return Err(PluginError::configuration_required(
                "web.fetch",
                "Enable browser.enabled to use render_js: true.",
            ));
        }
        let mut options = self.web_fetch_options()?;
        options.extractor = extractor.unwrap_or(config.fetch.extractor);
        let deadline = Deadline::new(options.timeout);
        let use_cache = use_cache && options.extractor == config.fetch.extractor;
        let auto =
            render_js.is_none() && config.browser.enabled && rendered_fetch::runtime_available();
        let plain = deadline
            .run(Box::pin(async {
                if auto
                    && use_cache
                    && let Some(page) = state.pages.rendered(url).await
                {
                    state
                        .host
                        .require_pinned_http_permission(url.to_string())
                        .await?;
                    self.authorize_page(&page).await?;
                    return Ok(page);
                }
                self.fetch_page(
                    url,
                    use_cache,
                    render_js.unwrap_or(false),
                    &options,
                    &deadline,
                )
                .await
            }))
            .await
            .map_err(|_| fetch_timeout())??;
        if auto
            && !plain.rendered
            && (200..300).contains(&plain.status)
            && plain.content_status == PageContentStatus::RequiresJavascript
        {
            return automatic_render(
                plain,
                &deadline,
                Box::pin(self.fetch_page(url, use_cache, true, &options, &deadline)),
            )
            .await;
        }
        Ok(plain)
    }

    async fn fetch_page(
        &self,
        url: &url::Url,
        use_cache: bool,
        render: bool,
        options: &WebFetchOptions,
        deadline: &Deadline,
    ) -> SdkResult<Arc<FetchedPage>> {
        if render {
            rendered_fetch::require_runtime()?;
        }
        let state = self.state()?;
        let require = |target: String| async move {
            if render {
                state.host.require_network_permission(target).await
            } else {
                state.host.require_pinned_http_permission(target).await
            }
        };
        require(url.to_string()).await?;
        let mut fresh = false;
        let page = state
            .pages
            .retrieve(url, render, use_cache, async {
                let mut options = options.clone();
                options.timeout = deadline.remaining();
                let page = if render {
                    Box::pin(rendered_fetch::fetch(self, url, &options)).await?
                } else {
                    let source = state
                        .http_transport
                        .fetch(
                            url,
                            &options,
                            &state.fetch_coordinator,
                            |target| async move {
                                if &target != url {
                                    state
                                        .host
                                        .require_pinned_http_permission(target.to_string())
                                        .await?;
                                }
                                resolve_public_http_route(
                                    &target,
                                    &state.config.network,
                                    state.host.as_ref(),
                                )
                                .await
                            },
                        )
                        .await?;
                    fetch_transport::extract(source, url.clone(), options.extractor).await?
                };
                fresh = true;
                Ok(page)
            })
            .await?;
        if !fresh && !page.final_url.is_empty() && page.final_url != url.as_str() {
            require(page.final_url.clone()).await?;
        }
        Ok(page)
    }

    pub(super) async fn page_output(
        &self,
        page: Arc<FetchedPage>,
        focus: Option<&str>,
        max_chars: usize,
    ) -> SdkResult<ToolInvokeOutput> {
        let id = self.state()?.pages.retain(page.clone()).await;
        self.slice_output(&id, &page, 0, max_chars, focus)
    }

    pub(super) fn slice_output(
        &self,
        id: &str,
        page: &FetchedPage,
        offset: usize,
        max_chars: usize,
        focus: Option<&str>,
    ) -> SdkResult<ToolInvokeOutput> {
        let blocks = focus.map_or_else(Vec::new, |focus| focus_blocks(&page.markdown, focus));
        let mut extras = max_chars.saturating_sub(1);
        let mut focus_budget = (max_chars / 3).min(extras);
        let excerpts: Vec<_> = blocks
            .into_iter()
            .filter_map(|block| {
                let limit = focus_budget.min(700);
                if limit == 0 {
                    return None;
                }
                let prefix = agena_domain::text::truncate_scalars_prefix(block, limit);
                let excerpt = prefix.text.trim_end();
                let chars = excerpt.chars().count();
                focus_budget -= chars;
                extras -= chars;
                (!excerpt.is_empty()).then_some(excerpt)
            })
            .collect();
        // Leave room for the contiguous slice. URLs are returned whole.
        const MAX_LINKS: usize = 32;
        const MAX_LINK_BYTES: usize = 2048;
        let markdown_chars = page.markdown.chars().count().saturating_sub(offset);
        let mut link_budget = extras.saturating_sub((max_chars / 2).max(1).min(markdown_chars));
        let links: Vec<_> = page
            .links
            .iter()
            .filter(|link| link.len() <= MAX_LINK_BYTES)
            .filter_map(|link| {
                let chars = link.chars().count();
                if chars > link_budget {
                    return None;
                }
                link_budget -= chars;
                extras -= chars;
                Some(link.as_str())
            })
            .take(MAX_LINKS)
            .collect();
        let slice =
            agena_web::page_slice(&page.markdown, offset, extras + usize::from(max_chars > 0))
                .map_err(PluginError::invalid_params)?;
        let omitted = page.links.len() - links.len();
        let mut warnings = page.warnings.clone();
        if omitted > 0 {
            warnings.push(format!("Omitted {omitted} links from this slice."));
        }
        let mut payload = json!({
            "url": page.url, "canonical_url": page.canonical_url, "final_url": page.final_url,
            "title": page.title, "markdown": slice.markdown, "content_type": page.content_type,
            "status": page.status, "truncated": page.truncated, "rendered": page.rendered,
            "extraction_backend": page.extraction_backend, "extraction_strategy": page.extraction_strategy,
            "content_status": page.content_status, "raw_html_hash": page.raw_html_hash,
            "page_id": id, "offset": slice.offset, "returned_chars": slice.returned_chars,
            "total_chars": slice.total_chars, "next_offset": slice.next_offset,
            "available_markdown_bytes": page.markdown.len(), "available_link_count": page.links.len(),
            "omitted_link_count": omitted,
            "output_truncated": offset > 0 || slice.next_offset.is_some() || omitted > 0,
        });
        for (key, value) in [("etag", &page.etag), ("last_modified", &page.last_modified)] {
            if let Some(value) = value {
                payload[key] = json!(value);
            }
        }
        if !links.is_empty() {
            payload["links"] = json!(links);
        }
        if !warnings.is_empty() {
            payload["warnings"] = json!(warnings);
        }
        if focus.is_some() {
            payload["focus_excerpts"] = json!(excerpts);
        }
        let mut text = format!(
            "{}

{}",
            page.final_url, slice.markdown
        );
        if !excerpts.is_empty() {
            text.push_str(
                "

Related excerpts
",
            );
            text.push_str(&excerpts.join(
                "

",
            ));
        }
        for warning in warnings {
            text.push_str(&format!(
                "

{warning}"
            ));
        }
        if let Some(next) = slice.next_offset {
            text.push_str(&format!(
                "

Continue with web.read page_id={id}, offset={next}."
            ));
        }
        let title = if page.title.is_empty() || page.title == page.final_url {
            url::Url::parse(&page.final_url)
                .ok()
                .and_then(|url| url.host_str().map(str::to_owned))
                .unwrap_or_else(|| "Web page".into())
        } else {
            page.title.clone()
        };
        let status = match page.content_status {
            PageContentStatus::Readable if (200..300).contains(&page.status) && !page.truncated => {
                let method = if page.rendered { " · rendered" } else { "" };
                format!("{} characters{method}", slice.returned_chars)
            }
            PageContentStatus::Readable if page.truncated => {
                format!("HTTP {} · source clipped", page.status)
            }
            PageContentStatus::Readable => format!("HTTP {}", page.status),
            PageContentStatus::RequiresJavascript => "JavaScript required".into(),
            PageContentStatus::Empty => format!("HTTP {} · empty page", page.status),
            PageContentStatus::Blocked => format!("HTTP {} · blocked", page.status),
            PageContentStatus::TooComplex => "Extraction limit reached".into(),
        };
        Ok(ToolInvokeOutput::from_parts(
            title,
            status,
            text,
            Some(payload),
            BTreeMap::new(),
            Vec::new(),
        ))
    }

    pub(super) async fn authorize_page(&self, page: &FetchedPage) -> SdkResult<()> {
        self.authorize_urls(&page.url, &page.final_url).await
    }

    pub(super) async fn authorize_urls(&self, requested: &str, destination: &str) -> SdkResult<()> {
        if destination.is_empty() {
            return Err(PluginError::invalid_params(
                "This legacy document has no transport provenance. Fetch it again.",
            ));
        }
        let host = &self.state()?.host;
        for url in
            std::iter::once(requested).chain((destination != requested).then_some(destination))
        {
            host.require_network_permission(url.to_owned()).await?;
        }
        Ok(())
    }
}

async fn automatic_render(
    mut plain: Arc<FetchedPage>,
    deadline: &Deadline,
    render: impl Future<Output = SdkResult<Arc<FetchedPage>>>,
) -> SdkResult<Arc<FetchedPage>> {
    let error = match deadline.run(render).await {
        Ok(Ok(page)) => return Ok(page),
        Ok(Err(error))
            if matches!(
                error.kind,
                PluginErrorKind::PolicyDenied | PluginErrorKind::UserDeclined
            ) =>
        {
            return Err(error);
        }
        Ok(Err(error)) => error,
        Err(_) => fetch_timeout(),
    };
    tracing::warn!(diagnostic = %error.diagnostic_message(), "automatic rendered read failed");
    Arc::make_mut(&mut plain).warnings.push(
        "Automatic rendering did not produce a usable response. Showing the HTTP page.".into(),
    );
    Ok(plain)
}

fn focus_blocks<'a>(markdown: &'a str, focus: &str) -> Vec<&'a str> {
    let terms = focus_terms(focus);
    if terms.is_empty() {
        return Vec::new();
    }
    let mut best = Vec::with_capacity(3);
    for block in markdown
        .split("\n\n")
        .map(str::trim)
        .filter(|block| !block.is_empty())
    {
        let score = score_focus_block(block, &terms);
        if score == 0 {
            continue;
        }
        // Equal scores keep source order. Materialize text only for the final three.
        let index = best.partition_point(|&(rank, _)| rank >= score);
        if index < 3 {
            if best.len() == 3 {
                best.pop();
            }
            best.insert(index, (score, block));
        }
    }
    best.into_iter().map(|(_, block)| block).collect()
}

fn focus_terms(focus: &str) -> Vec<String> {
    let mut terms = Vec::new();
    let normalized_focus = focus.trim().to_lowercase();
    if !normalized_focus.is_empty() {
        terms.push(normalized_focus);
    }

    let mut token = String::new();
    for ch in focus.chars() {
        if ch.is_alphanumeric() {
            token.extend(ch.to_lowercase());
        } else if !token.is_empty() {
            push_focus_term(&mut terms, &mut token);
        }
    }
    if !token.is_empty() {
        push_focus_term(&mut terms, &mut token);
    }

    terms.sort();
    terms.dedup();
    terms
}

fn push_focus_term(terms: &mut Vec<String>, token: &mut String) {
    let keep = token.chars().count() >= 3
        || token
            .chars()
            .any(|ch| !ch.is_ascii() && !ch.is_whitespace());
    if keep {
        terms.push(std::mem::take(token));
    } else {
        token.clear();
    }
}

fn score_focus_block(block: &str, terms: &[String]) -> usize {
    let normalized = block.to_lowercase();
    let mut score = 0;
    for term in terms {
        if normalized.contains(term) {
            score += if term.contains(' ') || term.chars().count() > 12 {
                4
            } else {
                1
            };
        }
    }
    score
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::Notify;

    #[tokio::test]
    async fn automatic_render_timeout_keeps_the_http_shell_and_denials_stay_typed() {
        let url = url::Url::parse("https://example.test/").unwrap();
        let mut page = agena_web::extract_page_from_body(
            &url,
            &url,
            "text/plain",
            200,
            false,
            false,
            "shell",
            None,
            None,
        );
        page.content_status = PageContentStatus::RequiresJavascript;
        let plain = Arc::new(page);
        let result = automatic_render(
            plain.clone(),
            &Deadline::new(Duration::from_millis(1)),
            std::future::pending(),
        )
        .await
        .unwrap();
        assert_eq!(result.markdown, plain.markdown);
        assert_eq!(result.status, 200);
        assert_eq!(result.content_status, PageContentStatus::RequiresJavascript);
        assert!(
            result
                .warnings
                .iter()
                .any(|warning| warning.contains("Showing the HTTP page"))
        );
        for kind in [PluginErrorKind::PolicyDenied, PluginErrorKind::UserDeclined] {
            let error = automatic_render(
                plain.clone(),
                &Deadline::new(Duration::from_secs(1)),
                async { Err(PluginError::from_kind(kind, "fixture denial")) },
            )
            .await
            .unwrap_err();
            assert_eq!(error.kind, kind);
        }
    }

    #[test]
    fn page_output_retains_exact_urls_and_counts_omissions() {
        let base = "https://example.test/";
        let exact = format!("{base}{}", "x".repeat(2048 - base.len()));
        let overlong = format!("{exact}y");
        let url = url::Url::parse(base).unwrap();
        let mut page = agena_web::extract_page_from_body(
            &url,
            &url,
            "text/plain",
            200,
            false,
            false,
            "body",
            None,
            None,
        );
        page.links = [overlong, exact.clone()]
            .into_iter()
            .chain((0..32).map(|index| format!("{base}{index}")))
            .collect();
        let output = WebPlugin::new()
            .slice_output("page", &page, 0, 8000, None)
            .unwrap();
        let payload = output.payload.unwrap();
        let links = payload["links"].as_array().unwrap();
        assert_eq!(links.len(), 32);
        assert_eq!(links[0], exact);
        assert_eq!(links[31], format!("{base}30"));
        assert_eq!(payload["available_link_count"], 34);
        assert_eq!(payload["omitted_link_count"], 2);
        assert_eq!(payload["output_truncated"], true);
        assert!(payload["next_offset"].is_null());
        assert!(output.output_text.contains("Omitted 2 links"));
    }

    #[test]
    fn markdown_focus_and_whole_links_share_one_unicode_budget() {
        let url = url::Url::parse("https://example.test/").unwrap();
        let mut page = agena_web::extract_page_from_body(
            &url,
            &url,
            "text/plain",
            200,
            false,
            false,
            &"界 focus\n\n".repeat(50),
            None,
            None,
        );
        page.links = vec![url.to_string(), format!("{url}{}", "x".repeat(80))];
        let output = WebPlugin::new()
            .slice_output("page", &page, 0, 100, Some("focus"))
            .unwrap();
        let payload = output.payload.unwrap();
        let count = |value: &serde_json::Value| value.as_str().unwrap().chars().count();
        let excerpts = payload["focus_excerpts"].as_array().unwrap();
        let links = payload["links"].as_array().unwrap();
        assert_eq!(links, &[json!(url.as_str())]);
        assert_eq!(excerpts.len(), 3);
        let returned = count(&payload["markdown"]);
        assert_eq!(
            returned
                + excerpts.iter().map(count).sum::<usize>()
                + links.iter().map(count).sum::<usize>(),
            100
        );
        assert_eq!(payload["next_offset"], returned);
    }

    #[tokio::test]
    async fn batch_refills_a_finished_slot_before_the_first_page_returns() {
        let released = Notify::new();
        let results = tokio::time::timeout(
            Duration::from_secs(1),
            batch(
                vec!["slow".into(), "fast".into(), "last".into()],
                2,
                |url| {
                    let released = &released;
                    async move {
                        match url.as_str() {
                            "slow" => released.notified().await,
                            "last" => released.notify_one(),
                            _ => {}
                        }
                        url
                    }
                },
            ),
        )
        .await
        .unwrap();
        assert_eq!(results, ["slow", "fast", "last"]);
    }
}
