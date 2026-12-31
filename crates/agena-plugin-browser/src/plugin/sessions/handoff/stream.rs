use std::{sync::Arc, time::Duration};

use agena_plugin_host::sdk::Result as SdkResult;
use agena_plugin_sdk::browser::{
    BrowserDialog, BrowserNetworkAuthority, BrowserStreamClientMessage, BrowserStreamHandle,
    BrowserStreamServerEvent,
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::json;
use tokio::sync::{broadcast, mpsc};

use super::{
    super::{BrowserPage, BrowserSessions},
    viewport,
};
use crate::driver::CdpEvent;

struct ActiveSubscription {
    page: Arc<BrowserPage>,
    cdp_session: String,
    cdp_events: broadcast::Receiver<CdpEvent>,
    max_width: u32,
    max_height: u32,
    quality: u8,
    every_nth_frame: u32,
    last_origin: String,
    last_width: u32,
    last_height: u32,
    last_dialog: Option<(String, String)>,
}

fn origin_from_url(url: &str) -> String {
    url::Url::parse(url)
        .ok()
        .filter(|parsed| matches!(parsed.scheme(), "http" | "https"))
        .map(|parsed| parsed.origin().ascii_serialization())
        .unwrap_or_default()
}

fn dialog_key(dialog: &Option<BrowserDialog>) -> Option<(String, String)> {
    dialog.as_ref().map(|d| (d.kind.clone(), d.message.clone()))
}

async fn stop_screencast(page: &BrowserPage) {
    let _ = page
        .driver
        .command_with_timeout("Page.stopScreencast", json!({}), Duration::from_secs(2))
        .await;
}

async fn start_screencast(
    page: &BrowserPage,
    max_width: u32,
    max_height: u32,
    quality: u8,
    every_nth_frame: u32,
) -> SdkResult<()> {
    page.driver
        .command_with_timeout(
            "Page.startScreencast",
            json!({
                "format": "jpeg",
                "quality": quality.clamp(35, 92),
                "maxWidth": max_width.clamp(320, 1920),
                "maxHeight": max_height.clamp(240, 1200),
                "everyNthFrame": every_nth_frame.clamp(1, 4),
            }),
            Duration::from_secs(4),
        )
        .await?;
    Ok(())
}

async fn send_initial_snapshot(
    page: &BrowserPage,
    quality: u8,
    seq: &mut u32,
    event_tx: &mpsc::Sender<BrowserStreamServerEvent>,
) -> Option<(u32, u32)> {
    let metrics = page
        .driver
        .viewport_command("Page.getLayoutMetrics", json!({}))
        .await
        .ok()?;
    let (width, height) = crate::driver::capture_dimensions(&metrics, false).ok()?;
    let frame = page
        .driver
        .viewport_command(
            "Page.captureScreenshot",
            json!({
                "format": "jpeg",
                "quality": quality.clamp(35, 92),
                "fromSurface": true,
            }),
        )
        .await
        .ok()?;
    let data = frame["data"].as_str()?;
    let jpeg_bytes = STANDARD.decode(data).ok()?;
    *seq = seq.wrapping_add(1);
    let _ = event_tx.try_send(BrowserStreamServerEvent::Frame {
        seq: *seq,
        width,
        height,
        jpeg_bytes,
    });
    Some((width, height))
}

impl BrowserSessions {
    pub(in crate::plugin::sessions) fn open_operator_stream(
        self: Arc<Self>,
        session_id: i64,
        _network: Option<Arc<dyn BrowserNetworkAuthority>>,
        _fake_ip_ranges: Vec<String>,
    ) -> BrowserStreamHandle {
        let (cmd_tx, mut cmd_rx) = mpsc::channel::<BrowserStreamClientMessage>(64);
        // Bounded to 3 so slow clients naturally apply backpressure instead of queuing laggy frames.
        let (event_tx, event_rx) = mpsc::channel::<BrowserStreamServerEvent>(3);

        type StreamInputJob = (
            Arc<BrowserPage>,
            Vec<agena_plugin_sdk::browser::BrowserInput>,
            tokio::time::Instant,
            Option<(u32, u32)>,
        );
        let (input_tx, mut input_rx) = mpsc::channel::<StreamInputJob>(32);
        let input_event_tx = event_tx.clone();
        tokio::spawn(async move {
            while let Some((page, events, expires, cached_dims)) = input_rx.recv().await {
                if let Err(err) =
                    viewport::input_with_dimensions(&page, events, expires, cached_dims).await
                {
                    let _ = input_event_tx.try_send(BrowserStreamServerEvent::Error {
                        message: err.to_string(),
                    });
                }
            }
        });

        tokio::spawn(async move {
            let mut active: Option<ActiveSubscription> = None;
            let mut seq: u32 = 0;
            let mut tab_events = self.subscribe_tab_events();

            loop {
                if event_tx.is_closed() {
                    break;
                }

                let next_cdp = async {
                    if let Some(sub) = active.as_mut() {
                        Some(sub.cdp_events.recv().await)
                    } else {
                        std::future::pending().await
                    }
                };

                tokio::select! {
                    biased;
                    tab_event = tab_events.recv() => {
                        if let Ok(ev) = tab_event
                            && active
                                .as_ref()
                                .is_some_and(|sub| sub.page.id == ev.opener_page_id)
                        {
                            let control = self.control(session_id);
                            let visible = {
                                let guard = control.read().await;
                                self.operator_page(session_id, &ev.page_id, &guard)
                                    .await
                                    .is_ok()
                            };
                            if visible {
                                let _ = tokio::time::timeout(
                                    Duration::from_millis(200),
                                    event_tx.send(BrowserStreamServerEvent::TabOpened {
                                        page_id: ev.page_id,
                                        opener_page_id: ev.opener_page_id,
                                        context_id: ev.context_id,
                                    }),
                                )
                                .await;
                            }
                        }
                    }
                    cmd = cmd_rx.recv() => {
                        let Some(cmd) = cmd else {
                            break;
                        };
                        match cmd {
                            BrowserStreamClientMessage::Ping => {
                                let _ = event_tx.try_send(BrowserStreamServerEvent::Pong);
                            }
                            BrowserStreamClientMessage::Ack { .. } => {
                                // Backpressure is already enforced by bounded channel + CDP ack.
                            }
                            BrowserStreamClientMessage::Subscribe {
                                page_id,
                                control_id,
                                max_width,
                                max_height,
                                quality,
                                every_nth_frame,
                            } => {
                                if let Some(prev) = active.take() {
                                    stop_screencast(&prev.page).await;
                                }
                                if session_id != 0
                                    && self.global_control.read().await.human_active()
                                {
                                    let _ = event_tx
                                        .send(BrowserStreamServerEvent::Error {
                                            message: super::control_denied().to_string(),
                                        })
                                        .await;
                                    continue;
                                }
                                let control = self.control(session_id);
                                let page = {
                                    let guard = control.read().await;
                                    if guard.human_active()
                                        && let Err(err) =
                                            guard.check_id(control_id.as_deref().unwrap_or_default(), true)
                                    {
                                        Err(err)
                                    } else {
                                        let page = self.operator_page(session_id, &page_id, &guard).await;
                                        match page {
                                            Ok(page)
                                                if !guard.human_active()
                                                    && page.context.is_exclusive_locked() =>
                                            {
                                                Err(super::control_denied())
                                            }
                                            other => other,
                                        }
                                    }
                                };
                                let page = match page {
                                    Ok(p) => p,
                                    Err(err) => {
                                        let _ = event_tx.send(BrowserStreamServerEvent::Error {
                                            message: err.to_string(),
                                        }).await;
                                        continue;
                                    }
                                };
                                let Some(cdp_session) = page.driver.cdp_session_id() else {
                                    let _ = event_tx.send(BrowserStreamServerEvent::Error {
                                        message: "Browser page is not attached.".to_owned(),
                                    }).await;
                                    continue;
                                };
                                // Ensure the subscribed tab is active/focused in Chrome so
                                // screencast and pointer/keyboard input always reach it.
                                let _ = page
                                    .driver
                                    .command_with_timeout(
                                        "Page.bringToFront",
                                        json!({}),
                                        Duration::from_secs(2),
                                    )
                                    .await;
                                let max_w = max_width.unwrap_or(1440).clamp(320, 1920);
                                let max_h = max_height.unwrap_or(900).clamp(240, 1200);
                                let qual = quality.unwrap_or(72).clamp(35, 92);
                                let nth = every_nth_frame.unwrap_or(1).clamp(1, 4);

                                let dialog = page.driver.dialog().ok().flatten().map(|d| BrowserDialog {
                                    kind: d.kind,
                                    message: d.message,
                                });
                                let origin = {
                                    let meta_url = page.activity.lock().await.url.clone();
                                    let resolved = if meta_url.is_empty() {
                                        page.driver
                                            .document(None)
                                            .await
                                            .map(|doc| doc.url)
                                            .unwrap_or_default()
                                    } else {
                                        meta_url
                                    };
                                    origin_from_url(&resolved)
                                };

                                let cdp_events = page.driver.subscribe_cdp();
                                let initial_dims = if dialog.is_none() {
                                    send_initial_snapshot(&page, qual, &mut seq, &event_tx).await
                                } else {
                                    None
                                };
                                let (w, h) = initial_dims.unwrap_or((max_w, max_h));
                                let _ = event_tx.send(BrowserStreamServerEvent::Meta {
                                    page_id: page.id.clone(),
                                    origin: origin.clone(),
                                    width: w,
                                    height: h,
                                    dialog: dialog.clone(),
                                }).await;

                                if let Err(err) = start_screencast(&page, max_w, max_h, qual, nth).await {
                                    let _ = event_tx.send(BrowserStreamServerEvent::Error {
                                        message: err.to_string(),
                                    }).await;
                                    continue;
                                }

                                active = Some(ActiveSubscription {
                                    page,
                                    cdp_session,
                                    cdp_events,
                                    max_width: max_w,
                                    max_height: max_h,
                                    quality: qual,
                                    every_nth_frame: nth,
                                    last_origin: origin,
                                    last_width: w,
                                    last_height: h,
                                    last_dialog: dialog_key(&dialog),
                                });
                            }
                            BrowserStreamClientMessage::Resize {
                                page_id,
                                width,
                                height,
                            } => {
                                let Some(sub) = active.as_mut().filter(|s| s.page.id == page_id) else {
                                    continue;
                                };
                                if sub.page.driver.is_closed() {
                                    active = None;
                                    continue;
                                }
                                let w = width.clamp(360, 1920);
                                let h = height.clamp(240, 1200);
                                if w == sub.last_width && h == sub.last_height {
                                    continue;
                                }
                                let _ = sub.page.driver.command_with_timeout(
                                    "Emulation.setDeviceMetricsOverride",
                                    json!({
                                        "width": w,
                                        "height": h,
                                        "screenWidth": w.max(1920),
                                        "screenHeight": h.max(1080),
                                        "positionX": 0,
                                        "positionY": 0,
                                        "deviceScaleFactor": 1,
                                        "mobile": false,
                                    }),
                                    Duration::from_secs(3),
                                ).await;
                                sub.last_width = w;
                                sub.last_height = h;
                                let stream_w = w.min(sub.max_width);
                                let stream_h = h.min(sub.max_height);
                                stop_screencast(&sub.page).await;
                                let _ = start_screencast(
                                    &sub.page,
                                    stream_w,
                                    stream_h,
                                    sub.quality,
                                    sub.every_nth_frame,
                                ).await;
                                if sub.last_dialog.is_none() {
                                    let _ = send_initial_snapshot(&sub.page, sub.quality, &mut seq, &event_tx).await;
                                }
                            }
                            BrowserStreamClientMessage::Input {
                                page_id,
                                control_id,
                                events,
                            } => {
                                if session_id != 0
                                    && self.global_control.read().await.human_active()
                                {
                                    continue;
                                }
                                let control = self.control(session_id);
                                let guard = control.read().await;
                                let Ok(human) = guard.check_id(&control_id, true) else {
                                    continue;
                                };
                                let expires = human.expires;
                                let Ok(page) = self.operator_page(session_id, &page_id, &guard).await else {
                                    continue;
                                };
                                let cached_dims = active
                                    .as_ref()
                                    .filter(|sub| sub.page.id == page.id)
                                    .map(|sub| (sub.last_width, sub.last_height));
                                let only_moves = events.iter().all(|e| {
                                    matches!(
                                        e,
                                        agena_plugin_sdk::browser::BrowserInput::Pointer {
                                            action: agena_plugin_sdk::browser::PointerAction::Move,
                                            ..
                                        }
                                    )
                                });
                                if only_moves {
                                    let _ = input_tx.try_send((page, events, expires, cached_dims));
                                } else {
                                    let _ = tokio::time::timeout(
                                        Duration::from_millis(500),
                                        input_tx.send((page, events, expires, cached_dims)),
                                    )
                                    .await;
                                }
                            }
                        }
                    }
                    cdp = next_cdp => {
                        let Some(sub) = active.as_mut() else {
                            continue;
                        };
                        match cdp {
                            Some(Ok(event)) => {
                                if event.method == "Target.detachedFromTarget"
                                    && event.params["sessionId"].as_str() == Some(sub.cdp_session.as_str())
                                {
                                    active = None;
                                    let _ = event_tx.try_send(BrowserStreamServerEvent::Error {
                                        message: "Browser tab was closed.".to_owned(),
                                    });
                                    continue;
                                }
                                if event.session_id.as_deref() != Some(sub.cdp_session.as_str()) {
                                    continue;
                                }
                                match event.method.as_str() {
                                    "Page.screencastFrame" => {
                                        let ack_id = event.params["sessionId"].as_i64();
                                        let width = event.params["metadata"]["deviceWidth"]
                                            .as_f64()
                                            .map(|v| v.round() as u32)
                                            .filter(|&v| v > 0)
                                            .unwrap_or(sub.last_width);
                                        let height = event.params["metadata"]["deviceHeight"]
                                            .as_f64()
                                            .map(|v| v.round() as u32)
                                            .filter(|&v| v > 0)
                                            .unwrap_or(sub.last_height);
                                        if let Some(data) = event.params["data"].as_str()
                                            && let Ok(jpeg_bytes) = STANDARD.decode(data)
                                        {
                                            seq = seq.wrapping_add(1);
                                            sub.last_width = width;
                                            sub.last_height = height;
                                            let _ = tokio::time::timeout(
                                                Duration::from_millis(300),
                                                event_tx.send(BrowserStreamServerEvent::Frame {
                                                    seq,
                                                    width,
                                                    height,
                                                    jpeg_bytes,
                                                }),
                                            ).await;
                                        }
                                        if let Some(ack_id) = ack_id {
                                            let _ = sub.page.driver.command_with_timeout(
                                                "Page.screencastFrameAck",
                                                json!({ "sessionId": ack_id }),
                                                Duration::from_secs(1),
                                            ).await;
                                        }
                                    }
                                    "Page.javascriptDialogOpening"
                                    | "Page.javascriptDialogClosed"
                                    | "Page.frameNavigated"
                                    | "Page.navigatedWithinDocument" => {
                                        let dialog = sub.page.driver.dialog().ok().flatten().map(|d| BrowserDialog {
                                            kind: d.kind,
                                            message: d.message,
                                        });
                                        let origin = {
                                            let meta = sub.page.activity.lock().await;
                                            origin_from_url(&meta.url)
                                        };
                                        let next_dialog_key = dialog_key(&dialog);
                                        if origin != sub.last_origin || next_dialog_key != sub.last_dialog {
                                            sub.last_origin = origin.clone();
                                            sub.last_dialog = next_dialog_key;
                                            let _ = event_tx.try_send(BrowserStreamServerEvent::Meta {
                                                page_id: sub.page.id.clone(),
                                                origin,
                                                width: sub.last_width,
                                                height: sub.last_height,
                                                dialog,
                                            });
                                        }
                                    }
                                    _ => {}
                                }
                            }
                            Some(Err(broadcast::error::RecvError::Lagged(_))) => {
                                // A dropped Page.screencastFrame would leave Chrome waiting for an ACK forever.
                                // Restart screencast to recover live frames cleanly.
                                if sub.page.driver.is_closed() {
                                    active = None;
                                } else {
                                    let stream_w = sub.last_width.min(sub.max_width);
                                    let stream_h = sub.last_height.min(sub.max_height);
                                    stop_screencast(&sub.page).await;
                                    let _ = start_screencast(
                                        &sub.page,
                                        stream_w,
                                        stream_h,
                                        sub.quality,
                                        sub.every_nth_frame,
                                    ).await;
                                }
                            }
                            Some(Err(broadcast::error::RecvError::Closed)) | None => {
                                active = None;
                            }
                        }
                    }
                }
            }

            if let Some(sub) = active.take() {
                stop_screencast(&sub.page).await;
            }
        });

        BrowserStreamHandle {
            tx: cmd_tx,
            rx: event_rx,
        }
    }
}
