//! The operator and the agent take turns owning a conversation's browser.

mod stream;
mod viewport;
pub(super) use viewport::RecentFrame;

use std::{collections::BTreeSet, sync::Arc};

use agena_plugin_host::sdk::{host_api::AskUserRequest, permission_wait};
use agena_plugin_sdk::browser::{
    BrowserContextSummary, BrowserContextTab, BrowserControlCommand, BrowserControlResult,
    BrowserHelpRequest, BrowserNetworkAuthority, BrowserTab,
};
use tokio::sync::{OwnedRwLockReadGuard, OwnedRwLockWriteGuard, RwLock};
use tokio::time::Instant;
use tokio_util::sync::{CancellationToken, DropGuard};
use uuid::Uuid;

use super::*;

const CONTROL_TIME: Duration = Duration::from_secs(600);
pub(crate) const TAKEOVER_INPUT_KIND: &str = "browser_takeover";
const RESUME_ANSWER: &str = "Resume browser task";

pub(super) type Control = RwLock<ControlState>;
pub(super) type AgentAccess = OwnedRwLockReadGuard<ControlState>;

#[derive(Default)]
pub(super) struct ControlState {
    pub(super) controller: tokio::sync::OnceCell<Arc<dyn BrowserController>>,
    human: Option<HumanControl>,
    help: Option<HelpRequest>,
    operator_network: Option<Arc<dyn BrowserNetworkAuthority>>,
}

struct HumanControl {
    id: Uuid,
    expires: Instant,
    context: Arc<BrowserContext>,
    authorizations: Vec<BrowserAuthorization>,
    exclusive: OwnedRwLockWriteGuard<()>,
    _chrome: ChromeLease,
    _deadline: DropGuard,
}

struct HelpRequest {
    id: Uuid,
    page_id: String,
    reason: String,
    returned_page: Option<String>,
}

impl ControlState {
    fn shows_page(&self, session_id: i64, page: &BrowserPage) -> bool {
        if page.context.is_retiring() {
            return false;
        }
        if let Some(human) = &self.human {
            return Arc::ptr_eq(&human.context, &page.context);
        }
        if session_id == 0 {
            return true;
        }
        page.owner.session_id == Some(session_id)
            || self.help.as_ref().is_some_and(|help| {
                help.page_id == page.id || help.returned_page.as_ref() == Some(&page.id)
            })
    }

    pub(super) fn waiting_status(&self) -> Option<&'static str> {
        if self.human.is_some() {
            Some(
                "The user is controlling this browser in Agena Web. Wait for them to return control.",
            )
        } else if let Some(help) = &self.help {
            Some(if help.returned_page.is_some() {
                "The user returned the browser. The task is waiting for their resume command."
            } else {
                "The browser is waiting for the user to take control in Agena Web."
            })
        } else {
            None
        }
    }

    fn check_id(&self, id: &str, check_expiry: bool) -> SdkResult<&HumanControl> {
        let id = Uuid::parse_str(id).ok();
        self.human
            .as_ref()
            .filter(|control| {
                Some(control.id) == id
                    && !control.context.is_retiring()
                    && (!check_expiry || Instant::now() < control.expires)
            })
            .ok_or_else(control_denied)
    }
}

pub(super) async fn agent_access(control: Arc<Control>) -> SdkResult<AgentAccess> {
    let guard = control.read_owned().await;
    if let Some(message) = guard.waiting_status() {
        return Err(PluginError::from_kind(
            PluginErrorKind::PolicyDenied,
            message,
        ));
    }
    Ok(guard)
}

pub(super) fn closed() -> PluginError {
    PluginError::from_kind(
        PluginErrorKind::Disconnected,
        "This browser page is no longer open",
    )
}

fn control_denied() -> PluginError {
    PluginError::from_kind(
        PluginErrorKind::PolicyDenied,
        "Browser control belongs to a different view or has expired",
    )
}

impl BrowserSessions {
    pub(super) fn control(&self, session_id: i64) -> Arc<Control> {
        let mut controls = self
            .controls
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some(control) = controls.get(&session_id).and_then(std::sync::Weak::upgrade) {
            return control;
        }
        controls.retain(|_, control| control.strong_count() != 0);
        let control = Arc::new(Control::default());
        controls.insert(session_id, Arc::downgrade(&control));
        control
    }

    async fn operator_pages(
        &self,
        session_id: i64,
        control: &ControlState,
    ) -> Vec<Arc<BrowserPage>> {
        self.pages
            .lock()
            .await
            .values()
            .filter(|page| control.shows_page(session_id, page) && !page.driver.is_closed())
            .cloned()
            .collect()
    }

    async fn operator_page(
        &self,
        session_id: i64,
        page_id: &str,
        control: &ControlState,
    ) -> SdkResult<Arc<BrowserPage>> {
        self.pages
            .lock()
            .await
            .get(page_id)
            .filter(|page| control.shows_page(session_id, page) && !page.driver.is_closed())
            .cloned()
            .ok_or_else(closed)
    }

    pub(super) async fn operator_command(
        self: &Arc<Self>,
        session_id: i64,
        command: BrowserControlCommand,
        network: Option<Arc<dyn BrowserNetworkAuthority>>,
        host: Arc<dyn HostClient>,
        fake_ip_ranges: &[String],
    ) -> SdkResult<BrowserControlResult> {
        let control = self.control(session_id);
        match command {
            BrowserControlCommand::List => {
                let control = control.read().await;
                let mut tabs = Vec::new();
                for page in self.operator_pages(session_id, &control).await {
                    let title = if control.human.is_some() {
                        format!("Tab {}", tabs.len() + 1)
                    } else {
                        let Ok(_context) = page.context.access() else {
                            continue;
                        };
                        page.activity.lock().await.title.clone()
                    };
                    tabs.push(BrowserTab {
                        page_id: page.id.clone(),
                        opener_page_id: page.opener_id.clone(),
                        title,
                    });
                }
                Ok(BrowserControlResult::State {
                    tabs,
                    human_control: control.human.is_some(),
                    help: control.help.as_ref().map(|help| BrowserHelpRequest {
                        page_id: help.page_id.clone(),
                        reason: help.reason.clone(),
                        ready_to_resume: control.human.is_none() && help.returned_page.is_some(),
                    }),
                })
            }
            BrowserControlCommand::ListAll => {
                if session_id != 0 {
                    return Err(control_denied());
                }
                let control = control.read().await;
                let browser_running = self.any_browser_running().await;
                let live_contexts = self.live_contexts().await;
                let live_pages: Vec<Arc<BrowserPage>> = self
                    .pages
                    .lock()
                    .await
                    .values()
                    .filter(|page| !page.driver.is_closed() && !page.context.is_retiring())
                    .cloned()
                    .collect();
                let active_controls: Vec<Arc<Control>> = self
                    .controls
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .values()
                    .filter_map(std::sync::Weak::upgrade)
                    .collect();
                let mut help_by_page = BTreeMap::<String, BrowserHelpRequest>::new();
                for ctrl in active_controls {
                    if let Ok(guard) = ctrl.try_read()
                        && let Some(help) = &guard.help
                    {
                        help_by_page.insert(
                            help.page_id.clone(),
                            BrowserHelpRequest {
                                page_id: help.page_id.clone(),
                                reason: help.reason.clone(),
                                ready_to_resume: guard.human.is_none()
                                    && help.returned_page.is_some(),
                            },
                        );
                    }
                }
                let mut seen_ids = std::collections::BTreeSet::new();
                let mut contexts = Vec::with_capacity(live_contexts.len());
                for ctx in live_contexts {
                    seen_ids.insert(ctx.id.clone());
                    let ctx_human_control = ctx.is_exclusive_locked()
                        || control
                            .human
                            .as_ref()
                            .is_some_and(|human| Arc::ptr_eq(&human.context, &ctx));
                    let mut tabs = Vec::new();
                    for page in live_pages
                        .iter()
                        .filter(|page| Arc::ptr_eq(&page.context, &ctx))
                    {
                        let (title, url) = if ctx_human_control {
                            (format!("Tab {}", tabs.len() + 1), String::new())
                        } else {
                            let activity = page.activity.lock().await;
                            (activity.title.clone(), activity.url.clone())
                        };
                        tabs.push(BrowserContextTab {
                            page_id: page.id.clone(),
                            opener_page_id: page.opener_id.clone(),
                            title,
                            url,
                            owner_session_id: page.owner.session_id,
                            keep_alive: page.is_keep_alive(),
                            help: help_by_page.get(&page.id).cloned(),
                        });
                    }
                    let ctx_name = ctx.name();
                    contexts.push(BrowserContextSummary {
                        context_id: ctx.id.clone(),
                        default: ctx_name.is_none(),
                        name: ctx_name,
                        scope: ctx.owner.scope_str().to_owned(),
                        persistent: ctx.is_persistent(),
                        running: true,
                        keep_alive: ctx.is_keep_alive(),
                        human_control: ctx_human_control,
                        owner_session_id: ctx.owner.owner_session_id(),
                        tabs,
                    });
                }
                for record in self.persisted_records() {
                    if seen_ids.contains(&record.id) {
                        continue;
                    }
                    let owner = record.owner.to_context_owner();
                    contexts.push(BrowserContextSummary {
                        context_id: record.id,
                        name: Some(record.name),
                        scope: owner.scope_str().to_owned(),
                        default: false,
                        persistent: true,
                        running: false,
                        keep_alive: record.keep_alive,
                        human_control: false,
                        owner_session_id: owner.owner_session_id(),
                        tabs: Vec::new(),
                    });
                }
                Ok(BrowserControlResult::Overview {
                    browser_running,
                    contexts,
                    human_control: control.human.is_some(),
                })
            }
            BrowserControlCommand::Frame {
                page_id,
                control_id,
                thumbnail,
            } => {
                let control = control.read().await;
                let expires = if control.human.is_some() || control_id.is_some() {
                    Some(
                        control
                            .check_id(control_id.as_deref().unwrap_or_default(), true)?
                            .expires,
                    )
                } else {
                    None
                };
                let page = self.operator_page(session_id, &page_id, &control).await?;
                let _lease = page.context.lease()?;
                let _context = control
                    .human
                    .is_none()
                    .then(|| page.context.access())
                    .transpose()?;
                let frame_network = control.operator_network.as_ref().or(network.as_ref());
                before_expiry(expires, async {
                    let before = operator_document(&page, frame_network, fake_ip_ranges).await?;
                    let result = viewport::frame(&page, thumbnail, &self.recent_frame).await?;
                    if let Some(before) = before {
                        let after = operator_document(&page, frame_network, fake_ip_ranges).await?;
                        if after.as_ref() != Some(&before) {
                            return Err(document_changed());
                        }
                    }
                    Ok(result)
                })
                .await
            }
            BrowserControlCommand::TakeControl { page_id } => {
                let network = network.ok_or_else(control_denied)?;
                let (id, expires, ended, retired) = self
                    .take_control(
                        session_id,
                        &page_id,
                        &control,
                        network,
                        fake_ip_ranges,
                        host.as_ref(),
                    )
                    .await?;
                let state = Arc::downgrade(self);
                tokio::spawn(async move {
                    tokio::select! {
                        _ = ended.cancelled() => return,
                        _ = retired.cancelled() => {},
                        _ = tokio::time::sleep_until(expires) => {},
                    }
                    if let Some(state) = state.upgrade() {
                        let mut guard = control.write().await;
                        if guard.human.as_ref().is_some_and(|human| human.id == id) {
                            if retired.is_cancelled() {
                                guard.human.take();
                                guard.operator_network.take();
                                *state.recent_frame.lock().await = None;
                            } else {
                                drop(state.discard(&mut guard, host));
                            }
                        }
                    }
                });
                Ok(BrowserControlResult::Control {
                    control_id: id.to_string(),
                })
            }
            BrowserControlCommand::Input {
                page_id,
                control_id,
                events,
            } => {
                let control = control.read().await;
                let expires = control.check_id(&control_id, true)?.expires;
                before_expiry(Some(expires), async {
                    let page = self.operator_page(session_id, &page_id, &control).await?;
                    let _gate = self.lock_page(&page).await?;
                    let _ =
                        operator_document(&page, control.operator_network.as_ref(), fake_ip_ranges)
                            .await?;
                    page.verify_preview_lease().await?;
                    viewport::input(&page, events, expires).await?;
                    Ok(BrowserControlResult::Done)
                })
                .await
            }
            BrowserControlCommand::ReturnControl {
                control_id,
                page_id,
            } => {
                let mut control = control.write().await;
                let human = control.check_id(&control_id, true)?;
                let expires = human.expires;
                let context = human.context.clone();
                let inspection = async {
                    // An adoption holds this gate until it has registered its tab
                    // or arranged to close it. While held exclusively, no new
                    // popup can join the set being checked for handback.
                    let popups = context.popup_gate.clone().write_owned().await;
                    let pages = self.operator_pages(session_id, &control).await;
                    let returned = select_returned_page(
                        page_id.as_deref(),
                        control.help.as_ref().map(|help| help.page_id.as_str()),
                        pages.iter().map(|page| page.id.as_str()),
                    )?
                    .to_owned();
                    let mut restored = Vec::with_capacity(pages.len());
                    for page in &pages {
                        verify_live_tab(page).await?;
                        if let Ok(main_doc) = page.driver.document(None).await {
                            restored.push((page.clone(), main_doc.url));
                        }
                    }
                    Ok((returned, popups, restored))
                };
                let (returned_page, _popups, restored_pages) = before_expiry(Some(expires), async {
                    tokio::time::timeout(Duration::from_secs(8), inspection).await.map_err(|_| {
                        PluginError::timeout_with_public_detail(
                            "browser handback timed out during live frame verification",
                            "Chrome did not finish checking the pages. Try again or discard the pages.",
                        )
                    })?
                }).await?;
                control.check_id(&control_id, true)?;
                for (page, main_url) in restored_pages {
                    let mut meta = page.activity.lock().await;
                    meta.url = main_url.clone();
                    meta.title = url::Url::parse(&main_url)
                        .ok()
                        .filter(|parsed| matches!(parsed.scheme(), "http" | "https"))
                        .map(|parsed| format!("Browser · {}", browser_title_target(&parsed)))
                        .unwrap_or_else(|| {
                            if main_url == "about:blank" || main_url.is_empty() {
                                "Browser · New Tab".to_owned()
                            } else {
                                "Browser tab".to_owned()
                            }
                        });
                }
                control.human.take();
                *self.recent_frame.lock().await = None;
                if let Some(help) = &mut control.help {
                    help.returned_page = Some(returned_page);
                }
                Ok(BrowserControlResult::Done)
            }
            BrowserControlCommand::Close { control_id } => {
                let mut control = control.write_owned().await;
                control.check_id(&control_id, false)?;
                let cleanup = self.discard(&mut control, host);
                drop(control);
                if let Some(cleanup) = cleanup {
                    cleanup
                        .await
                        .map_err(|error| PluginError::internal_error(&error))??;
                }
                Ok(BrowserControlResult::Done)
            }
            BrowserControlCommand::CreateContext {
                name,
                persistent,
                keep_alive,
            } => {
                if session_id != 0 {
                    return Err(control_denied());
                }
                let trimmed = name.trim();
                if trimmed.is_empty() || trimmed.chars().count() > 128 {
                    return Err(PluginError::invalid_params(
                        "Context name must be between 1 and 128 characters.",
                    ));
                }
                if !persistent {
                    return Err(PluginError::invalid_params(
                        "Only persistent contexts can be created from the global browser view.",
                    ));
                }
                self.create_persisted_context(
                    &ContextOwner::Global,
                    trimmed.to_owned(),
                    keep_alive,
                )?;
                Ok(BrowserControlResult::Done)
            }
            BrowserControlCommand::RenameContext { context_id, name } => {
                if session_id != 0 {
                    return Err(control_denied());
                }
                self.rename_context_by_id(&context_id, name).await?;
                Ok(BrowserControlResult::Done)
            }
            BrowserControlCommand::CloseContext { context_id } => {
                if session_id != 0 {
                    return Err(control_denied());
                }
                self.delete_context_by_id(&context_id, host, "Browser context closed.")
                    .await?;
                Ok(BrowserControlResult::Done)
            }
            BrowserControlCommand::OpenTab { context_id, url } => {
                if session_id != 0 {
                    return Err(control_denied());
                }
                let network = network.ok_or_else(control_denied)?;
                let browser_context =
                    if let Ok(live) = self.live_context(&context_id).await {
                        live
                    } else if let Some(record) = self.persisted_record(&context_id) {
                        let sandbox_network =
                            if matches!(record.owner.to_context_owner(), ContextOwner::Global)
                                && let Some(override_policy) = self.global_network_override()
                            {
                                Some(agena_process::sandbox::SandboxNetwork::Native {
                                    policy: override_policy.resolved(),
                                })
                            } else {
                                network.sandbox_network_policy().await.ok().flatten().map(
                                    |policy| agena_process::sandbox::SandboxNetwork::Native {
                                        policy,
                                    },
                                )
                            };
                        self.ensure_persistent_context_live(&record, host.clone(), sandbox_network)
                            .await?
                    } else {
                        return Err(PluginError::invalid_params(
                            "Browser context was not found.",
                        ));
                    };
                let _lease = browser_context.lease()?;
                let controlled_here = {
                    let control_guard = control.read().await;
                    control_guard
                        .human
                        .as_ref()
                        .is_some_and(|human| Arc::ptr_eq(&human.context, &browser_context))
                };
                let _context_guard = (!controlled_here)
                    .then(|| browser_context.access())
                    .transpose()?;
                let normalized_url = match url.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    Some(raw) => Some(normalize_operator_url(raw)?),
                    None => None,
                };
                let mut opening =
                    OpeningTarget::create(&browser_context.root, browser_context.cdp_context_id())
                        .await?;
                let id = opening.target.clone().expect("newly opened target");
                let (events, event_rx) = mpsc::channel(512);
                let driver = browser_context
                    .root
                    .connect_page(
                        &browser_context.endpoint,
                        &id,
                        browser_context.cdp_context_id(),
                        PageEvents::Activity {
                            sender: events,
                            capture_console: false,
                            allow_popups: true,
                            context_failure: self
                                .page_context_failure(&browser_context, host.clone()),
                        },
                    )
                    .await?;
                let initial_url = normalized_url
                    .as_ref()
                    .map(|u| u.to_string())
                    .unwrap_or_else(|| "about:blank".to_owned());
                let initial_title = normalized_url
                    .as_ref()
                    .map(|u| format!("Browser · {}", browser_title_target(u)))
                    .unwrap_or_else(|| "Browser · New Tab".to_owned());
                let page = Arc::new(BrowserPage {
                    id: id.clone(),
                    last_actor: Mutex::new(BrowserOwner {
                        workspace: PathBuf::new(),
                        session_id: None,
                        acp_scope: false,
                    }),
                    owner: BrowserOwner {
                        workspace: PathBuf::new(),
                        session_id: None,
                        acp_scope: false,
                    },
                    opener_id: None,
                    context: browser_context.clone(),
                    driver,
                    capture_console: false,
                    preview: None,
                    uploads: Mutex::default(),
                    gate: Arc::new(Mutex::new(())),
                    control: self.control(0),
                    publish_gate: Mutex::default(),
                    activity: Mutex::new(PageActivity {
                        started_at_ms: chrono::Utc::now().timestamp_millis(),
                        title: initial_title,
                        url: initial_url,
                        status: None,
                    }),
                    keep_alive: std::sync::Mutex::new(None),
                });
                if controlled_here {
                    page.make_private().await?;
                    let mut control_guard = control.write().await;
                    let human = control_guard
                        .human
                        .as_mut()
                        .filter(|human| Arc::ptr_eq(&human.context, &browser_context))
                        .ok_or_else(control_denied)?;
                    let policy = operator_policy(None, fake_ip_ranges, network);
                    let auth = page.driver.authorize_operator(
                        policy,
                        human.expires,
                        &browser_context.retiring,
                    )?;
                    human.authorizations.push(auth);
                    drop(control_guard);
                    if let Some(target_url) = normalized_url {
                        page.driver
                            .command_with_timeout(
                                "Page.navigate",
                                serde_json::json!({ "url": target_url.as_str() }),
                                Duration::from_secs(15),
                            )
                            .await?;
                    }
                } else if let Some(target_url) = normalized_url {
                    let policy = operator_policy(None, fake_ip_ranges, network);
                    let _auth = page.driver.authorize_human(policy)?;
                    let _ = page
                        .driver
                        .action_and_settle(
                            navigation_command(&target_url, 15_000),
                            Duration::from_secs(15),
                        )
                        .await?;
                }
                {
                    let mut pages = self.pages.lock().await;
                    if page.driver.is_closed()
                        || page.context.root.is_closed()
                        || page.context.is_retiring()
                    {
                        return Err(closed());
                    }
                    pages.insert(page.id.clone(), page.clone());
                }
                self.observe(&page, event_rx, host.clone());
                opening.target = None;
                *self.recent_frame.lock().await = None;
                Ok(BrowserControlResult::TabOpened {
                    page_id: id,
                    context_id: browser_context.id.clone(),
                })
            }
            BrowserControlCommand::CloseTab { page_id } => {
                if session_id != 0 {
                    return Err(control_denied());
                }
                let page = self
                    .pages
                    .lock()
                    .await
                    .get(&page_id)
                    .cloned()
                    .ok_or_else(closed)?;
                let _lease = page.context.lease()?;
                let control_guard = control.read().await;
                let controlled_here = control_guard
                    .human
                    .as_ref()
                    .is_some_and(|human| Arc::ptr_eq(&human.context, &page.context));
                let _context_guard = (!controlled_here)
                    .then(|| page.context.access())
                    .transpose()?;
                drop(control_guard);
                self.close(
                    &page,
                    BackgroundActivityStatus::Stopped,
                    "Browser tab closed.",
                    host.as_ref(),
                )
                .await?;
                *self.recent_frame.lock().await = None;
                Ok(BrowserControlResult::Done)
            }
            BrowserControlCommand::Navigate {
                page_id,
                url,
                control_id,
            } => {
                if session_id != 0 {
                    return Err(control_denied());
                }
                let target_url = normalize_operator_url(&url)?;
                let control_guard = control.read().await;
                let page = self
                    .operator_page(session_id, &page_id, &control_guard)
                    .await?;
                let _lease = page.context.lease()?;
                let controlled_here = control_guard
                    .human
                    .as_ref()
                    .is_some_and(|human| Arc::ptr_eq(&human.context, &page.context));
                if controlled_here {
                    control_guard.check_id(control_id.as_deref().unwrap_or_default(), true)?;
                }
                let _context_guard = (!controlled_here)
                    .then(|| page.context.access())
                    .transpose()?;
                let _auth = if !controlled_here {
                    let network = network.ok_or_else(control_denied)?;
                    let policy = operator_policy(page.preview.clone(), fake_ip_ranges, network);
                    Some(page.driver.authorize_human(policy)?)
                } else {
                    None
                };
                if controlled_here {
                    page.driver
                        .command_with_timeout(
                            "Page.navigate",
                            serde_json::json!({ "url": target_url.as_str() }),
                            Duration::from_secs(15),
                        )
                        .await?;
                } else {
                    page.driver
                        .action_and_settle(
                            navigation_command(&target_url, 15_000),
                            Duration::from_secs(15),
                        )
                        .await?;
                }
                {
                    let mut activity = page.activity.lock().await;
                    activity.url = target_url.to_string();
                    activity.title = format!("Browser · {}", browser_title_target(&target_url));
                }
                *self.recent_frame.lock().await = None;
                Ok(BrowserControlResult::Done)
            }
            BrowserControlCommand::Back {
                ref page_id,
                ref control_id,
            }
            | BrowserControlCommand::Forward {
                ref page_id,
                ref control_id,
            }
            | BrowserControlCommand::Reload {
                ref page_id,
                ref control_id,
            } => {
                if session_id != 0 {
                    return Err(control_denied());
                }
                let is_back = matches!(command, BrowserControlCommand::Back { .. });
                let is_reload = matches!(command, BrowserControlCommand::Reload { .. });
                let control_guard = control.read().await;
                let page = self
                    .operator_page(session_id, page_id, &control_guard)
                    .await?;
                let _lease = page.context.lease()?;
                let controlled_here = control_guard
                    .human
                    .as_ref()
                    .is_some_and(|human| Arc::ptr_eq(&human.context, &page.context));
                if controlled_here {
                    control_guard.check_id(control_id.as_deref().unwrap_or_default(), true)?;
                }
                let _context_guard = (!controlled_here)
                    .then(|| page.context.access())
                    .transpose()?;
                let _auth = if !controlled_here {
                    let network = network.ok_or_else(control_denied)?;
                    let policy = operator_policy(page.preview.clone(), fake_ip_ranges, network);
                    Some(page.driver.authorize_human(policy)?)
                } else {
                    None
                };
                if is_reload {
                    if controlled_here {
                        page.driver
                            .command_with_timeout(
                                "Page.reload",
                                serde_json::json!({}),
                                Duration::from_secs(10),
                            )
                            .await?;
                    } else {
                        page.driver
                            .action_and_settle(
                                serde_json::json!({ "action": "reload" }),
                                Duration::from_secs(15),
                            )
                            .await?;
                    }
                } else {
                    let history = page
                        .driver
                        .command_with_timeout(
                            "Page.getNavigationHistory",
                            serde_json::json!({}),
                            Duration::from_secs(5),
                        )
                        .await?;
                    let current_index = history["currentIndex"].as_i64().unwrap_or(-1);
                    let target_index = if is_back {
                        current_index - 1
                    } else {
                        current_index + 1
                    };
                    if target_index >= 0
                        && let Some(entry_id) = history["entries"]
                            .as_array()
                            .and_then(|entries| entries.get(target_index as usize))
                            .and_then(|entry| entry["id"].as_i64())
                    {
                        let params = serde_json::json!({ "entryId": entry_id });
                        if controlled_here {
                            page.driver
                                .command_with_timeout(
                                    "Page.navigateToHistoryEntry",
                                    params,
                                    Duration::from_secs(10),
                                )
                                .await?;
                        } else {
                            page.driver
                                .command_and_settle(
                                    "Page.navigateToHistoryEntry",
                                    params,
                                    Duration::from_secs(15),
                                )
                                .await?;
                        }
                    }
                }
                if !controlled_here
                    && !page.driver.is_private()
                    && let Ok(doc) = page.driver.document(None).await
                    && let Ok(parsed) = url::Url::parse(&doc.url)
                    && matches!(parsed.scheme(), "http" | "https")
                {
                    let mut activity = page.activity.lock().await;
                    activity.url = parsed.to_string();
                    activity.title = format!("Browser · {}", browser_title_target(&parsed));
                }
                *self.recent_frame.lock().await = None;
                Ok(BrowserControlResult::Done)
            }
            BrowserControlCommand::SetTabKeepAlive {
                page_id,
                keep_alive,
            } => {
                let control = control.read().await;
                let page = self.operator_page(session_id, &page_id, &control).await?;
                page.set_keep_alive(keep_alive)?;
                Ok(BrowserControlResult::Done)
            }
            BrowserControlCommand::SetContextKeepAlive {
                context_id,
                keep_alive,
            } => {
                if session_id != 0 {
                    return Err(control_denied());
                }
                self.set_context_keep_alive(&context_id, keep_alive).await?;
                Ok(BrowserControlResult::Done)
            }
        }
    }

    async fn take_control(
        &self,
        session_id: i64,
        page_id: &str,
        control: &Control,
        network: Arc<dyn BrowserNetworkAuthority>,
        fake_ip_ranges: &[String],
        host: &dyn HostClient,
    ) -> SdkResult<(Uuid, Instant, CancellationToken, CancellationToken)> {
        let mut control = tokio::time::timeout(Duration::from_secs(8), control.write())
            .await
            .map_err(|_| {
                PluginError::from_kind(
                    PluginErrorKind::Timeout,
                    "A browser action is still running. Try taking control again when it finishes.",
                )
            })?;
        if control.human.is_some() {
            return Err(control_denied());
        }
        let target = self.operator_page(session_id, page_id, &control).await?;
        let context = target.context.clone();
        let chrome = context.lease()?;
        let exclusive = context.take_control(Duration::from_secs(8)).await?;
        let _popups = tokio::time::timeout(
            Duration::from_secs(8),
            context.popup_gate.clone().write_owned(),
        )
        .await
        .map_err(|_| {
            PluginError::timeout_with_public_detail(
                "browser popup adoption did not drain",
                "A browser tab is still opening. Try taking control again.",
            )
        })?;
        operator_document(&target, Some(&network), fake_ip_ranges).await?;
        let pages = self
            .pages
            .lock()
            .await
            .values()
            .filter(|page| Arc::ptr_eq(&page.context, &context) && !page.driver.is_closed())
            .cloned()
            .collect::<Vec<_>>();
        let expires = Instant::now() + CONTROL_TIME;
        let mut authorizations = Vec::new();
        for page in pages {
            // Suppression starts before a single operator input can reach CDP.
            page.make_private().await?;
            self.content.lock().await.remove_page(&page.id);
            let policy = operator_policy(page.preview.clone(), fake_ip_ranges, network.clone());
            authorizations.push(page.driver.authorize_operator(
                policy,
                expires,
                &context.retiring,
            )?);
            page.publish(BackgroundActivityStatus::Running, None, host)
                .await;
        }
        let id = Uuid::new_v4();
        let ended = CancellationToken::new();
        if context.is_retiring() {
            return Err(closed());
        }
        let retired = context.retiring.clone();
        *self.recent_frame.lock().await = None;
        control.operator_network = Some(network);
        control.human = Some(HumanControl {
            id,
            expires,
            context,
            authorizations,
            exclusive,
            _chrome: chrome,
            _deadline: ended.clone().drop_guard(),
        });
        if let Some(help) = &mut control.help {
            help.returned_page = None;
        }
        Ok((id, expires, ended, retired))
    }

    fn discard(
        self: &Arc<Self>,
        control: &mut ControlState,
        host: Arc<dyn HostClient>,
    ) -> Option<tokio::task::JoinHandle<SdkResult<Vec<String>>>> {
        let human = control.human.take()?;
        for authorization in &human.authorizations {
            authorization.cancel_requests();
        }
        Some(self.retire_context(
            human.context,
            human.exclusive,
            host,
            "Browser control ended.",
        ))
    }
}

async fn before_expiry<T>(
    expires: Option<Instant>,
    action: impl Future<Output = SdkResult<T>>,
) -> SdkResult<T> {
    let Some(expires) = expires else {
        return action.await;
    };
    let result = tokio::select! {
        biased;
        _ = tokio::time::sleep_until(expires) => return Err(control_denied()),
        result = action => result?,
    };
    if Instant::now() >= expires {
        return Err(control_denied());
    }
    Ok(result)
}

pub(super) fn is_non_network_document_url(url: &str) -> bool {
    let trimmed = url.trim();
    trimmed.is_empty()
        || trimmed == ":"
        || trimmed.starts_with("about:")
        || trimmed.starts_with("data:")
        || trimmed.starts_with("blob:")
        || trimmed.starts_with("javascript:")
        || trimmed.starts_with("chrome://")
        || trimmed.starts_with("chrome-error://")
        || (!trimmed.starts_with("http://")
            && !trimmed.starts_with("https://")
            && !trimmed.contains("://"))
}

async fn operator_document(
    page: &BrowserPage,
    network: Option<&Arc<dyn BrowserNetworkAuthority>>,
    fake_ip_ranges: &[String],
) -> SdkResult<Option<Vec<crate::driver::Document>>> {
    if page.preview.is_none() && !page.shared() {
        return Ok(None);
    }
    let network = network.ok_or_else(|| {
        PluginError::from_kind(
            PluginErrorKind::PolicyDenied,
            "Take control to authorize this browser view.",
        )
    })?;
    let documents = page.driver.documents().await?;
    let policy = operator_policy(None, fake_ip_ranges, network.clone());
    let mut checked = BTreeSet::new();
    for document in &documents {
        if document.url.starts_with("chrome-error://") && page.preview.is_none() {
            // Chrome error pages (failed navigation or blocked/unreachable iframes) hold no
            // remote network content; never block operator takeover/reload/handback on them.
            continue;
        }
        let raw = if is_non_network_document_url(&document.url) {
            let origin = document
                .origin
                .as_deref()
                .filter(|origin| origin.starts_with("http://") || origin.starts_with("https://"));
            match origin {
                Some(origin) => origin,
                None if page.preview.is_none() => continue,
                None => return Err(control_denied()),
            }
        } else {
            &document.url
        };
        if !checked.insert(raw) {
            continue;
        }
        if let Some(preview) = &page.preview {
            let url = prepare_fetch_url(raw)
                .map_err(|error| managed_preview::denied(error.to_string()))?;
            preview
                .validate_url(&url)
                .await
                .map_err(managed_preview::denied)?;
        } else {
            policy(raw.to_owned(), true).await?;
        }
    }
    drop(checked);
    if let Some(preview) = &page.preview {
        managed_preview::require_operator_permission(preview, network.as_ref()).await?;
    }
    if page.driver.documents().await? != documents {
        return Err(document_changed());
    }
    page.verify_preview_lease().await?;
    Ok(Some(documents))
}

async fn verify_live_tab(page: &BrowserPage) -> SdkResult<()> {
    let target = page
        .context
        .root
        .command_with_timeout(
            "Target.getTargetInfo",
            serde_json::json!({"targetId": page.id}),
            Duration::from_secs(2),
        )
        .await?;
    let info = &target["targetInfo"];
    if info["targetId"] != page.id
        || !page.context.matches_target_context(info)
        || page.driver.is_closed()
    {
        return Err(closed());
    }
    page.verify_preview_lease().await
}

fn normalize_operator_url(raw: &str) -> SdkResult<url::Url> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(PluginError::invalid_params("URL cannot be empty."));
    }
    let with_scheme = if trimmed.contains("://") {
        trimmed.to_owned()
    } else {
        format!("https://{trimmed}")
    };
    prepare_fetch_url(&with_scheme).map_err(PluginError::invalid_params)
}

fn document_changed() -> PluginError {
    PluginError::invalid_params(
        "A browser document changed during inspection. Try again once the pages finish loading.",
    )
}

fn select_returned_page<'a>(
    selected: Option<&str>,
    preferred: Option<&str>,
    mut pages: impl Iterator<Item = &'a str> + Clone,
) -> SdkResult<&'a str> {
    if let Some(selected) = selected {
        return pages.find(|page| *page == selected).ok_or_else(closed);
    }
    preferred
        .and_then(|preferred| pages.clone().find(|page| *page == preferred))
        .or_else(|| pages.next())
        .ok_or_else(closed)
}

fn operator_policy(
    preview: Option<ManagedPreviewTarget>,
    fake_ip_ranges: &[String],
    network: Arc<dyn BrowserNetworkAuthority>,
) -> BrowserRequestPolicy {
    let fake_ip_ranges = Arc::<[String]>::from(fake_ip_ranges);
    Arc::new(move |raw, document| {
        let network = network.clone();
        let preview = preview.clone();
        let fake_ip_ranges = fake_ip_ranges.clone();
        Box::pin(async move {
            let url = prepare_fetch_url(&raw).map_err(PluginError::invalid_params)?;
            if managed_preview::within_scope(preview.as_ref(), &url, document).await? {
                let preview = preview.expect("scope matching requires a preview");
                return managed_preview::require_operator_permission(&preview, network.as_ref())
                    .await;
            }
            #[cfg(test)]
            if fake_ip_ranges
                .iter()
                .any(|r| r == "__test_allow_loopback__")
                && url.host_str() == Some("127.0.0.1")
            {
                return network.require(url.as_str(), &[]).await;
            }
            network.require(url.as_str(), &[]).await?;
            let addresses =
                network_policy::resolve_browser_addresses(&url, &fake_ip_ranges).await?;
            network.require(url.as_str(), &addresses).await
        })
    })
}

struct PendingHelp {
    control: Arc<Control>,
    id: Uuid,
}

impl Drop for PendingHelp {
    fn drop(&mut self) {
        let control = self.control.clone();
        let id = self.id;
        tokio::spawn(async move {
            let mut guard = control.write().await;
            if guard.help.as_ref().is_some_and(|help| help.id == id) {
                guard.help.take();
            }
        });
    }
}

impl BrowserPlugin {
    pub(in crate::plugin) async fn request_takeover(
        &self,
        context: &ToolInvokeContext<'_>,
        page_id: &str,
        reason: &str,
    ) -> SdkResult<ToolInvokeOutput> {
        if context.session_id <= 0 {
            return Err(PluginError::invalid_params(
                "A conversation session is required",
            ));
        }
        let control = self.browser_state.control(context.session_id);
        let id = Uuid::new_v4();
        let _lease = self.browser_state.lease()?;
        {
            let mut guard = control.write().await;
            if guard.human.is_some() || guard.help.is_some() {
                return Err(PluginError::invalid_params(
                    "Browser takeover is already active or pending",
                ));
            }
            let caller = browser_owner(context)?;
            let page = self.visible_page(&caller, page_id).await?;
            let _context = page.context.access()?;
            let _page = self.browser_state.lock_page(&page).await?;
            self.require_page_access(&page).await?;
            self.ensure_browser_controller(&guard).await?;
            guard.help = Some(HelpRequest {
                id,
                page_id: page.id.clone(),
                reason: reason.to_owned(),
                returned_page: None,
            });
        }
        let pending = PendingHelp {
            control: control.clone(),
            id,
        };
        let response = permission_wait::waiting(self.state()?.host.ask_user(AskUserRequest {
            title: "Browser takeover".into(),
            kind: TAKEOVER_INPUT_KIND.into(),
            prompt: format!(
                "{} Open Browser in Agena Web to help, then return control.",
                reason
            ),
            options: vec![RESUME_ANSWER.into()],
            auto_resolution_ms: Some(CONTROL_TIME.as_millis() as u64),
            ..Default::default()
        }))
        .await?;
        let mut guard = control.write().await;
        let returned = guard
            .help
            .take()
            .filter(|help| {
                help.id == id
                    && guard.human.is_none()
                    && !response.cancelled
                    && !response.timed_out
                    && response.reply == RESUME_ANSWER
            })
            .and_then(|help| help.returned_page);
        drop(guard);
        drop(pending);
        let (status, message) = if returned.is_some() {
            (
                "returned",
                "The user returned control. Take a fresh snapshot to check the page.",
            )
        } else {
            (
                "cancelled",
                "The browser takeover request ended without a completed handback. Check browser.list before taking any browser action.",
            )
        };
        Ok(browser_output(
            "Browser takeover",
            message.into(),
            serde_json::json!({"status": status, "session_id": returned.as_deref().unwrap_or(page_id)}),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn non_network_document_url_classifies_chrome_placeholders_and_fragments() {
        for url in [
            ":",
            "",
            "about:blank",
            "about:blank#hash",
            "about:srcdoc",
            "about:srcdoc#top",
            "data:text/html,hi",
            "blob:https://example.test/123",
            "javascript:void(0)",
            "chrome://newtab/",
            "chrome-error://chromewebdata/",
            "/relative/path",
        ] {
            assert!(
                is_non_network_document_url(url),
                "expected non-network URL: {url}"
            );
        }
        for url in ["https://example.test/", "http://localhost:8080/a", "ftp://example.test/"] {
            assert!(
                !is_non_network_document_url(url),
                "expected network/scheme URL: {url}"
            );
        }
    }

    #[test]
    fn explicit_handback_requires_the_selected_tab() {
        let pages = ["first", "second"];
        assert_eq!(
            select_returned_page(Some("second"), Some("first"), pages.into_iter()).unwrap(),
            "second"
        );
        assert_eq!(
            select_returned_page(Some("missing"), Some("first"), pages.into_iter())
                .unwrap_err()
                .kind,
            PluginErrorKind::Disconnected
        );
        assert_eq!(
            select_returned_page(None, Some("missing"), pages.into_iter()).unwrap(),
            "first"
        );
    }
}
