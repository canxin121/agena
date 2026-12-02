//! Bounded content reads, with HTTP-first rendering and immutable continuation.
use super::*;

pub(super) async fn select_fetch<F, Fut>(
    render_js: Option<bool>,
    browser_enabled: bool,
    timeout: Duration,
    fetch: F,
) -> SdkResult<FetchedPage>
where
    F: Fn(bool) -> Fut,
    Fut: Future<Output = SdkResult<FetchedPage>>,
{
    let deadline = agena_plugin_host::sdk::permission_wait::Deadline::new(timeout);
    let mut page = deadline
        .run(fetch(render_js == Some(true)))
        .await
        .map_err(|_| {
            PluginError::timeout_with_public_detail(
                "web page overall active deadline elapsed",
                "Page fetch exceeded its time budget, including admission and rendering.",
            )
        })??;
    if render_js.is_none()
        && browser_enabled
        && !page.rendered
        && (200..300).contains(&page.status)
        && page.content_status == agena_web::PageContentStatus::RequiresJavascript
    {
        match deadline.run(fetch(true)).await {
            Ok(Ok(mut rendered)) => {
                rendered.warnings.push("HTTP returned a JavaScript shell; retried once in an isolated browser context.".into());
                return Ok(rendered);
            }
            Ok(Err(error)) if matches!(error.kind,
                agena_plugin_host::sdk::PluginErrorKind::PolicyDenied
                    | agena_plugin_host::sdk::PluginErrorKind::UserDeclined) => return Err(error),
            Ok(Err(error)) => {
                tracing::warn!(diagnostic = %error.diagnostic_message(), "automatic rendered read failed");
                page.warnings.push("Automatic browser retry failed; the returned content is the original HTTP shell.".into());
            }
            Err(_) => page.warnings.push("Automatic browser retry exhausted the shared fetch time budget; the returned content is the original HTTP shell.".into()),
        }
    }
    Ok(page)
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
    ) -> SdkResult<FetchedPage> {
        let config = self.config()?;
        select_fetch(
            render_js,
            config.browser.enabled,
            Duration::from_secs(config.fetch.request.timeout_secs),
            |render| {
                Box::pin(self.fetch_page_with_extractor(
                    url,
                    use_cache,
                    render,
                    extractor.unwrap_or(config.fetch.extractor),
                ))
            },
        )
        .await
    }

    pub(super) async fn page_output(
        &self,
        page: FetchedPage,
        focus: Option<&str>,
        max_chars: usize,
    ) -> SdkResult<ToolInvokeOutput> {
        let id = self
            .state()?
            .snapshots
            .insert(page.clone())
            .await
            .map_err(crawl_error_to_plugin)?;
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
        let slice = agena_web::page_slice(&page.markdown, offset, max_chars)
            .map_err(|error| PluginError::invalid_params(error.to_string()))?;
        let mut returned = page.clone();
        returned.markdown = slice.markdown.clone();
        const MAX_LINKS: usize = 32;
        const MAX_LINK_BYTES: usize = 2048;
        returned.links.retain(|link| link.len() <= MAX_LINK_BYTES);
        returned.links.truncate(MAX_LINKS);
        let omitted_links = page.links.len() - returned.links.len();
        if omitted_links > 0 {
            returned.warnings.push(format!(
                "Omitted {omitted_links} links from this result (limit: {MAX_LINKS} links of up to {MAX_LINK_BYTES} bytes each)."
            ));
        }
        let mut payload =
            serde_json::to_value(&returned).map_err(|error| PluginError::internal_error(&error))?;
        payload["page_id"] = serde_json::json!(id);
        payload["offset"] = serde_json::json!(slice.offset);
        payload["returned_chars"] = serde_json::json!(slice.returned_chars);
        payload["total_chars"] = serde_json::json!(slice.total_chars);
        payload["next_offset"] = serde_json::json!(slice.next_offset);
        payload["available_markdown_bytes"] = serde_json::json!(page.markdown.len());
        payload["available_link_count"] = serde_json::json!(page.links.len());
        payload["omitted_link_count"] = serde_json::json!(omitted_links);
        payload["output_truncated"] =
            serde_json::json!(offset > 0 || slice.next_offset.is_some() || omitted_links > 0);
        let mut text = format_fetched_page(&returned, None);
        if let Some(focus) = focus {
            let excerpts = focused_page_excerpts(&page.markdown, focus);
            payload["focus_excerpts"] = serde_json::json!(excerpts);
            if !excerpts.is_empty() {
                text.push_str(&format!(
                    "\n\nFocused excerpts from the full snapshot:\n{}",
                    excerpts.join("\n\n")
                ));
            }
        }
        let continuation = slice.next_offset.map_or_else(
            || "End of available extracted text.".into(),
            |next| format!("Continue with web.read page_id={id}, offset={next}."),
        );
        text = format!(
            "Page ID: {id}\nCharacters: {}–{} of {} (Unicode character offsets). {continuation}\nSnapshot: 15-minute TTL, subject to memory eviction. Source truncated: {}.\n\n{text}",
            offset,
            offset + slice.returned_chars,
            slice.total_chars,
            page.truncated
        );
        Ok(ToolInvokeOutput::from_parts(
            format!("web read {}", page.url),
            format!(
                "{} · HTTP {} · {:?}",
                page.title, page.status, page.content_status
            ),
            text,
            Some(payload),
            BTreeMap::new(),
            Vec::new(),
        ))
    }

    pub(super) async fn authorize_page(&self, page: &FetchedPage) -> SdkResult<()> {
        if page.final_url.is_empty() {
            return Err(PluginError::invalid_params(
                "This legacy document has no transport provenance; fetch it again.",
            ));
        }
        for url in [&page.url, &page.final_url] {
            self.state()?
                .host
                .require_network_permission(url.clone())
                .await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::Notify;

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
            .slice_output("page", &page, 0, 4, None)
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
