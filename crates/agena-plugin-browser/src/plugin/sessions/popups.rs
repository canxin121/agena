use super::*;
use agena_plugin_host::sdk::permission_wait;
use serde_json::{Value, json};
use tokio::task::JoinSet;

pub(super) async fn watch(
    state: &Arc<BrowserSessions>,
    root: &BrowserDriver,
    host: Arc<dyn HostClient>,
    fixed_context_id: Option<String>,
) -> SdkResult<()> {
    let mut watcher = root.watch_new_pages().await?;
    let weak_state = Arc::downgrade(state);
    tokio::spawn(async move {
        let mut adoptions = JoinSet::new();
        let mut reap = tokio::time::interval(Duration::from_secs(30));
        loop {
            tokio::select! {
                _ = reap.tick() => {
                    let Some(state) = weak_state.upgrade() else { break };
                    state.reap_contexts(host.clone()).await;
                }
                _ = adoptions.join_next(), if !adoptions.is_empty() => {}
                event = watcher.next() => {
                    let Some((root, event)) = event else { break };
                    let Some(state) = weak_state.upgrade() else { break };
                    let info = &event.params["targetInfo"];
                    let Some(id) = info["targetId"].as_str() else { continue };
                    let Some(session) = event.params["sessionId"].as_str() else { continue };
                    if (fixed_context_id.is_none() && info["browserContextId"].is_null())
                        || event.params["waitingForDebugger"] != true
                    {
                        continue;
                    }
                    let opener = if info["openerId"].is_null() {
                        if root.try_claim_blank_target(id) {
                            if let Err(error) = root.resume_new_page(session).await {
                                log_secondary_plugin_failure("initialize browser target", &error);
                                let _ = close_unmanaged(&root, id).await;
                            }
                            continue;
                        }
                        // Modern Chrome implicitly adds `rel="noopener"` to `<a target="_blank">`,
                        // which may report `openerId: null` even though an existing page in the
                        // same context announced `Page.windowOpen` or matched `openerFrameId`.
                        if let Some(opener) =
                            find_opener_without_id(&state, info, fixed_context_id.as_deref()).await
                        {
                            opener
                        } else if root.claim_blank_target(id).await {
                            if let Err(error) = root.resume_new_page(session).await {
                                log_secondary_plugin_failure("initialize browser target", &error);
                                let _ = close_unmanaged(&root, id).await;
                            }
                            continue;
                        } else {
                            if let Err(error) = close_unmanaged(&root, id).await {
                                log_secondary_plugin_failure("close unmanaged browser target", &error);
                            }
                            continue;
                        }
                    } else {
                        let Some(opener) = find_opener(&state, info, fixed_context_id.as_deref()).await
                        else {
                            if let Err(error) = close_unmanaged(&root, id).await {
                                log_secondary_plugin_failure("close unmanaged browser target", &error);
                            }
                            continue;
                        };
                        opener
                    };
                    let opening = OpeningTarget { root: root.clone(), target: Some(id.to_owned()) };
                    if adoptions.len() >= 16 {
                        drop(opening);
                        continue;
                    }
                    if opener.preview.is_some() || opener.context.is_retiring() {
                        continue;
                    }
                    let Ok(popup_guard) = opener.context.popup_gate.clone().try_read_owned() else { continue };
                    // Chrome reports the target and windowOpen on separate sockets.
                    // Associate the target with the announcement before starting setup.
                    let Some(authority) = popup_authority(&opener.driver).await else { continue };
                    let session = session.to_owned();
                    let host = host.clone();
                    adoptions.spawn(async move {
                        let _guard = popup_guard;
                        if let Err(error) = adopt(state, opening, &session, opener, authority, host).await {
                            log_secondary_plugin_failure("adopt browser popup", &error);
                        }
                    });
                }
            }
        }
        if let Some(state) = weak_state.upgrade() {
            if let Some(ctx_id) = fixed_context_id.as_deref() {
                state.clear_closed_persistent_context(ctx_id).await;
            } else {
                let mut root = state.root.lock().await;
                if root.as_ref().is_some_and(|root| root.driver.is_closed()) {
                    root.take();
                }
            }
        }
    });
    Ok(())
}

async fn popup_authority(driver: &BrowserDriver) -> Option<crate::driver::PopupScope> {
    tokio::time::timeout(Duration::from_millis(1500), async {
        while !driver.has_popup_announcement() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        driver.popup_scope()
    })
    .await
    .ok()
    .flatten()
}

async fn close_unmanaged(root: &BrowserDriver, id: &str) -> SdkResult<()> {
    root.close_target(id).await
}

async fn adopt(
    state: Arc<BrowserSessions>,
    mut opening: OpeningTarget,
    paused_session: &str,
    opener: Arc<BrowserPage>,
    authority: crate::driver::PopupScope,
    host: Arc<dyn HostClient>,
) -> SdkResult<()> {
    let id = opening.target.as_deref().expect("paused target").to_owned();
    let (sender, events) = mpsc::channel(512);
    let driver = permission_wait::timeout(
        Duration::from_secs(5),
        opener.context.root.connect_page_with_popup(
            &opener.context.endpoint,
            &id,
            opener.context.cdp_context_id(),
            PageEvents::Activity {
                sender,
                capture_console: opener.capture_console,
                allow_popups: true,
                context_failure: state.page_context_failure(&opener.context, host.clone()),
            },
            Some(&authority),
        ),
    )
    .await
    .map_err(|_| {
        PluginError::from_kind(PluginErrorKind::Timeout, "Browser popup setup timed out")
    })??;
    if !authority.is_active() {
        return Ok(());
    }
    let url = agena_plugin_host::sdk::host_api::run_in_isolated_host_callback_context(
        authority.callback_context(),
        async {
            permission_wait::timeout(Duration::from_secs(6), async {
                tokio::try_join!(
                    opening.root.resume_new_page(paused_session),
                    driver.enable_popup_page()
                )?;
                initial_url(&driver, authority.is_human()).await
            })
            .await
            .map_err(|_| {
                PluginError::from_kind(
                    PluginErrorKind::Timeout,
                    "Browser popup did not become ready",
                )
            })?
        },
    )
    .await?;
    if !authority.is_active() || driver.is_closed() {
        return Ok(());
    }
    let title = url::Url::parse(&url)
        .ok()
        .filter(|url| url.has_host())
        .map_or_else(
            || "Browser popup".to_owned(),
            |url| format!("Browser · {}", browser_title_target(&url)),
        );
    let public_url = if authority.is_human() || opener.driver.is_private() {
        String::new()
    } else {
        url.clone()
    };
    let title = if authority.is_human() {
        "Browser tab".into()
    } else {
        title
    };
    let page = Arc::new(BrowserPage {
        id: id.clone(),
        owner: opener.owner.clone(),
        last_actor: Mutex::new(opener.last_actor.lock().await.clone()),
        opener_id: Some(opener.id.clone()),
        context: opener.context.clone(),
        driver,
        capture_console: opener.capture_console,
        preview: None,
        uploads: Mutex::default(),
        gate: Arc::new(Mutex::new(())),
        control: opener.control.clone(),
        publish_gate: Mutex::default(),
        activity: Mutex::new(PageActivity {
            started_at_ms: chrono::Utc::now().timestamp_millis(),
            title,
            url: public_url,
            status: None,
        }),
        keep_alive: std::sync::Mutex::new(None),
    });
    if opener.driver.is_private() {
        page.driver.make_private()?;
    }
    if authority.callback_context().session_id != opener.owner.session_id {
        page.driver.stop_retaining_diagnostics()?;
    }
    page.verify_url(&url).await?;
    {
        let mut pages = state.pages.lock().await;
        if !pages.contains_key(&opener.id) || !authority.is_active() || opener.context.is_retiring()
        {
            return Ok(());
        }
        pages.insert(id.clone(), page.clone());
    }
    opening.target = None;
    state.observe(&page, events, host.clone());
    state.notify_tab_opened(id.clone(), opener.id.clone(), opener.context.id.clone());
    authority.opened(id);
    page.publish(BackgroundActivityStatus::Running, None, host.as_ref())
        .await;
    Ok(())
}

async fn find_opener(
    state: &BrowserSessions,
    info: &Value,
    fixed_context_id: Option<&str>,
) -> Option<Arc<BrowserPage>> {
    let context = fixed_context_id.or_else(|| info["browserContextId"].as_str())?;
    let opener_id = info["openerId"].as_str()?;
    let pages = {
        let pages = state.pages.lock().await;
        if let Some(page) = pages
            .get(opener_id)
            .filter(|page| page.context.id == context)
        {
            return Some(page.clone());
        }
        pages
            .values()
            .filter(|page| page.context.id == context)
            .cloned()
            .collect::<Vec<_>>()
    };
    let frame = info["openerFrameId"].as_str()?;
    for page in pages {
        if page
            .driver
            .child_frame_ids()
            .await
            .is_ok_and(|ids| ids.iter().any(|id| id == frame))
        {
            return Some(page);
        }
    }
    None
}

async fn find_opener_without_id(
    state: &BrowserSessions,
    info: &Value,
    fixed_context_id: Option<&str>,
) -> Option<Arc<BrowserPage>> {
    let context = fixed_context_id.or_else(|| info["browserContextId"].as_str())?;
    let pages = {
        let pages = state.pages.lock().await;
        pages
            .values()
            .filter(|page| page.context.id == context)
            .cloned()
            .collect::<Vec<_>>()
    };
    if pages.is_empty() {
        return None;
    }
    if let Some(frame) = info["openerFrameId"].as_str() {
        for page in &pages {
            if page.id == frame
                || page
                    .driver
                    .child_frame_ids()
                    .await
                    .is_ok_and(|ids| ids.iter().any(|id| id == frame))
            {
                return Some(page.clone());
            }
        }
    }
    // Wait briefly for `Page.windowOpen` to arrive on the opener's CDP socket.
    let deadline = tokio::time::Instant::now() + Duration::from_millis(250);
    loop {
        if let Some(page) = pages.iter().find(|page| page.driver.has_popup_announcement()) {
            return Some(page.clone());
        }
        if tokio::time::Instant::now() >= deadline {
            return None;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
}

async fn initial_url(driver: &BrowserDriver, is_human: bool) -> SdkResult<String> {
    let started = tokio::time::Instant::now();
    let mut last_url = String::new();
    let result = permission_wait::timeout(Duration::from_secs(4), async {
        loop {
            let tree = driver.command("Page.getFrameTree", json!({})).await?;
            if let Some(url) = tree.pointer("/frameTree/frame/url").and_then(Value::as_str) {
                if !url.is_empty() {
                    last_url = url.to_owned();
                }
                if url.starts_with("http://") || url.starts_with("https://") {
                    if is_human {
                        return Ok(url.to_owned());
                    }
                    let ready = driver.evaluate("document.readyState").await?;
                    if matches!(ready.as_str(), Some("interactive" | "complete")) {
                        return Ok(url.to_owned());
                    }
                }
                if url == "about:blank"
                    && started.elapsed() >= Duration::from_millis(250)
                    && !driver.saw_document_request()?
                {
                    return Ok(url.to_owned());
                }
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    })
    .await;
    match result {
        Ok(inner) => inner,
        Err(_) if is_human => Ok(if last_url.is_empty() {
            "about:blank".to_owned()
        } else {
            last_url
        }),
        Err(_) => Err(PluginError::from_kind(
            PluginErrorKind::Timeout,
            "The popup document did not commit",
        )),
    }
}
