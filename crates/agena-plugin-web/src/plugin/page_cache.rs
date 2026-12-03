use super::*;
use agena_domain::ContentId;
use moka::{
    future::Cache,
    ops::compute::{CompResult, Op},
    policy::EvictionPolicy,
};

const CACHE_BYTES: u64 = 64 * 1024 * 1024;
const SNAPSHOT_BYTES: u64 = 32 * 1024 * 1024;

pub(super) struct PageCache {
    fetched: Cache<(String, bool), Arc<FetchedPage>>,
    snapshots: Cache<String, Arc<FetchedPage>>,
}

impl PageCache {
    pub(super) fn new(config: &WebFetchCacheConfig) -> Self {
        let min_weight = CACHE_BYTES.div_ceil(config.capacity.max(1)) as u32;
        Self {
            fetched: Cache::builder()
                .time_to_live(Duration::from_secs(config.ttl_secs))
                .max_capacity(CACHE_BYTES)
                .weigher(move |key: &(String, bool), page: &Arc<FetchedPage>| {
                    min_weight.max(page_weight(page).saturating_add(key.0.len() as u32))
                })
                .build(),
            snapshots: Cache::builder()
                .time_to_live(Duration::from_secs(15 * 60))
                .max_capacity(SNAPSHOT_BYTES)
                .eviction_policy(EvictionPolicy::lru())
                .weigher(|_: &String, page: &Arc<FetchedPage>| page_weight(page).max(128 * 1024))
                .build(),
        }
    }

    pub(super) async fn retain(&self, page: Arc<FetchedPage>) -> String {
        let id = ContentId::new().to_string();
        self.snapshots.insert(id.clone(), page).await;
        id
    }

    pub(super) async fn snapshot(&self, id: &str) -> SdkResult<Arc<FetchedPage>> {
        self.snapshots.get(id).await.ok_or_else(|| PluginError::invalid_params(
            "Page snapshot expired or was evicted. Fetch the URL or query the crawl index again.",
        ))
    }

    pub(super) async fn rendered(&self, url: &url::Url) -> Option<Arc<FetchedPage>> {
        self.fetched.get(&(url.to_string(), true)).await
    }

    pub(super) async fn retrieve(
        &self,
        url: &url::Url,
        render: bool,
        cache: bool,
        fetch: impl Future<Output = SdkResult<FetchedPage>> + Send,
    ) -> SdkResult<Arc<FetchedPage>> {
        if !cache {
            return fetch.await.map(Arc::new);
        }
        let key = (url.to_string(), render);
        if let Some(page) = self.fetched.get(&key).await {
            return Ok(page);
        }
        // Only successful complete pages are shared. Each waiting call owns
        // its own failure, partial response, and permission checks.
        let mut uncached = None;
        let result = self
            .fetched
            .entry(key)
            .and_compute_with(|entry| {
                let uncached = &mut uncached;
                Box::pin(async move {
                    if entry.is_some() {
                        return Op::Nop;
                    }
                    match fetch.await {
                        Ok(page) if readable(&page) => Op::Put(Arc::new(page)),
                        outcome => {
                            *uncached = Some(outcome.map(Arc::new));
                            Op::Nop
                        }
                    }
                })
            })
            .await;
        match result {
            CompResult::Inserted(entry) | CompResult::Unchanged(entry) => Ok(entry.into_value()),
            CompResult::StillNone(_) => uncached.expect("uncached fetch outcome"),
            _ => unreachable!("web cache only inserts pages"),
        }
    }
}

fn readable(page: &FetchedPage) -> bool {
    (200..300).contains(&page.status)
        && !page.truncated
        && page.content_status == agena_web::PageContentStatus::Readable
}

fn page_weight(page: &FetchedPage) -> u32 {
    let bytes = page.markdown.capacity()
        + page.title.capacity()
        + page.url.capacity()
        + page.final_url.capacity()
        + page.canonical_url.capacity()
        + page
            .links
            .iter()
            .map(|url| url.capacity() + size_of::<String>())
            .sum::<usize>()
        + page
            .warnings
            .iter()
            .map(|warning| warning.capacity() + size_of::<String>())
            .sum::<usize>()
        + 1024;
    bytes.min(u32::MAX as usize) as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn cache_and_continuation_share_one_page_allocation() {
        let pages = PageCache::new(&WebFetchCacheConfig::default());
        let url = url::Url::parse("https://example.test/").unwrap();
        let page = pages
            .retrieve(&url, true, true, async {
                Ok(agena_web::extract_page_from_body(
                    &url,
                    &url,
                    "text/plain",
                    200,
                    false,
                    true,
                    "sample",
                    None,
                    None,
                ))
            })
            .await
            .unwrap();
        let id = pages.retain(page.clone()).await;
        assert!(Arc::ptr_eq(&page, &pages.rendered(&url).await.unwrap()));
        assert!(Arc::ptr_eq(&page, &pages.snapshot(&id).await.unwrap()));
    }
}
