//! Real-Chrome end-to-end integration tests covering the full interactive browser stack:
//! Chrome launch, CDP interception, Web Workers, broken `chrome-error://` iframes,
//! rapid clicking + text input, WebSocket screencast streaming, takeover/handback,
//! and keep-alive toggles.

use std::{net::SocketAddr, sync::Arc, time::Duration};

use agena_plugin_host::{
    PluginError,
    sdk::{
        Result as SdkResult, ToolInvokeOutput, async_trait,
        browser::{
            BrowserControlCommand, BrowserControlResult, BrowserInput, BrowserNetworkAuthority,
            BrowserStreamClientMessage, BrowserStreamServerEvent, PointerAction, PointerButton,
        },
        hooks::{EventEnvelope, EventFilter},
        host_api::{EventSubscription, HostClient, LogLevel},
    },
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};

use super::BrowserSessions;
use crate::runtime::{ChromeOptions, ChromeSandbox};

struct AllowAllHost;

#[async_trait]
impl HostClient for AllowAllHost {
    async fn log(&self, _level: LogLevel, _message: String, _fields: serde_json::Value) {}
    async fn publish_event(&self, _event: EventEnvelope) -> SdkResult<()> {
        Ok(())
    }
    async fn subscribe_events(&self, _filter: EventFilter) -> SdkResult<EventSubscription> {
        Err(PluginError::internal("unused in e2e test"))
    }
    async fn read_config(&self, _path: Option<String>) -> SdkResult<serde_json::Value> {
        Ok(serde_json::Value::Null)
    }
    async fn invoke_tool(
        &self,
        _tool: String,
        _input: serde_json::Value,
    ) -> SdkResult<ToolInvokeOutput> {
        Err(PluginError::internal("unused in e2e test"))
    }
    async fn require_network_permission(&self, _target: String) -> SdkResult<()> {
        Ok(())
    }
}

#[async_trait]
impl BrowserNetworkAuthority for AllowAllHost {
    async fn require(&self, _target: &str, _addresses: &[SocketAddr]) -> SdkResult<()> {
        Ok(())
    }
}

async fn spawn_test_http_server() -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                if n == 0 {
                    return;
                }
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .and_then(|line| line.split_whitespace().nth(1))
                    .unwrap_or("/");

                let (status, content_type, body) = if path.starts_with("/worker.js") {
                    (
                        "200 OK",
                        "application/javascript; charset=utf-8",
                        r#"
                        self.onmessage = function(e) {
                            fetch('/api/ping?worker=1').catch(() => {});
                            self.postMessage('ack:' + e.data);
                        };
                        fetch('/api/ping?worker_init=1').catch(() => {});
                        "#,
                    )
                } else if path.starts_with("/api/ping") {
                    ("200 OK", "application/json", r#"{"ok":true}"#)
                } else if path.starts_with("/page2") {
                    (
                        "200 OK",
                        "text/html; charset=utf-8",
                        r#"<!doctype html><html><head><title>Page Two</title></head><body><h1>Recovered Page Two</h1></body></html>"#,
                    )
                } else if path.starts_with("/dialog") {
                    (
                        "200 OK",
                        "text/html; charset=utf-8",
                        r#"<!doctype html>
<html>
<head><title>Dialog Page</title></head>
<body style="margin:0;padding:0;">
  <button id="dlg" style="position:fixed;left:0;top:0;width:240px;height:100px;">Confirm</button>
  <script>
    window.__confirmResult = null;
    document.getElementById('dlg').addEventListener('click', () => {
      window.__confirmResult = window.confirm('Proceed with E2E?');
    });
  </script>
</body>
</html>"#,
                    )
                } else if path.starts_with("/blocked") {
                    ("200 OK", "text/plain", "should-be-blocked-by-policy")
                } else if path.starts_with("/stress") {
                    (
                        "200 OK",
                        "text/html; charset=utf-8",
                        r#"<!doctype html>
<html>
<head><title>Stress Page</title></head>
<body style="margin:0;padding:0;">
  <button id="sbtn" style="position:fixed;left:0;top:0;width:220px;height:100px;">Stress</button>
  <input id="sbox" type="text" style="position:fixed;left:0;top:140px;width:300px;height:60px;" />
  <iframe src="about:srcdoc" srcdoc="<p>srcdoc ok</p>" style="width:80px;height:30px;"></iframe>
  <iframe src="http://127.0.0.1:1/dead-subframe" style="width:80px;height:30px;"></iframe>
  <script>
    window.__stressClicks = 0;
    window.__moves = 0;
    window.__blockedErrors = 0;
    window.addEventListener('mousemove', () => { window.__moves += 1; });
    document.getElementById('sbtn').addEventListener('click', () => {
      window.__stressClicks += 1;
      const ctrl = new AbortController();
      fetch('/blocked?i=' + window.__stressClicks, { signal: ctrl.signal })
        .catch(() => { window.__blockedErrors += 1; });
      if (window.__stressClicks % 2 === 0) {
        setTimeout(() => ctrl.abort(), 5);
      }
    });
  </script>
</body>
</html>"#,
                    )
                } else {
                    (
                        "200 OK",
                        "text/html; charset=utf-8",
                        r#"<!doctype html>
<html>
<head><title>Agena E2E Test Page</title></head>
<body style="margin:0;padding:0;">
  <button id="btn" style="position:fixed;left:0;top:0;width:300px;height:120px;font-size:24px;">Click Me</button>
  <input id="box" type="text" style="position:fixed;left:0;top:140px;width:300px;height:60px;font-size:20px;" />
  <div id="status">clicks=0</div>
  <iframe src="http://127.0.0.1:1/unreachable-iframe" style="width:100px;height:40px;"></iframe>
  <iframe src="data:text/html,<p>inline-data</p>" style="width:100px;height:40px;"></iframe>
  <script>
    window.__clicks = 0;
    window.__workerMsgs = 0;
    let lastController = null;
    function spawnWorker(tag) {
      try {
        const w = new Worker('/worker.js');
        w.onmessage = () => { window.__workerMsgs++; };
        w.postMessage(tag);
      } catch (e) {}
    }
    spawnWorker('init');
    document.getElementById('btn').addEventListener('click', () => {
      window.__clicks++;
      document.getElementById('status').textContent = 'clicks=' + window.__clicks;
      if (lastController) lastController.abort();
      lastController = new AbortController();
      fetch('/api/ping?c=' + window.__clicks, { signal: lastController.signal }).catch(() => {});
      spawnWorker('click-' + window.__clicks);
    });
    document.getElementById('box').addEventListener('input', (e) => {
      if (lastController) lastController.abort();
      lastController = new AbortController();
      fetch('/api/ping?t=' + encodeURIComponent(e.target.value), { signal: lastController.signal }).catch(() => {});
      spawnWorker('input');
    });
  </script>
</body>
</html>"#,
                    )
                };

                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes()).await;
            });
        }
    });
    (addr, handle)
}

fn chrome_available() -> bool {
    ChromeOptions::new(None, 10, 60, ChromeSandbox::Required)
        .with_mxc_sandbox(false)
        .validate()
        .is_ok()
}

#[tokio::test]
async fn real_chrome_e2e_worker_clicks_typing_streaming_chrome_error_and_handback() {
    if !chrome_available() {
        eprintln!("skipping real_chrome_e2e test: no Chrome binary found on host");
        return;
    }

    let (addr, server_handle) = spawn_test_http_server().await;
    let base_url = format!("http://{addr}");
    let temp_dir = std::env::temp_dir().join(format!(
        "agena-browser-e2e-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let host: Arc<dyn HostClient> = Arc::new(AllowAllHost);
    let network: Arc<dyn BrowserNetworkAuthority> = Arc::new(AllowAllHost);
    let sessions = Arc::new(BrowserSessions::with_activity_host_and_storage(
        host.clone(),
        Some(temp_dir.clone()),
    ));
    sessions.set_chrome_options(
        ChromeOptions::new(None, 15, 120, ChromeSandbox::Required).with_mxc_sandbox(false),
    );
    let _lease = sessions.attach_plugin().await;
    let fake_ip_ranges = vec!["__test_allow_loopback__".to_owned()];

    // 1. Create a persistent global browser context and open a tab directly to our interactive page
    //    (which spawns Web Workers + contains a broken chrome-error:// iframe + a data: iframe).
    sessions
        .operator_command(
            0,
            BrowserControlCommand::CreateContext {
                name: "E2E Context".to_owned(),
                persistent: true,
                keep_alive: true,
            },
            Some(network.clone()),
            host.clone(),
            &fake_ip_ranges,
        )
        .await
        .expect("create context");
    let overview = sessions
        .operator_command(
            0,
            BrowserControlCommand::ListAll,
            Some(network.clone()),
            host.clone(),
            &fake_ip_ranges,
        )
        .await
        .expect("overview after create context");
    let context_id = match overview {
        BrowserControlResult::Overview { contexts, .. } => {
            contexts
                .into_iter()
                .find(|ctx| ctx.name.as_deref() == Some("E2E Context"))
                .expect("created context must appear in overview")
                .context_id
        }
        other => panic!(
            "expected Overview result, got {}",
            serde_json::to_string(&other).unwrap_or_default()
        ),
    };

    let opened = sessions
        .operator_command(
            0,
            BrowserControlCommand::OpenTab {
                context_id: context_id.clone(),
                url: Some(format!("{base_url}/")),
            },
            Some(network.clone()),
            host.clone(),
            &fake_ip_ranges,
        )
        .await
        .expect("open tab on page with worker + broken iframe");
    let page_id = match opened {
        BrowserControlResult::TabOpened { page_id, .. } => page_id,
        other => panic!(
            "expected TabOpened result, got {}",
            serde_json::to_string(&other).unwrap_or_default()
        ),
    };

    // Wait briefly for initial page scripts, workers, and broken iframe to settle.
    tokio::time::sleep(Duration::from_millis(800)).await;

    // 2. Take control of the browser — MUST succeed even with the broken chrome-error:// iframe and data: iframe!
    let taken = sessions
        .operator_command(
            0,
            BrowserControlCommand::TakeControl {
                page_id: Some(page_id.clone()),
            },
            Some(network.clone()),
            host.clone(),
            &fake_ip_ranges,
        )
        .await
        .expect("take control with chrome-error iframe must not fail");
    let control_id = match taken {
        BrowserControlResult::Control { control_id, .. } => control_id,
        other => panic!(
            "expected Control result, got {}",
            serde_json::to_string(&other).unwrap_or_default()
        ),
    };

    // 3. Open WebSocket operator stream, subscribe, receive real JPEG frame, resize, and send rapid clicks + typing!
    let mut stream =
        sessions
            .clone()
            .open_operator_stream(0, Some(network.clone()), fake_ip_ranges.clone());

    stream
        .tx
        .send(BrowserStreamClientMessage::Subscribe {
            page_id: page_id.clone(),
            control_id: Some(control_id.clone()),
            max_width: Some(800),
            max_height: Some(600),
            quality: Some(65),
            every_nth_frame: Some(1),
        })
        .await
        .expect("send subscribe");

    // Verify we receive at least one Meta and one non-empty JPEG Frame.
    let mut got_frame = false;
    let mut got_meta = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
    while tokio::time::Instant::now() < deadline && !(got_frame && got_meta) {
        match tokio::time::timeout(Duration::from_secs(2), stream.rx.recv()).await {
            Ok(Some(BrowserStreamServerEvent::Frame {
                jpeg_bytes,
                width,
                height,
                ..
            })) => {
                assert!(!jpeg_bytes.is_empty(), "frame JPEG must be non-empty");
                assert!(width > 0 && height > 0);
                got_frame = true;
            }
            Ok(Some(BrowserStreamServerEvent::Meta { page_id: pid, .. })) => {
                assert_eq!(pid, page_id);
                got_meta = true;
            }
            Ok(Some(BrowserStreamServerEvent::Error { message })) => {
                panic!("unexpected stream error on subscribe: {message}");
            }
            _ => {}
        }
    }
    assert!(got_frame, "must receive at least one live JPEG frame");
    assert!(got_meta, "must receive stream metadata");

    // Resize viewport to 800x600 so our fixed button/input coordinates are exact.
    stream
        .tx
        .send(BrowserStreamClientMessage::Resize {
            page_id: page_id.clone(),
            width: 800,
            height: 600,
        })
        .await
        .expect("send resize");
    tokio::time::sleep(Duration::from_millis(250)).await;

    // Rapidly click the button 8 times (spawning 8 Web Workers and aborting in-flight fetches!).
    for _ in 0..8 {
        stream
            .tx
            .send(BrowserStreamClientMessage::Input {
                page_id: page_id.clone(),
                control_id: control_id.clone(),
                events: vec![
                    BrowserInput::Pointer {
                        action: PointerAction::Down,
                        x: 100.0 / 800.0,
                        y: 50.0 / 600.0,
                        button: PointerButton::Left,
                        buttons: 1,
                        clicks: 1,
                        modifiers: 0,
                    },
                    BrowserInput::Pointer {
                        action: PointerAction::Up,
                        x: 100.0 / 800.0,
                        y: 50.0 / 600.0,
                        button: PointerButton::Left,
                        buttons: 0,
                        clicks: 1,
                        modifiers: 0,
                    },
                ],
            })
            .await
            .expect("send rapid click");
    }

    // Click the text input box (left=0..300, top=140..200) and type text (triggers input fetch + worker!).
    stream
        .tx
        .send(BrowserStreamClientMessage::Input {
            page_id: page_id.clone(),
            control_id: control_id.clone(),
            events: vec![
                BrowserInput::Pointer {
                    action: PointerAction::Down,
                    x: 100.0 / 800.0,
                    y: 165.0 / 600.0,
                    button: PointerButton::Left,
                    buttons: 1,
                    clicks: 1,
                    modifiers: 0,
                },
                BrowserInput::Pointer {
                    action: PointerAction::Up,
                    x: 100.0 / 800.0,
                    y: 165.0 / 600.0,
                    button: PointerButton::Left,
                    buttons: 0,
                    clicks: 1,
                    modifiers: 0,
                },
            ],
        })
        .await
        .expect("focus text input");

    for chunk in ["hello ", "agena ", "e2e"] {
        stream
            .tx
            .send(BrowserStreamClientMessage::Input {
                page_id: page_id.clone(),
                control_id: control_id.clone(),
                events: vec![BrowserInput::Text {
                    text: chunk.to_owned(),
                }],
            })
            .await
            .expect("send text input");
    }

    // Drain stream briefly and let input worker complete all clicks + typing.
    tokio::time::sleep(Duration::from_millis(900)).await;
    drop(stream);

    // 4. Verify tab is STILL ALIVE, clicks registered, and typed text is in the input!
    let page = sessions
        .pages
        .lock()
        .await
        .get(&page_id)
        .cloned()
        .expect("tab must still be alive after rapid clicks, typing, and Web Workers");
    assert!(!page.driver.is_closed(), "tab driver must not be closed");
    let clicks = page
        .driver
        .evaluate("window.__clicks")
        .await
        .expect("evaluate __clicks");
    assert!(
        clicks.as_i64().unwrap_or(0) >= 6,
        "expected rapid clicks to be delivered, got {clicks}"
    );
    let typed = page
        .driver
        .evaluate("document.getElementById('box').value")
        .await
        .expect("evaluate input value");
    assert_eq!(typed.as_str(), Some("hello agena e2e"));

    // 5. Return control to AI and verify URL + title are preserved (NOT reset to about:blank!).
    sessions
        .operator_command(
            0,
            BrowserControlCommand::ReturnControl {
                control_id: control_id.clone(),
                page_id: Some(page_id.clone()),
            },
            Some(network.clone()),
            host.clone(),
            &fake_ip_ranges,
        )
        .await
        .expect("return control must succeed even with broken iframe");

    let overview = sessions
        .operator_command(
            0,
            BrowserControlCommand::ListAll,
            Some(network.clone()),
            host.clone(),
            &fake_ip_ranges,
        )
        .await
        .expect("list all");
    match overview {
        BrowserControlResult::Overview { contexts, .. } => {
            let ctx = contexts
                .iter()
                .find(|c| c.context_id == context_id)
                .expect("context present");
            assert!(ctx.keep_alive, "context keep_alive should be true");
            let tab = ctx
                .tabs
                .iter()
                .find(|t| t.page_id == page_id)
                .expect("tab present after return_control");
            assert!(
                tab.url.starts_with(&base_url),
                "tab URL must be preserved after return_control, got {:?}",
                tab.url
            );
            assert!(
                !tab.title.is_empty(),
                "tab title must be non-empty, got {:?}",
                tab.title
            );
        }
        other => panic!(
            "expected Overview, got {}",
            serde_json::to_string(&other).unwrap_or_default()
        ),
    }

    // 6. Toggle tab keep_alive and verify in ListAll.
    sessions
        .operator_command(
            0,
            BrowserControlCommand::SetTabKeepAlive {
                page_id: page_id.clone(),
                keep_alive: true,
            },
            Some(network.clone()),
            host.clone(),
            &fake_ip_ranges,
        )
        .await
        .expect("set tab keep_alive");

    // 7. Navigate main frame to an unreachable URL (landing on chrome-error://chromewebdata/),
    //    then verify operator can still TakeControl + Navigate to /page2 + ReturnControl cleanly!
    let _ = sessions
        .operator_command(
            0,
            BrowserControlCommand::Navigate {
                page_id: page_id.clone(),
                url: "http://127.0.0.1:1/fail".to_owned(),
                control_id: None,
            },
            Some(network.clone()),
            host.clone(),
            &fake_ip_ranges,
        )
        .await;
    tokio::time::sleep(Duration::from_millis(400)).await;

    let taken2 = sessions
        .operator_command(
            0,
            BrowserControlCommand::TakeControl {
                page_id: Some(page_id.clone()),
            },
            Some(network.clone()),
            host.clone(),
            &fake_ip_ranges,
        )
        .await
        .expect("take control on chrome-error:// main document must succeed");
    let control_id2 = match taken2 {
        BrowserControlResult::Control { control_id, .. } => control_id,
        other => panic!(
            "expected Control result, got {}",
            serde_json::to_string(&other).unwrap_or_default()
        ),
    };

    sessions
        .operator_command(
            0,
            BrowserControlCommand::Navigate {
                page_id: page_id.clone(),
                url: format!("{base_url}/page2"),
                control_id: Some(control_id2.clone()),
            },
            Some(network.clone()),
            host.clone(),
            &fake_ip_ranges,
        )
        .await
        .expect("navigate away from chrome-error:// to /page2 must succeed");

    sessions
        .operator_command(
            0,
            BrowserControlCommand::ReturnControl {
                control_id: control_id2,
                page_id: Some(page_id.clone()),
            },
            Some(network.clone()),
            host.clone(),
            &fake_ip_ranges,
        )
        .await
        .expect("return control after recovery");

    // 8. Clean up tab and context.
    sessions
        .operator_command(
            0,
            BrowserControlCommand::CloseTab {
                page_id: page_id.clone(),
            },
            Some(network.clone()),
            host.clone(),
            &fake_ip_ranges,
        )
        .await
        .expect("close tab");
    sessions
        .operator_command(
            0,
            BrowserControlCommand::CloseContext {
                context_id: context_id.clone(),
            },
            Some(network.clone()),
            host.clone(),
            &fake_ip_ranges,
        )
        .await
        .expect("close context");

    server_handle.abort();
    let _ = std::fs::remove_dir_all(&temp_dir);
}

struct BlockPathNetwork {
    blocked_substr: &'static str,
}

#[async_trait]
impl BrowserNetworkAuthority for BlockPathNetwork {
    async fn require(&self, target: &str, _addresses: &[SocketAddr]) -> SdkResult<()> {
        if target.contains(self.blocked_substr) {
            return Err(PluginError::from_kind(
                agena_plugin_host::sdk::PluginErrorKind::PolicyDenied,
                format!("blocked test path: {target}"),
            ));
        }
        Ok(())
    }
}

fn unique_temp_dir(prefix: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!(
        "agena-browser-e2e-{prefix}-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ))
}

async fn create_e2e_context(
    sessions: &Arc<BrowserSessions>,
    name: &str,
    network: &Arc<dyn BrowserNetworkAuthority>,
    host: &Arc<dyn HostClient>,
    fake_ip_ranges: &[String],
) -> String {
    sessions
        .operator_command(
            0,
            BrowserControlCommand::CreateContext {
                name: name.to_owned(),
                persistent: true,
                keep_alive: true,
            },
            Some(network.clone()),
            host.clone(),
            fake_ip_ranges,
        )
        .await
        .expect("create context");
    let overview = sessions
        .operator_command(
            0,
            BrowserControlCommand::ListAll,
            Some(network.clone()),
            host.clone(),
            fake_ip_ranges,
        )
        .await
        .expect("list all contexts");
    match overview {
        BrowserControlResult::Overview { contexts, .. } => {
            contexts
                .into_iter()
                .find(|ctx| ctx.name.as_deref() == Some(name))
                .expect("created context must appear in overview")
                .context_id
        }
        other => panic!(
            "expected Overview, got {}",
            serde_json::to_string(&other).unwrap_or_default()
        ),
    }
}

#[tokio::test]
async fn real_chrome_e2e_multi_tab_stream_switch_blocked_subresource_and_input_backpressure() {
    if !chrome_available() {
        eprintln!("skipping real_chrome_e2e test: no Chrome binary found on host");
        return;
    }

    let (addr, server_handle) = spawn_test_http_server().await;
    let base_url = format!("http://{addr}");
    let temp_dir = unique_temp_dir("multitab");
    let host: Arc<dyn HostClient> = Arc::new(AllowAllHost);
    let network: Arc<dyn BrowserNetworkAuthority> = Arc::new(BlockPathNetwork {
        blocked_substr: "/blocked",
    });
    let sessions = Arc::new(BrowserSessions::with_activity_host_and_storage(
        host.clone(),
        Some(temp_dir.clone()),
    ));
    sessions.set_chrome_options(
        ChromeOptions::new(None, 15, 120, ChromeSandbox::Required).with_mxc_sandbox(false),
    );
    let _lease = sessions.attach_plugin().await;
    let fake_ip_ranges = vec!["__test_allow_loopback__".to_owned()];

    let context_id = create_e2e_context(
        &sessions,
        "Stress Context",
        &network,
        &host,
        &fake_ip_ranges,
    )
    .await;

    // Open two tabs in the same context: tab1 on /stress (fires blocked + aborted fetches), tab2 on /page2.
    let tab1 = match sessions
        .operator_command(
            0,
            BrowserControlCommand::OpenTab {
                context_id: context_id.clone(),
                url: Some(format!("{base_url}/stress")),
            },
            Some(network.clone()),
            host.clone(),
            &fake_ip_ranges,
        )
        .await
        .expect("open tab1")
    {
        BrowserControlResult::TabOpened { page_id, .. } => page_id,
        other => panic!(
            "expected TabOpened, got {}",
            serde_json::to_string(&other).unwrap_or_default()
        ),
    };
    let tab2 = match sessions
        .operator_command(
            0,
            BrowserControlCommand::OpenTab {
                context_id: context_id.clone(),
                url: Some(format!("{base_url}/page2")),
            },
            Some(network.clone()),
            host.clone(),
            &fake_ip_ranges,
        )
        .await
        .expect("open tab2")
    {
        BrowserControlResult::TabOpened { page_id, .. } => page_id,
        other => panic!(
            "expected TabOpened, got {}",
            serde_json::to_string(&other).unwrap_or_default()
        ),
    };
    tokio::time::sleep(Duration::from_millis(600)).await;

    let control_id = match sessions
        .operator_command(
            0,
            BrowserControlCommand::TakeControl {
                page_id: Some(tab1.clone()),
            },
            Some(network.clone()),
            host.clone(),
            &fake_ip_ranges,
        )
        .await
        .expect("take control with srcdoc + chrome-error iframe")
    {
        BrowserControlResult::Control { control_id } => control_id,
        other => panic!(
            "expected Control, got {}",
            serde_json::to_string(&other).unwrap_or_default()
        ),
    };

    let mut stream =
        sessions
            .clone()
            .open_operator_stream(0, Some(network.clone()), fake_ip_ranges.clone());
    stream
        .tx
        .send(BrowserStreamClientMessage::Subscribe {
            page_id: tab1.clone(),
            control_id: Some(control_id.clone()),
            max_width: Some(800),
            max_height: Some(600),
            quality: Some(60),
            every_nth_frame: Some(1),
        })
        .await
        .expect("subscribe tab1");
    let mut got_tab1_meta = false;
    let tab1_deadline = tokio::time::Instant::now() + Duration::from_secs(6);
    while tokio::time::Instant::now() < tab1_deadline && !got_tab1_meta {
        if let Ok(Some(BrowserStreamServerEvent::Meta { page_id, .. })) =
            tokio::time::timeout(Duration::from_secs(2), stream.rx.recv()).await
            && page_id == tab1
        {
            got_tab1_meta = true;
        }
    }
    assert!(got_tab1_meta, "must receive Meta for tab1 before input");
    stream
        .tx
        .send(BrowserStreamClientMessage::Resize {
            page_id: tab1.clone(),
            width: 800,
            height: 600,
        })
        .await
        .expect("resize tab1");
    tokio::time::sleep(Duration::from_millis(300)).await;

    // Flood 25 rapid mouse moves interleaved with 6 clicks (triggering policy-denied + aborted fetches)
    // and text typing. Input backpressure may coalesce/drop excess pure moves, MUST NOT drop clicks or text!
    for i in 0..25u32 {
        let _ = stream
            .tx
            .send(BrowserStreamClientMessage::Input {
                page_id: tab1.clone(),
                control_id: control_id.clone(),
                events: vec![BrowserInput::Pointer {
                    action: PointerAction::Move,
                    x: ((i % 20) as f64 * 10.0) / 800.0,
                    y: 250.0 / 600.0,
                    button: PointerButton::None,
                    buttons: 0,
                    clicks: 0,
                    modifiers: 0,
                }],
            })
            .await;
    }
    for _ in 0..6 {
        stream
            .tx
            .send(BrowserStreamClientMessage::Input {
                page_id: tab1.clone(),
                control_id: control_id.clone(),
                events: vec![
                    BrowserInput::Pointer {
                        action: PointerAction::Down,
                        x: 100.0 / 800.0,
                        y: 50.0 / 600.0,
                        button: PointerButton::Left,
                        buttons: 1,
                        clicks: 1,
                        modifiers: 0,
                    },
                    BrowserInput::Pointer {
                        action: PointerAction::Up,
                        x: 100.0 / 800.0,
                        y: 50.0 / 600.0,
                        button: PointerButton::Left,
                        buttons: 0,
                        clicks: 1,
                        modifiers: 0,
                    },
                ],
            })
            .await
            .expect("send stress click");
    }
    // Focus #sbox and type text.
    stream
        .tx
        .send(BrowserStreamClientMessage::Input {
            page_id: tab1.clone(),
            control_id: control_id.clone(),
            events: vec![
                BrowserInput::Pointer {
                    action: PointerAction::Down,
                    x: 100.0 / 800.0,
                    y: 165.0 / 600.0,
                    button: PointerButton::Left,
                    buttons: 1,
                    clicks: 1,
                    modifiers: 0,
                },
                BrowserInput::Pointer {
                    action: PointerAction::Up,
                    x: 100.0 / 800.0,
                    y: 165.0 / 600.0,
                    button: PointerButton::Left,
                    buttons: 0,
                    clicks: 1,
                    modifiers: 0,
                },
                BrowserInput::Text {
                    text: "stress-ok".to_owned(),
                },
            ],
        })
        .await
        .expect("focus & type stress box");

    tokio::time::sleep(Duration::from_millis(800)).await;

    // Verify tab1 survived all blocked/aborted fetches + rapid input and recorded clicks & text!
    let page1 = sessions
        .pages
        .lock()
        .await
        .get(&tab1)
        .cloned()
        .expect("tab1 must remain alive after blocked fetches & input storm");
    let eval = page1
        .driver
        .evaluate(
            "JSON.stringify({ clicks: window.__stressClicks, blocked: window.__blockedErrors, val: document.getElementById('sbox').value })"
        )
        .await
        .expect("evaluate stress state");
    let parsed: serde_json::Value = serde_json::from_str(eval.as_str().unwrap_or("{}")).unwrap();
    assert!(
        parsed["clicks"].as_u64().unwrap_or(0) >= 5,
        "expected >=5 stress clicks, got {parsed}"
    );
    assert!(
        parsed["blocked"].as_u64().unwrap_or(0) >= 1,
        "expected blocked subresource fetches to fail cleanly, got {parsed}"
    );
    assert_eq!(parsed["val"].as_str(), Some("stress-ok"));

    // Switch stream subscription to tab2 and confirm we receive a valid Meta + Frame for tab2!
    stream
        .tx
        .send(BrowserStreamClientMessage::Subscribe {
            page_id: tab2.clone(),
            control_id: Some(control_id.clone()),
            max_width: Some(640),
            max_height: Some(480),
            quality: Some(60),
            every_nth_frame: Some(1),
        })
        .await
        .expect("switch subscribe to tab2");

    let mut got_tab2_meta = false;
    let mut got_tab2_frame = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
    while tokio::time::Instant::now() < deadline && !(got_tab2_meta && got_tab2_frame) {
        if let Ok(Some(ev)) = tokio::time::timeout(Duration::from_secs(2), stream.rx.recv()).await {
            match ev {
                BrowserStreamServerEvent::Meta { page_id, .. } if page_id == tab2 => {
                    got_tab2_meta = true;
                }
                BrowserStreamServerEvent::Frame { jpeg_bytes, .. }
                    if got_tab2_meta && !jpeg_bytes.is_empty() =>
                {
                    got_tab2_frame = true;
                }
                BrowserStreamServerEvent::Error { message } => {
                    panic!("unexpected stream error switching to tab2: {message}");
                }
                _ => {}
            }
        }
    }
    assert!(
        got_tab2_meta,
        "must receive Meta for tab2 after stream switch"
    );
    assert!(
        got_tab2_frame,
        "must receive Frame for tab2 after stream switch"
    );
    drop(stream);

    sessions
        .operator_command(
            0,
            BrowserControlCommand::ReturnControl {
                control_id,
                page_id: Some(tab1.clone()),
            },
            Some(network.clone()),
            host.clone(),
            &fake_ip_ranges,
        )
        .await
        .expect("return control");

    sessions
        .operator_command(
            0,
            BrowserControlCommand::CloseContext { context_id },
            Some(network.clone()),
            host.clone(),
            &fake_ip_ranges,
        )
        .await
        .expect("close stress context");

    server_handle.abort();
    let _ = std::fs::remove_dir_all(&temp_dir);
}

#[tokio::test]
async fn real_chrome_e2e_js_dialog_and_history_navigation_with_chrome_error() {
    if !chrome_available() {
        eprintln!("skipping real_chrome_e2e test: no Chrome binary found on host");
        return;
    }

    let (addr, server_handle) = spawn_test_http_server().await;
    let base_url = format!("http://{addr}");
    let temp_dir = unique_temp_dir("dialog-nav");
    let host: Arc<dyn HostClient> = Arc::new(AllowAllHost);
    let network: Arc<dyn BrowserNetworkAuthority> = Arc::new(AllowAllHost);
    let sessions = Arc::new(BrowserSessions::with_activity_host_and_storage(
        host.clone(),
        Some(temp_dir.clone()),
    ));
    sessions.set_chrome_options(
        ChromeOptions::new(None, 15, 120, ChromeSandbox::Required).with_mxc_sandbox(false),
    );
    let _lease = sessions.attach_plugin().await;
    let fake_ip_ranges = vec!["__test_allow_loopback__".to_owned()];

    let context_id = create_e2e_context(
        &sessions,
        "Dialog Context",
        &network,
        &host,
        &fake_ip_ranges,
    )
    .await;

    let page_id = match sessions
        .operator_command(
            0,
            BrowserControlCommand::OpenTab {
                context_id: context_id.clone(),
                url: Some(format!("{base_url}/dialog")),
            },
            Some(network.clone()),
            host.clone(),
            &fake_ip_ranges,
        )
        .await
        .expect("open dialog tab")
    {
        BrowserControlResult::TabOpened { page_id, .. } => page_id,
        other => panic!(
            "expected TabOpened, got {}",
            serde_json::to_string(&other).unwrap_or_default()
        ),
    };
    tokio::time::sleep(Duration::from_millis(400)).await;

    let control_id = match sessions
        .operator_command(
            0,
            BrowserControlCommand::TakeControl {
                page_id: Some(page_id.clone()),
            },
            Some(network.clone()),
            host.clone(),
            &fake_ip_ranges,
        )
        .await
        .expect("take control on dialog page")
    {
        BrowserControlResult::Control { control_id } => control_id,
        other => panic!(
            "expected Control, got {}",
            serde_json::to_string(&other).unwrap_or_default()
        ),
    };

    let mut stream =
        sessions
            .clone()
            .open_operator_stream(0, Some(network.clone()), fake_ip_ranges.clone());
    stream
        .tx
        .send(BrowserStreamClientMessage::Subscribe {
            page_id: page_id.clone(),
            control_id: Some(control_id.clone()),
            max_width: Some(800),
            max_height: Some(600),
            quality: Some(60),
            every_nth_frame: Some(1),
        })
        .await
        .expect("subscribe dialog page");
    stream
        .tx
        .send(BrowserStreamClientMessage::Resize {
            page_id: page_id.clone(),
            width: 800,
            height: 600,
        })
        .await
        .expect("resize dialog page");
    tokio::time::sleep(Duration::from_millis(250)).await;

    // Click button to trigger window.confirm('Proceed with E2E?').
    stream
        .tx
        .send(BrowserStreamClientMessage::Input {
            page_id: page_id.clone(),
            control_id: control_id.clone(),
            events: vec![
                BrowserInput::Pointer {
                    action: PointerAction::Down,
                    x: 100.0 / 800.0,
                    y: 50.0 / 600.0,
                    button: PointerButton::Left,
                    buttons: 1,
                    clicks: 1,
                    modifiers: 0,
                },
                BrowserInput::Pointer {
                    action: PointerAction::Up,
                    x: 100.0 / 800.0,
                    y: 50.0 / 600.0,
                    button: PointerButton::Left,
                    buttons: 0,
                    clicks: 1,
                    modifiers: 0,
                },
            ],
        })
        .await
        .expect("click confirm button");

    // Wait for dialog metadata event, then accept the confirm dialog via BrowserInput::Dialog.
    let mut saw_dialog = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
    while tokio::time::Instant::now() < deadline && !saw_dialog {
        if let Ok(Some(BrowserStreamServerEvent::Meta {
            dialog: Some(dlg), ..
        })) = tokio::time::timeout(Duration::from_millis(800), stream.rx.recv()).await
        {
            assert!(
                dlg.message.contains("Proceed with E2E?"),
                "unexpected dialog: {dlg:?}"
            );
            saw_dialog = true;
        }
    }
    assert!(saw_dialog, "stream must surface JS confirm dialog metadata");

    stream
        .tx
        .send(BrowserStreamClientMessage::Input {
            page_id: page_id.clone(),
            control_id: control_id.clone(),
            events: vec![BrowserInput::Dialog {
                accept: true,
                text: None,
            }],
        })
        .await
        .expect("accept confirm dialog");
    tokio::time::sleep(Duration::from_millis(400)).await;
    drop(stream);

    // Verify confirm() returned true in the page DOM.
    let page = sessions
        .pages
        .lock()
        .await
        .get(&page_id)
        .cloned()
        .expect("dialog page alive");
    let confirmed = page
        .driver
        .evaluate("window.__confirmResult")
        .await
        .expect("eval confirm result");
    assert_eq!(confirmed, serde_json::Value::Bool(true));

    // Navigate to /page2, then Back -> /dialog, then Forward -> /page2, then Reload.
    sessions
        .operator_command(
            0,
            BrowserControlCommand::Navigate {
                page_id: page_id.clone(),
                url: format!("{base_url}/page2"),
                control_id: Some(control_id.clone()),
            },
            Some(network.clone()),
            host.clone(),
            &fake_ip_ranges,
        )
        .await
        .expect("navigate to /page2");
    tokio::time::sleep(Duration::from_millis(300)).await;

    sessions
        .operator_command(
            0,
            BrowserControlCommand::Back {
                page_id: page_id.clone(),
                control_id: Some(control_id.clone()),
            },
            Some(network.clone()),
            host.clone(),
            &fake_ip_ranges,
        )
        .await
        .expect("navigate back");
    tokio::time::sleep(Duration::from_millis(400)).await;
    let url_after_back = page
        .driver
        .document(None)
        .await
        .expect("doc after back")
        .url;
    assert!(
        url_after_back.ends_with("/dialog"),
        "expected /dialog after Back, got {url_after_back}"
    );

    sessions
        .operator_command(
            0,
            BrowserControlCommand::Forward {
                page_id: page_id.clone(),
                control_id: Some(control_id.clone()),
            },
            Some(network.clone()),
            host.clone(),
            &fake_ip_ranges,
        )
        .await
        .expect("navigate forward");
    tokio::time::sleep(Duration::from_millis(400)).await;
    let url_after_fwd = page
        .driver
        .document(None)
        .await
        .expect("doc after forward")
        .url;
    assert!(
        url_after_fwd.ends_with("/page2"),
        "expected /page2 after Forward, got {url_after_fwd}"
    );

    sessions
        .operator_command(
            0,
            BrowserControlCommand::Reload {
                page_id: page_id.clone(),
                control_id: Some(control_id.clone()),
            },
            Some(network.clone()),
            host.clone(),
            &fake_ip_ranges,
        )
        .await
        .expect("reload /page2");

    // Verify require_document_access directly accepts chrome-error://, data:, and blob: documents
    // (used by browser.screenshot, browser.content, browser.act, and frame inspection).
    let chrome_err_doc = crate::driver::Document::from_frame(
        &serde_json::json!({
            "id": "f-err",
            "url": crate::driver::CHROME_ERROR_DOCUMENT,
            "loaderId": "l-err"
        }),
        None,
    )
    .unwrap();
    let data_doc = crate::driver::Document::from_frame(
        &serde_json::json!({
            "id": "f-data",
            "url": "data:text/html,<h1>hi</h1>",
            "securityOrigin": "null",
            "loaderId": "l-data"
        }),
        Some("f-main"),
    )
    .unwrap();
    let blob_doc = crate::driver::Document::from_frame(
        &serde_json::json!({
            "id": "f-blob",
            "url": "blob:null/12345",
            "securityOrigin": "null",
            "loaderId": "l-blob"
        }),
        Some("f-main"),
    )
    .unwrap();
    let plugin = crate::BrowserPlugin::new();
    plugin
        .require_document_access(&page, &chrome_err_doc)
        .await
        .expect("require_document_access must allow chrome-error://");
    plugin
        .require_document_access(&page, &data_doc)
        .await
        .expect("require_document_access must allow data: iframe");
    plugin
        .require_document_access(&page, &blob_doc)
        .await
        .expect("require_document_access must allow blob: iframe");

    sessions
        .operator_command(
            0,
            BrowserControlCommand::ReturnControl {
                control_id,
                page_id: Some(page_id.clone()),
            },
            Some(network.clone()),
            host.clone(),
            &fake_ip_ranges,
        )
        .await
        .expect("return control");

    sessions
        .operator_command(
            0,
            BrowserControlCommand::CloseContext { context_id },
            Some(network.clone()),
            host.clone(),
            &fake_ip_ranges,
        )
        .await
        .expect("close dialog context");

    server_handle.abort();
    let _ = std::fs::remove_dir_all(&temp_dir);
}

#[tokio::test]
async fn real_chrome_e2e_preview_mode_reload_back_forward_without_takeover() {
    if !chrome_available() {
        eprintln!("skipping real_chrome_e2e test: no Chrome binary found on host");
        return;
    }

    let (addr, server_handle) = spawn_test_http_server().await;
    let base_url = format!("http://{addr}");
    let temp_dir = unique_temp_dir("preview-reload-nav");
    let host: Arc<dyn HostClient> = Arc::new(AllowAllHost);
    let network: Arc<dyn BrowserNetworkAuthority> = Arc::new(AllowAllHost);
    let sessions = Arc::new(BrowserSessions::with_activity_host_and_storage(
        host.clone(),
        Some(temp_dir.clone()),
    ));
    sessions.set_chrome_options(
        ChromeOptions::new(None, 15, 120, ChromeSandbox::Required).with_mxc_sandbox(false),
    );
    let _lease = sessions.attach_plugin().await;
    let fake_ip_ranges = vec!["__test_allow_loopback__".to_owned()];

    let context_id = create_e2e_context(
        &sessions,
        "Preview Reload Context",
        &network,
        &host,
        &fake_ip_ranges,
    )
    .await;

    let page_id = match sessions
        .operator_command(
            0,
            BrowserControlCommand::OpenTab {
                context_id: context_id.clone(),
                url: Some(format!("{base_url}/page2")),
            },
            Some(network.clone()),
            host.clone(),
            &fake_ip_ranges,
        )
        .await
        .expect("open /page2 in preview mode")
    {
        BrowserControlResult::TabOpened { page_id, .. } => page_id,
        other => panic!(
            "expected TabOpened, got {}",
            serde_json::to_string(&other).unwrap_or_default()
        ),
    };

    let page = sessions
        .pages
        .lock()
        .await
        .get(&page_id)
        .cloned()
        .expect("preview page alive");

    // Navigate to /dialog without TakeControl (control_id: None).
    sessions
        .operator_command(
            0,
            BrowserControlCommand::Navigate {
                page_id: page_id.clone(),
                url: format!("{base_url}/dialog"),
                control_id: None,
            },
            Some(network.clone()),
            host.clone(),
            &fake_ip_ranges,
        )
        .await
        .expect("navigate to /dialog in preview mode");

    // Reload without TakeControl must settle under human authorization and never hit ERR_BLOCKED_BY_CLIENT.
    sessions
        .operator_command(
            0,
            BrowserControlCommand::Reload {
                page_id: page_id.clone(),
                control_id: None,
            },
            Some(network.clone()),
            host.clone(),
            &fake_ip_ranges,
        )
        .await
        .expect("reload /dialog in preview mode");
    let url_after_reload = page
        .driver
        .document(None)
        .await
        .expect("doc after preview reload")
        .url;
    assert!(
        url_after_reload.ends_with("/dialog"),
        "expected /dialog after preview Reload (not chrome-error://), got {url_after_reload}"
    );
    assert_eq!(page.activity.lock().await.url, format!("{base_url}/dialog"));

    // Back without TakeControl must settle and update activity URL to /page2.
    sessions
        .operator_command(
            0,
            BrowserControlCommand::Back {
                page_id: page_id.clone(),
                control_id: None,
            },
            Some(network.clone()),
            host.clone(),
            &fake_ip_ranges,
        )
        .await
        .expect("back to /page2 in preview mode");
    let url_after_back = page
        .driver
        .document(None)
        .await
        .expect("doc after preview back")
        .url;
    assert!(
        url_after_back.ends_with("/page2"),
        "expected /page2 after preview Back (not chrome-error://), got {url_after_back}"
    );
    assert_eq!(page.activity.lock().await.url, format!("{base_url}/page2"));

    // Forward without TakeControl must settle and update activity URL back to /dialog.
    sessions
        .operator_command(
            0,
            BrowserControlCommand::Forward {
                page_id: page_id.clone(),
                control_id: None,
            },
            Some(network.clone()),
            host.clone(),
            &fake_ip_ranges,
        )
        .await
        .expect("forward to /dialog in preview mode");
    let url_after_fwd = page
        .driver
        .document(None)
        .await
        .expect("doc after preview forward")
        .url;
    assert!(
        url_after_fwd.ends_with("/dialog"),
        "expected /dialog after preview Forward (not chrome-error://), got {url_after_fwd}"
    );
    assert_eq!(page.activity.lock().await.url, format!("{base_url}/dialog"));

    sessions
        .operator_command(
            0,
            BrowserControlCommand::CloseContext { context_id },
            Some(network.clone()),
            host.clone(),
            &fake_ip_ranges,
        )
        .await
        .expect("close preview reload context");

    server_handle.abort();
    let _ = std::fs::remove_dir_all(&temp_dir);
}

#[tokio::test]
async fn real_chrome_e2e_global_takeover_spans_all_contexts_and_returns_when_tabs_close() {
    if !chrome_available() {
        eprintln!("skipping real_chrome_e2e test: no Chrome binary found on host");
        return;
    }

    let (addr, server_handle) = spawn_test_http_server().await;
    let base_url = format!("http://{addr}");
    let temp_dir = unique_temp_dir("global-multi-context");
    let host: Arc<dyn HostClient> = Arc::new(AllowAllHost);
    let network: Arc<dyn BrowserNetworkAuthority> = Arc::new(AllowAllHost);
    let sessions = Arc::new(BrowserSessions::with_activity_host_and_storage(
        host.clone(),
        Some(temp_dir.clone()),
    ));
    sessions.set_chrome_options(
        ChromeOptions::new(None, 15, 120, ChromeSandbox::Required).with_mxc_sandbox(false),
    );
    let _lease = sessions.attach_plugin().await;
    let fake_ip_ranges = vec!["__test_allow_loopback__".to_owned()];

    // Mirror the real scenario: Context A has open tabs; Context B is saved with 0 tabs.
    let ctx_a = create_e2e_context(&sessions, "Context A", &network, &host, &fake_ip_ranges).await;
    let ctx_b = create_e2e_context(&sessions, "Context B", &network, &host, &fake_ip_ranges).await;

    let tab_a1 = match sessions
        .operator_command(
            0,
            BrowserControlCommand::OpenTab {
                context_id: ctx_a.clone(),
                url: Some(format!("{base_url}/page2")),
            },
            Some(network.clone()),
            host.clone(),
            &fake_ip_ranges,
        )
        .await
        .expect("open tab_a1")
    {
        BrowserControlResult::TabOpened { page_id, .. } => page_id,
        other => panic!("expected TabOpened, got {}", serde_json::to_string(&other).unwrap()),
    };
    let tab_a2 = match sessions
        .operator_command(
            0,
            BrowserControlCommand::OpenTab {
                context_id: ctx_a.clone(),
                url: Some(format!("{base_url}/dialog")),
            },
            Some(network.clone()),
            host.clone(),
            &fake_ip_ranges,
        )
        .await
        .expect("open tab_a2")
    {
        BrowserControlResult::TabOpened { page_id, .. } => page_id,
        other => panic!("expected TabOpened, got {}", serde_json::to_string(&other).unwrap()),
    };

    // Take global control without specifying any tab.
    let control_id = match sessions
        .operator_command(
            0,
            BrowserControlCommand::TakeControl { page_id: None },
            Some(network.clone()),
            host.clone(),
            &fake_ip_ranges,
        )
        .await
        .expect("global take_control without page_id must succeed")
    {
        BrowserControlResult::Control { control_id } => control_id,
        other => panic!("expected Control, got {}", serde_json::to_string(&other).unwrap()),
    };

    // Both contexts must report human_control = true and AI access must be blocked.
    match sessions
        .operator_command(0, BrowserControlCommand::ListAll, None, host.clone(), &fake_ip_ranges)
        .await
        .expect("list all under global takeover")
    {
        BrowserControlResult::Overview {
            contexts,
            human_control,
            ..
        } => {
            assert!(human_control);
            for cid in [&ctx_a, &ctx_b] {
                let ctx = contexts.iter().find(|c| &c.context_id == cid).expect("context present");
                assert!(ctx.human_control, "context {cid} must be under global human control");
            }
        }
        other => panic!("expected Overview, got {}", serde_json::to_string(&other).unwrap()),
    }
    assert!(sessions.agent_access(99).await.is_err());

    // Open a tab in the previously idle Context B DURING global takeover and navigate it under the same control_id.
    let tab_b1 = match sessions
        .operator_command(
            0,
            BrowserControlCommand::OpenTab {
                context_id: ctx_b.clone(),
                url: Some(format!("{base_url}/page2")),
            },
            Some(network.clone()),
            host.clone(),
            &fake_ip_ranges,
        )
        .await
        .expect("open tab in Context B during global takeover")
    {
        BrowserControlResult::TabOpened { page_id, .. } => page_id,
        other => panic!("expected TabOpened, got {}", serde_json::to_string(&other).unwrap()),
    };
    sessions
        .operator_command(
            0,
            BrowserControlCommand::Navigate {
                page_id: tab_b1.clone(),
                url: format!("{base_url}/dialog"),
                control_id: Some(control_id.clone()),
            },
            Some(network.clone()),
            host.clone(),
            &fake_ip_ranges,
        )
        .await
        .expect("navigate tab in Context B under global control_id");
    sessions
        .operator_command(
            0,
            BrowserControlCommand::Navigate {
                page_id: tab_a1.clone(),
                url: format!("{base_url}/"),
                control_id: Some(control_id.clone()),
            },
            Some(network.clone()),
            host.clone(),
            &fake_ip_ranges,
        )
        .await
        .expect("navigate tab in Context A under the same global control_id");

    // Close the tab in Context B (0 tabs left in Context B), close Context B, and close tab_a2.
    sessions
        .operator_command(
            0,
            BrowserControlCommand::CloseTab { page_id: tab_b1 },
            Some(network.clone()),
            host.clone(),
            &fake_ip_ranges,
        )
        .await
        .expect("close tab_b1 during takeover");
    sessions
        .operator_command(
            0,
            BrowserControlCommand::CloseContext {
                context_id: ctx_b.clone(),
            },
            Some(network.clone()),
            host.clone(),
            &fake_ip_ranges,
        )
        .await
        .expect("close Context B during global takeover");
    sessions
        .operator_command(
            0,
            BrowserControlCommand::CloseTab {
                page_id: tab_a2.clone(),
            },
            Some(network.clone()),
            host.clone(),
            &fake_ip_ranges,
        )
        .await
        .expect("close tab_a2 during takeover");

    // Return control passing the already-closed tab_a2: MUST SUCCEED and restore surviving tab_a1!
    sessions
        .operator_command(
            0,
            BrowserControlCommand::ReturnControl {
                control_id,
                page_id: Some(tab_a2),
            },
            Some(network.clone()),
            host.clone(),
            &fake_ip_ranges,
        )
        .await
        .expect("return_control must succeed even if passed a closed page_id");

    match sessions
        .operator_command(0, BrowserControlCommand::ListAll, None, host.clone(), &fake_ip_ranges)
        .await
        .expect("list all after return")
    {
        BrowserControlResult::Overview {
            contexts,
            human_control,
            ..
        } => {
            assert!(!human_control);
            assert!(contexts.iter().all(|c| !c.human_control));
            let a = contexts
                .iter()
                .find(|c| c.context_id == ctx_a)
                .expect("Context A present");
            let tab = a
                .tabs
                .iter()
                .find(|t| t.page_id == tab_a1)
                .expect("surviving tab_a1 present");
            assert!(tab.url.starts_with(&base_url));
        }
        other => panic!("expected Overview, got {}", serde_json::to_string(&other).unwrap()),
    }
    assert!(sessions.agent_access(99).await.is_ok());

    // Take control again, close ALL remaining tabs (0 open tabs total), and verify return_control still succeeds!
    let control_id2 = match sessions
        .operator_command(
            0,
            BrowserControlCommand::TakeControl { page_id: None },
            Some(network.clone()),
            host.clone(),
            &fake_ip_ranges,
        )
        .await
        .expect("second global take_control")
    {
        BrowserControlResult::Control { control_id } => control_id,
        other => panic!("expected Control, got {}", serde_json::to_string(&other).unwrap()),
    };
    sessions
        .operator_command(
            0,
            BrowserControlCommand::CloseTab { page_id: tab_a1 },
            Some(network.clone()),
            host.clone(),
            &fake_ip_ranges,
        )
        .await
        .expect("close last tab under global control");
    sessions
        .operator_command(
            0,
            BrowserControlCommand::ReturnControl {
                control_id: control_id2,
                page_id: None,
            },
            Some(network.clone()),
            host.clone(),
            &fake_ip_ranges,
        )
        .await
        .expect("return_control must succeed with zero open tabs");

    sessions
        .operator_command(
            0,
            BrowserControlCommand::CloseContext { context_id: ctx_a },
            Some(network.clone()),
            host.clone(),
            &fake_ip_ranges,
        )
        .await
        .expect("close Context A");

    server_handle.abort();
    let _ = std::fs::remove_dir_all(&temp_dir);
}
