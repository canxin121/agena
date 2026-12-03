use super::*;
use tokio::io::AsyncReadExt;

pub(super) struct PluginPageFetcher<'a> {
    pub(super) plugin: &'a WebPlugin,
    pub(super) render_js: Option<bool>,
}

impl CrawlPageFetcher for PluginPageFetcher<'_> {
    fn authorize_cached<'a>(
        &'a self,
        requested_url: &'a url::Url,
        document: &'a agena_web::StoredDocument,
    ) -> Pin<Box<dyn Future<Output = Result<(), agena_web::CrawlError>> + Send + 'a>> {
        Box::pin(async move {
            let state = self.plugin.state().map_err(plugin_error_to_crawl)?;
            // Legacy documents have no final URL; do not infer it from an HTML
            // canonical hint, which need not be the transport destination.
            if document.final_url.is_empty() {
                return Err(agena_web::CrawlError::InvalidInput(
                    "cached document predates transport URL tracking; crawl with use_cache=false"
                        .into(),
                ));
            }
            let mut checked = BTreeSet::new();
            for url in [requested_url.as_str(), &document.url, &document.final_url] {
                if checked.insert(url) {
                    state
                        .host
                        .require_network_permission(url.to_owned())
                        .await
                        .map_err(plugin_error_to_crawl)?;
                }
            }
            Ok(())
        })
    }

    fn fetch_page<'a>(
        &'a self,
        url: &'a url::Url,
        use_cache: bool,
        _render_js: bool,
    ) -> Pin<Box<dyn Future<Output = Result<FetchedPage, agena_web::CrawlError>> + Send + 'a>> {
        Box::pin(async move {
            self.plugin
                .fetch_selected(url, use_cache, self.render_js, None)
                .await
                .map(Arc::unwrap_or_clone)
                .map_err(plugin_error_to_crawl)
        })
    }
}

pub(super) fn format_crawl_run(output: &CrawlRunReport) -> String {
    let mut lines = vec![format!(
        "Crawled from {} via {} (rendered: {}). New pages indexed: {}. Cached pages reused: {}. Exact duplicates skipped: {}. Near duplicates skipped: {}. Old pages pruned: {} ({} bytes). Failures: {}. Total cached documents: {}.",
        output.start_url,
        output.engine,
        if output.rendered { "yes" } else { "no" },
        output.stored_count,
        output.cached_count,
        output.duplicate_count,
        output.near_duplicate_count,
        output.pruned_document_count,
        output.pruned_document_bytes,
        output.failure_count,
        output.total_documents
    )];
    lines.push(format!(
        "Fetch attempts: {}. Discovered URLs: {}. Partial/truncated: {}.",
        output.attempted_count, output.discovered_count, output.truncated
    ));
    for document in &output.documents {
        lines.push(format!(
            "- {} [{} chunk(s), depth {}] {}",
            document.title, document.chunk_count, document.depth, document.url
        ));
    }
    lines.push(format!(
        "Concurrency: {}. Search these documents with web.query, then continue with web.read.",
        output.concurrency
    ));
    for error in &output.page_errors {
        lines.push(format!(
            "- Failed {}: {} (HTTP {:?}, content {:?})",
            error.url, error.reason, error.status, error.content_status
        ));
    }
    if !output.failures.is_empty() {
        lines.push("Failures:".to_string());
        lines.extend(
            output
                .failures
                .iter()
                .take(5)
                .map(|failure| format!("- {}", failure.user.fallback)),
        );
    }
    lines.join("\n")
}

#[derive(Serialize, Deserialize)]
struct ChunkOffsets {
    markdown_hash: String,
    chunk_hashes: Vec<String>,
    offsets: Vec<Option<usize>>,
}

fn chunk_offsets(markdown: &str, chunks: &[String]) -> Vec<Option<usize>> {
    let mut rest = markdown;
    let mut offset = 0;
    chunks
        .iter()
        .map(|chunk| {
            // Stored chunks preserve document order. Advance after each match so
            // repeated text continues at its own occurrence in the original page.
            let (start, _) = rest.match_indices(chunk).next()?;
            offset += rest[..start].chars().count();
            let start_offset = offset;
            offset += chunk.chars().count();
            rest = &rest[start + chunk.len()..];
            Some(start_offset)
        })
        .collect()
}

async fn read_offset_record(path: &Path) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    tokio::fs::File::open(path)
        .await?
        .take(1024 * 1024 + 1)
        .read_to_end(&mut bytes)
        .await?;
    Ok(bytes)
}

async fn stored_offsets(
    store: &CrawlStore,
    document: &agena_web::StoredDocument,
) -> Vec<Option<usize>> {
    let id = &document.id;
    let path = (id.len() == 64 && id.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .then(|| store.dir().join("chunk-offsets").join(format!("{id}.json")));
    if let Some(path) = &path
        && let Ok(metadata) = tokio::fs::symlink_metadata(path).await
        && metadata.is_file()
        && metadata.len() <= 1024 * 1024
        && let Ok(bytes) = read_offset_record(path).await
        && bytes.len() <= 1024 * 1024
        && let Ok(record) = serde_json::from_slice::<ChunkOffsets>(&bytes)
        && record.markdown_hash == document.markdown_hash
        && record.chunk_hashes == document.chunk_hashes
        && record.offsets.len() == document.chunks.len()
    {
        return record.offsets;
    }
    let offsets = chunk_offsets(&document.markdown, &document.chunks);
    if let Some(path) = path
        && let Ok(bytes) = serde_json::to_vec(&ChunkOffsets {
            markdown_hash: document.markdown_hash.clone(),
            chunk_hashes: document.chunk_hashes.clone(),
            offsets: offsets.clone(),
        })
        && bytes.len() <= 1024 * 1024
        && let Err(error) = agena_plugin_support::artifact_file::persist_replace_or_create(
            path,
            bytes,
            "web crawl chunk offsets",
        )
        .await
    {
        tracing::debug!(diagnostic = %error.diagnostic_message(), "could not retain web crawl chunk offsets");
    }
    offsets
}

pub(super) async fn prune_offsets(store: &CrawlStore) {
    let Ok(mut entries) = tokio::fs::read_dir(store.dir().join("chunk-offsets")).await else {
        return;
    };
    let documents = store.dir().join("documents");
    while let Ok(Some(entry)) = entries.next_entry().await {
        let name = entry.file_name();
        if name
            .to_str()
            .and_then(|name| name.strip_suffix(".json"))
            .is_some_and(|id| id.len() == 64 && id.bytes().all(|byte| byte.is_ascii_hexdigit()))
            && matches!(
                tokio::fs::try_exists(documents.join(&name)).await,
                Ok(false)
            )
        {
            let _ = tokio::fs::remove_file(entry.path()).await;
        }
    }
}

impl WebPlugin {
    pub(super) async fn query_crawl(
        &self,
        context: &ToolInvokeContext<'_>,
        input: &QueryCrawlInput,
    ) -> SdkResult<ToolInvokeOutput> {
        use std::fmt::Write as _;

        if input.query.trim().is_empty() || input.query.chars().count() > 4096 {
            return Err(PluginError::invalid_params(
                "query must contain 1–4096 characters",
            ));
        }
        let limit = content::bounded(input.max_results, 5, 20, "max_results")?;
        let store = self.store(context)?;
        let hits = store
            .search_async(input.query.clone(), limit)
            .await
            .map_err(crawl_error_to_plugin)?;
        let mut snapshots = BTreeMap::new();
        let mut results = Vec::new();
        let mut omitted_count = 0;
        let mut text = String::new();
        for (hit, document) in hits {
            let state = self.state()?;
            let snapshot = match snapshots.entry(document.id.clone()) {
                std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
                std::collections::btree_map::Entry::Vacant(entry) => {
                    let snapshot = if !document.truncated
                        && (200..300).contains(&document.status)
                        && document.content_status == agena_web::PageContentStatus::Readable
                    {
                        if self
                            .authorize_urls(&document.url, &document.final_url)
                            .await
                            .is_ok()
                        {
                            let offsets = stored_offsets(&store, &document).await;
                            let fetched_at = document.fetched_at;
                            let page = Arc::new(document.into_fetched_page());
                            Some((state.pages.retain(page).await, fetched_at, offsets))
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                    entry.insert(snapshot)
                }
            };
            let Some((page_id, fetched_at, offsets)) = snapshot else {
                omitted_count += 1;
                continue;
            };
            let Some(read_offset) = offsets.get(hit.chunk_index as usize).copied().flatten() else {
                omitted_count += 1;
                continue;
            };
            let title = if hit.title.is_empty() || hit.title == hit.url {
                "Crawled page"
            } else {
                &hit.title
            };
            let _ = writeln!(
                text,
                "{}. {title}\n   {}\n   {}\n   Stored {} · web.read page_id={page_id}, offset={read_offset}\n",
                results.len() + 1,
                hit.url,
                hit.preview,
                fetched_at.format("%Y-%m-%d")
            );
            results.push(serde_json::json!({"hit":hit,"fetched_at":fetched_at,"page_id":page_id,"read_offset":read_offset}));
        }
        if results.is_empty() {
            text.push_str("No readable crawl hits.");
        }
        if omitted_count != 0 {
            let _ = write!(text, "\n{omitted_count} unavailable hits omitted.");
        }
        let summary = format!("{} local hits", results.len());
        let payload = serde_json::json!({"results":results,"omitted_count":omitted_count,"source":"local_crawl_index"});
        Ok(ToolInvokeOutput::from_parts(
            "Search crawled pages",
            summary,
            text.trim_end(),
            Some(payload),
            BTreeMap::new(),
            Vec::new(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_chunks_retain_distinct_unicode_offsets() {
        let markdown = " 界 title\n\n same\n\n🪴 other\n\n same\n";
        let chunks = ["界 title", "same", "🪴 other", "same"].map(str::to_owned);
        let offsets = chunk_offsets(markdown, &chunks);
        assert_eq!(offsets, [Some(1), Some(11), Some(17), Some(27)]);
        let last = agena_web::page_slice(markdown, offsets[3].unwrap(), 4).unwrap();
        assert_eq!(last.markdown, "same");
    }
}
