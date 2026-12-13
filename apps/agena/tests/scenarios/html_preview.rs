//! Real-process integration tests for Agena's single-port HTML preview:
//! - L1 static directory leases (`POST /api/v1/workbench/preview/static/access`,
//!   renew, delete, `/_preview/{token}/{*path}` asset/Range serving, headers,
//!   path traversal/symlink/sensitive-file rejection, and `Origin: null` blocking).
//! - L2 remote single-port proxy fallback (`mode: "proxy-path"` when a remote
//!   `backendOrigin` requests session access without `AGENA_PREVIEW_ORIGIN`,
//!   proxying HTTP + WebSocket over `/_preview/{token}/` to a local loopback upstream).

use std::net::SocketAddr;
use std::time::Duration;

use agena_testkit::TestResult;
use anyhow::{Context, ensure};
use axum::{
    Router,
    extract::ws::{Message as AxumWsMessage, WebSocketUpgrade},
    response::Html,
    routing::{get, post},
};
use futures_util::{SinkExt, StreamExt};
use reqwest::{Method, StatusCode, header};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::{connect_async, tungstenite::Message as ClientWsMessage};
use url::Url;

use super::fixture;

fn header_str<'a>(headers: &'a header::HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|value| value.to_str().ok())
}

fn assert_sandbox_document_headers(headers: &header::HeaderMap, label: &str) -> TestResult {
    let csp = header_str(headers, "content-security-policy")
        .with_context(|| format!("{label}: missing Content-Security-Policy header"))?;
    let csp_lower = csp.to_ascii_lowercase();
    ensure!(
        csp_lower.contains("sandbox"),
        "{label}: CSP must contain sandbox directive, got: {csp}"
    );
    ensure!(
        !csp_lower.contains("allow-same-origin"),
        "{label}: CSP must NOT contain allow-same-origin, got: {csp}"
    );
    ensure!(
        header_str(headers, "x-content-type-options")
            .is_some_and(|v| v.eq_ignore_ascii_case("nosniff")),
        "{label}: expected X-Content-Type-Options: nosniff, got: {:?}",
        headers.get("x-content-type-options")
    );
    ensure!(
        header_str(headers, "referrer-policy")
            .is_some_and(|v| v.eq_ignore_ascii_case("no-referrer")),
        "{label}: expected Referrer-Policy: no-referrer, got: {:?}",
        headers.get("referrer-policy")
    );
    Ok(())
}

fn assert_subresource_cors_headers(headers: &header::HeaderMap, label: &str) -> TestResult {
    ensure!(
        header_str(headers, "access-control-allow-origin") == Some("*"),
        "{label}: expected Access-Control-Allow-Origin: *, got: {:?}",
        headers.get("access-control-allow-origin")
    );
    ensure!(
        header_str(headers, "cross-origin-resource-policy")
            .is_some_and(|v| v.eq_ignore_ascii_case("cross-origin")),
        "{label}: expected Cross-Origin-Resource-Policy: cross-origin, got: {:?}",
        headers.get("cross-origin-resource-policy")
    );
    Ok(())
}

fn extract_preview_path(raw_url: &str) -> anyhow::Result<String> {
    if raw_url.starts_with('/') {
        return Ok(raw_url.to_owned());
    }
    let parsed = Url::parse(raw_url).with_context(|| format!("invalid preview url: {raw_url}"))?;
    Ok(parsed.path().to_owned())
}

/// Send an unnormalized raw HTTP/1.1 GET request so `..` segments are preserved on the wire
/// rather than being collapsed by `reqwest::Url::join`.
async fn send_raw_get(base_url: &str, raw_path: &str) -> anyhow::Result<(u16, String)> {
    let parsed = Url::parse(base_url).context("parse server base_url")?;
    let host = parsed.host_str().context("server base_url host")?;
    let port = parsed
        .port_or_known_default()
        .context("server base_url port")?;
    let mut stream = TcpStream::connect((host, port))
        .await
        .context("connect raw TCP stream to Agena server")?;
    let request =
        format!("GET {raw_path} HTTP/1.1\r\nHost: {host}:{port}\r\nConnection: close\r\n\r\n");
    stream.write_all(request.as_bytes()).await?;
    let mut buf = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), stream.read_to_end(&mut buf))
        .await
        .context("timed out reading raw HTTP response")??;
    let text = String::from_utf8_lossy(&buf).into_owned();
    let status_line = text.lines().next().context("empty raw HTTP response")?;
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .context("missing HTTP status code")?
        .parse()
        .with_context(|| format!("invalid HTTP status line: {status_line}"))?;
    Ok((status, text))
}

async fn spawn_loopback_upstream() -> anyhow::Result<(SocketAddr, tokio::task::JoinHandle<()>)> {
    let app = Router::new()
        .route(
            "/",
            get(|| async { Html("<!doctype html><html><body>upstream-home</body></html>") }),
        )
        .route(
            "/api/ping",
            get(|| async { axum::Json(json!({"pong": true, "source": "loopback-upstream"})) }),
        )
        .route(
            "/auth/login",
            get(|| async {
                axum::response::Response::builder()
                    .status(axum::http::StatusCode::OK)
                    .header(
                        axum::http::header::SET_COOKIE,
                        "proxy_session_sid=workspace_42; Path=/; HttpOnly",
                    )
                    .body(axum::body::Body::from("ok"))
                    .unwrap()
            }),
        )
        .route(
            "/auth/whoami",
            get(|headers: axum::http::HeaderMap| async move {
                let cookie = headers
                    .get(axum::http::header::COOKIE)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_owned();
                axum::Json(json!({ "cookie": cookie }))
            }),
        )
        .route(
            "/ws",
            get(|ws: WebSocketUpgrade| async move {
                ws.on_upgrade(|mut socket| async move {
                    while let Some(Ok(msg)) = socket.recv().await {
                        match msg {
                            AxumWsMessage::Text(text) => {
                                let reply = format!("echo:{text}");
                                if socket
                                    .send(AxumWsMessage::Text(reply.into()))
                                    .await
                                    .is_err()
                                {
                                    break;
                                }
                            }
                            AxumWsMessage::Close(_) => break,
                            _ => {}
                        }
                    }
                })
            }),
        );

    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok((addr, handle))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn static_html_preview_serves_assets_ranges_headers_and_lifecycle() -> TestResult {
    fixture()
        .run(|case| async move {
            let html_body = "<!doctype html><html><head><link rel=\"stylesheet\" href=\"styles/app.css\"></head><body><h1>Preview</h1><script src=\"scripts/app.js\"></script></body></html>";
            let css_body = "body { color: #112233; }";
            let js_body = "console.log('preview-ready');";
            let svg_body = "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 10 10\"><circle cx=\"5\" cy=\"5\" r=\"4\"/></svg>";
            let bin_body = b"0123456789abcdef";

            case.seed_file("workspace/site/index.html", html_body.as_bytes())
                .await?;
            case.seed_file("workspace/site/styles/app.css", css_body.as_bytes())
                .await?;
            case.seed_file("workspace/site/scripts/app.js", js_body.as_bytes())
                .await?;
            case.seed_file("workspace/site/assets/logo.svg", svg_body.as_bytes())
                .await?;
            case.seed_file("workspace/site/assets/data.txt", bin_body.as_slice())
                .await?;

            let http = case.http().await;
            let anon = http.anonymous();
            let root_dir = case
                .workspace()
                .to_str()
                .context("workspace path must be UTF-8")?;

            let grant: Value = http
                .send_json(
                    Method::POST,
                    "/api/v1/workbench/preview/static/access",
                    &json!({
                        "rootDir": root_dir,
                        "entryPath": "site/index.html",
                        "workbenchOrigin": "http://127.0.0.1:5173",
                    }),
                )
                .await?
                .require_success()?
                .json()?;

            ensure!(
                grant["mode"] == "static-path",
                "expected mode=static-path, got: {grant}"
            );
            let token = grant["token"]
                .as_str()
                .filter(|t| !t.is_empty())
                .context("missing static preview token")?
                .to_owned();
            let url = grant["url"]
                .as_str()
                .context("missing static preview url")?
                .to_owned();
            let base_url = grant["baseUrl"]
                .as_str()
                .context("missing static preview baseUrl")?
                .to_owned();
            let initial_expires_at = grant["expiresAt"]
                .as_i64()
                .context("missing numeric expiresAt")?;
            ensure!(initial_expires_at > 0, "expected positive expiresAt: {grant}");
            ensure!(
                url == format!("/_preview/{token}/site/index.html"),
                "unexpected url: {url}"
            );
            ensure!(
                base_url == format!("/_preview/{token}/site/"),
                "unexpected baseUrl: {base_url}"
            );

            // 1. HTML entry document served anonymously with strict sandbox CSP headers.
            let html_resp = anon.get(&url).await?.require_success()?;
            let rendered_html = html_resp.text()?;
            ensure!(rendered_html.contains("<h1>Preview</h1>"));
            ensure!(rendered_html.contains("styles/app.css"));
            ensure!(rendered_html.contains("localStorage"));
            assert_sandbox_document_headers(&html_resp.headers, "HTML entry")?;

            // 2. SVG document also receives strict sandbox CSP + nosniff + no-referrer.
            let svg_resp = anon
                .get(&format!("{base_url}assets/logo.svg"))
                .await?
                .require_success()?;
            ensure!(svg_resp.text()? == svg_body);
            assert_sandbox_document_headers(&svg_resp.headers, "SVG asset")?;

            // 3. Relative CSS & JS subresources served with CORS/CORP for opaque-origin documents.
            let css_resp = anon
                .get(&format!("{base_url}styles/app.css"))
                .await?
                .require_success()?;
            ensure!(css_resp.text()? == css_body);
            assert_subresource_cors_headers(&css_resp.headers, "CSS subresource")?;

            let js_resp = anon
                .get(&format!("{base_url}scripts/app.js"))
                .await?
                .require_success()?;
            ensure!(js_resp.text()? == js_body);
            assert_subresource_cors_headers(&js_resp.headers, "JS subresource")?;

            // 4. HTTP Range request returns 206 Partial Content with exact byte slice + CORS/CORP.
            let range_req = anon
                .request(Method::GET, &format!("{base_url}assets/data.txt"))?
                .header(header::RANGE, "bytes=2-7");
            let range_resp = anon.execute(range_req).await?;
            ensure!(
                range_resp.status == StatusCode::PARTIAL_CONTENT,
                "expected 206 Partial Content, got {} ({})",
                range_resp.status,
                String::from_utf8_lossy(&range_resp.body)
            );
            ensure!(
                range_resp.body == b"234567",
                "unexpected range slice: {:?}",
                range_resp.body
            );
            let content_range = header_str(&range_resp.headers, "content-range")
                .context("missing Content-Range header on 206 response")?;
            ensure!(
                content_range.starts_with("bytes 2-7/"),
                "unexpected Content-Range: {content_range}"
            );
            assert_subresource_cors_headers(&range_resp.headers, "Range subresource")?;

            // 5. Renew lease extends or maintains expiresAt and keeps token active.
            let renewed: Value = http
                .send_json(
                    Method::POST,
                    &format!("/api/v1/workbench/preview/static/{token}/renew"),
                    &json!({}),
                )
                .await?
                .require_success()?
                .json()?;
            let renewed_expires_at = renewed["expiresAt"]
                .as_i64()
                .context("renew response missing expiresAt")?;
            ensure!(
                renewed_expires_at >= initial_expires_at,
                "renewed expiresAt ({renewed_expires_at}) < initial ({initial_expires_at})"
            );
            let still_ok = anon.get(&url).await?;
            ensure!(
                still_ok.status == StatusCode::OK,
                "renewed lease should remain accessible, got {}",
                still_ok.status
            );

            // 6. Revoke lease via DELETE and verify immediate 403 (never falls through).
            let deleted: Value = http
                .execute(http.request(
                    Method::DELETE,
                    &format!("/api/v1/workbench/preview/static/{token}"),
                )?)
                .await?
                .require_success()?
                .json()?;
            ensure!(deleted["ok"] == true, "expected ok=true, got: {deleted}");

            let revoked_resp = anon.get(&url).await?;
            ensure!(
                revoked_resp.status == StatusCode::FORBIDDEN,
                "revoked token must return 403, got {} ({})",
                revoked_resp.status,
                String::from_utf8_lossy(&revoked_resp.body)
            );
            ensure!(
                !String::from_utf8_lossy(&revoked_resp.body).contains("<h1>Preview</h1>"),
                "revoked preview leaked file content"
            );

            Ok(())
        })
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn static_html_preview_blocks_traversal_symlink_escape_sensitive_files_and_origin_null()
-> TestResult {
    fixture()
        .run(|case| async move {
            case.seed_file(
                "workspace/site/index.html",
                b"<!doctype html><html><body>ok</body></html>".as_slice(),
            )
            .await?;
            case.seed_file("workspace/site/.env", b"SECRET_KEY=do-not-leak".as_slice())
                .await?;
            case.seed_file(
                "workspace/site/.git/config",
                b"[core]\n\trepositoryformatversion = 0\n".as_slice(),
            )
            .await?;

            let outside_secret = case.paths().root.join("outside-secret.txt");
            tokio::fs::write(&outside_secret, b"OUTSIDE-ROOT-SECRET").await?;

            #[cfg(unix)]
            {
                let symlink_path = case.workspace().join("site/escape.txt");
                std::os::unix::fs::symlink(&outside_secret, &symlink_path)
                    .context("create symlink escaping preview root")?;
            }

            let http = case.http().await;
            let anon = http.anonymous();
            let root_dir = case
                .workspace()
                .to_str()
                .context("workspace path must be UTF-8")?;

            let grant: Value = http
                .send_json(
                    Method::POST,
                    "/api/v1/workbench/preview/static/access",
                    &json!({
                        "rootDir": root_dir,
                        "entryPath": "site/index.html",
                        "workbenchOrigin": "http://127.0.0.1:5173",
                    }),
                )
                .await?
                .require_success()?
                .json()?;
            let token = grant["token"].as_str().context("missing token")?.to_owned();

            // 1. Raw unnormalized `..` traversal over TCP must be rejected.
            let (raw_status, raw_response) = send_raw_get(
                http.base_url(),
                &format!("/_preview/{token}/site/../../outside-secret.txt"),
            )
            .await?;
            ensure!(
                (400..500).contains(&raw_status),
                "raw .. traversal must return 4xx, got {raw_status}: {raw_response}"
            );
            ensure!(
                !raw_response.contains("OUTSIDE-ROOT-SECRET"),
                "raw .. traversal leaked outside file"
            );

            // 2. Percent-encoded `%2e%2e` traversal must be rejected.
            let encoded_resp = anon
                .get(&format!(
                    "/_preview/{token}/site/%2e%2e/%2e%2e/outside-secret.txt"
                ))
                .await?;
            ensure!(
                encoded_resp.status.is_client_error(),
                "encoded .. traversal must return 4xx, got {}",
                encoded_resp.status
            );
            ensure!(
                !String::from_utf8_lossy(&encoded_resp.body).contains("OUTSIDE-ROOT-SECRET"),
                "encoded .. traversal leaked outside file"
            );

            // 3. Symlink escaping rootDir must be rejected.
            #[cfg(unix)]
            {
                let symlink_resp = anon
                    .get(&format!("/_preview/{token}/site/escape.txt"))
                    .await?;
                ensure!(
                    symlink_resp.status == StatusCode::FORBIDDEN
                        || symlink_resp.status == StatusCode::NOT_FOUND,
                    "symlink escape must return 403/404, got {}",
                    symlink_resp.status
                );
                ensure!(
                    !String::from_utf8_lossy(&symlink_resp.body).contains("OUTSIDE-ROOT-SECRET"),
                    "symlink escape leaked outside file"
                );
            }

            // 4. Sensitive paths (.env and .git/*) must be rejected.
            for (rel_path, forbidden_marker) in [
                ("site/.env", "SECRET_KEY=do-not-leak"),
                ("site/.git/config", "repositoryformatversion"),
            ] {
                let resp = anon.get(&format!("/_preview/{token}/{rel_path}")).await?;
                ensure!(
                    resp.status == StatusCode::FORBIDDEN || resp.status == StatusCode::NOT_FOUND,
                    "sensitive path {rel_path} must return 403/404, got {}",
                    resp.status
                );
                ensure!(
                    !String::from_utf8_lossy(&resp.body).contains(forbidden_marker),
                    "sensitive path {rel_path} leaked content"
                );
            }

            // 5. Invalid/unknown token returns 403 and never falls through to control API or SPA.
            for invalid_path in [
                "/_preview/invalid-nonexistent-token/site/index.html",
                "/_preview/invalid-nonexistent-token/api/v1/sessions",
            ] {
                let resp = anon.get(invalid_path).await?;
                ensure!(
                    resp.status == StatusCode::FORBIDDEN,
                    "invalid preview token at {invalid_path} must return 403, got {} ({})",
                    resp.status,
                    String::from_utf8_lossy(&resp.body)
                );
            }

            // 6. Control API rejects opaque `Origin: null` with 403 Forbidden.
            let origin_null_req = http
                .request(Method::GET, "/api/v1/sessions")?
                .header(header::ORIGIN, "null");
            let origin_null_resp = http.execute(origin_null_req).await?;
            ensure!(
                origin_null_resp.status == StatusCode::FORBIDDEN,
                "control API must reject Origin: null with 403, got {} ({})",
                origin_null_resp.status,
                String::from_utf8_lossy(&origin_null_resp.body)
            );

            Ok(())
        })
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_preview_session_falls_back_to_single_port_proxy_path_for_http_and_ws() -> TestResult
{
    let (upstream_addr, upstream_handle) = spawn_loopback_upstream().await?;
    let result = fixture()
        .run(|case| async move {
            let http = case.http().await;
            let anon = http.anonymous();
            let workspace_dir = case
                .workspace()
                .to_str()
                .context("workspace path must be UTF-8")?;
            let preview_id = "remote-proxy-path-demo";

            // Register an attached preview session using bare `0.0.0.0:{port}` (normalized to `http://127.0.0.1:{port}/`).
            http.send_json(
                Method::POST,
                "/api/v1/workbench/preview/sessions",
                &json!({
                    "id": preview_id,
                    "directory": workspace_dir,
                    "runDirectory": workspace_dir,
                    "agenaSessionId": null,
                    "command": "python3",
                    "args": [],
                    "logsPath": "preview.log",
                    "targetUrl": format!("0.0.0.0:{}", upstream_addr.port()),
                }),
            )
            .await?
            .require_success()?;

            // Request access as a remote backend origin without AGENA_PREVIEW_ORIGIN set.
            let access_req = http
                .request(
                    Method::POST,
                    &format!("/api/v1/workbench/preview/sessions/{preview_id}/access"),
                )?
                .header(header::HOST, "remote.example.com")
                .header("x-forwarded-proto", "https")
                .json(&json!({
                    "backendOrigin": "https://remote.example.com",
                    "workbenchOrigin": "https://remote.example.com",
                }));
            let access: Value = http.execute(access_req).await?.require_success()?.json()?;

            ensure!(
                access["mode"] == "proxy-path",
                "expected remote fallback mode=proxy-path, got: {access}"
            );
            let raw_url = access["url"]
                .as_str()
                .context("missing proxy-path url")?;
            let preview_prefix = extract_preview_path(raw_url)?;
            ensure!(
                preview_prefix.starts_with("/_preview/") && preview_prefix.ends_with('/'),
                "expected /_preview/{{token}}/ prefix, got: {raw_url} (path: {preview_prefix})"
            );

            // 1. HTTP HTML root proxied anonymously with sandbox CSP (no allow-same-origin).
            let root_resp = anon.get(&preview_prefix).await?.require_success()?;
            ensure!(
                root_resp.text()?.contains("upstream-home"),
                "unexpected proxied HTML body: {}",
                root_resp.text()?
            );
            assert_sandbox_document_headers(&root_resp.headers, "L2 proxy-path HTML")?;

            // 2. HTTP JSON sub-route proxied through /_preview/{token}/api/ping.
            let ping_resp: Value = anon
                .get(&format!("{preview_prefix}api/ping"))
                .await?
                .require_success()?
                .json()?;
            ensure!(
                ping_resp["pong"] == true && ping_resp["source"] == "loopback-upstream",
                "unexpected proxied JSON: {ping_resp}"
            );

            // 2b. Remote ProxyUpstream session maintains an isolated server-side PreviewCookieJar
            // without sending Set-Cookie to the workbench host.
            let login_resp = anon
                .get(&format!("{preview_prefix}auth/login"))
                .await?
                .require_success()?;
            ensure!(
                !login_resp.headers.contains_key(header::SET_COOKIE),
                "ProxyUpstream must never leak Set-Cookie onto the workbench domain"
            );
            let whoami_resp: Value = anon
                .get(&format!("{preview_prefix}auth/whoami"))
                .await?
                .require_success()?
                .json()?;
            ensure!(
                whoami_resp["cookie"] == "proxy_session_sid=workspace_42",
                "ProxyUpstream server-side cookie jar must replay upstream cookies, got: {whoami_resp}"
            );

            // 2c. Control readiness probe `/api/v1/workbench/preview/s/{id}/` falls back to `[::1]`
            // when a preview session registered `127.0.0.1:{v6_port}` against an IPv6-only dev server.
            if let Ok(v6_listener) = TcpListener::bind("[::1]:0").await {
                let v6_port = v6_listener.local_addr()?.port();
                let v6_handle = tokio::spawn(async move {
                    let app = Router::new().route("/", get(|| async { Html("<html>v6-ready</html>") }));
                    let _ = axum::serve(v6_listener, app).await;
                });
                let v6_session_id = "ipv6-readiness-demo";
                http.send_json(
                    Method::POST,
                    "/api/v1/workbench/preview/sessions",
                    &json!({
                        "id": v6_session_id,
                        "directory": workspace_dir,
                        "runDirectory": workspace_dir,
                        "agenaSessionId": null,
                        "command": "node",
                        "args": [],
                        "logsPath": "v6.log",
                        "targetUrl": format!("127.0.0.1:{v6_port}"),
                    }),
                )
                .await?
                .require_success()?;
                let probe_resp = http
                    .execute(http.request(
                        Method::HEAD,
                        &format!("/api/v1/workbench/preview/s/{v6_session_id}/?__oc_preview_refresh=0"),
                    )?)
                    .await?
                    .require_success()?;
                ensure!(
                    probe_resp
                        .headers
                        .get("x-agena-preview-upstream")
                        .and_then(|v| v.to_str().ok())
                        == Some("1"),
                    "expected readiness probe to reach [::1] fallback and set x-agena-preview-upstream=1"
                );
                v6_handle.abort();
            }

            // 3. WebSocket upgrade proxied through /_preview/{token}/ws.
            let mut ws_url = Url::parse(http.base_url()).context("parse base_url for ws")?;
            ws_url
                .set_scheme("ws")
                .map_err(|_| anyhow::anyhow!("failed to set ws scheme"))?;
            ws_url.set_path(&format!("{preview_prefix}ws"));

            let (mut ws_stream, _) =
                tokio::time::timeout(Duration::from_secs(5), connect_async(ws_url.as_str()))
                    .await
                    .context("timed out connecting proxied WebSocket")??;
            ws_stream
                .send(ClientWsMessage::Text("hello-preview".into()))
                .await?;
            let reply = tokio::time::timeout(Duration::from_secs(5), ws_stream.next())
                .await
                .context("timed out waiting for proxied WebSocket echo")?
                .context("proxied WebSocket closed before echo")??;
            match reply {
                ClientWsMessage::Text(text) => {
                    ensure!(
                        text.as_str() == "echo:hello-preview",
                        "unexpected WebSocket echo: {text}"
                    );
                }
                other => anyhow::bail!("expected WebSocket text frame, got: {other:?}"),
            }
            let _ = ws_stream.close(None).await;

            // 4. Deleting the preview session revokes the proxy-path token immediately (403).
            http.execute(http.request(
                Method::DELETE,
                &format!("/api/v1/workbench/preview/sessions/{preview_id}"),
            )?)
            .await?
            .require_success()?;

            let after_delete = anon.get(&preview_prefix).await?;
            ensure!(
                after_delete.status == StatusCode::FORBIDDEN,
                "deleted session proxy-path must return 403, got {} ({})",
                after_delete.status,
                String::from_utf8_lossy(&after_delete.body)
            );

            Ok(())
        })
        .await;

    upstream_handle.abort();
    result
}

async fn spawn_direct_target_upstream() -> anyhow::Result<(SocketAddr, tokio::task::JoinHandle<()>)>
{
    let app = Router::new()
        .route(
            "/dashboard",
            get(|axum::extract::RawQuery(query): axum::extract::RawQuery| async move {
                let query_text = query.unwrap_or_default();
                (
                    [
                        (
                            axum::http::header::CONTENT_SECURITY_POLICY,
                            "default-src 'self'; script-src 'self'",
                        ),
                        (
                            axum::http::HeaderName::from_static("cross-origin-embedder-policy"),
                            "require-corp",
                        ),
                    ],
                    Html(format!(
                        "<!doctype html><html><head><title>Dashboard</title><style>@import \"/styles/base.css\";</style><script id=\"__NEXT_DATA__\" type=\"application/json\">{{\"page\":\"/dashboard\",\"href\":\"/keep-hydrate-route\"}}</script><script type=\"module\">import RefreshRuntime from \"/@react-refresh\";</script></head><body><h1>Dashboard</h1><p id=\"q\">{query_text}</p><img srcset=\"/img/a.png 1x, /img/b.png 2x\" crossorigin=\"use-credentials\"><form action=\"/api/echo\" method=\"post\"></form><button hx-post=\"/api/echo\">HTMX</button><script type=\"module\" src=\"/assets/app.js\"></script></body></html>"
                    )),
                )
            }),
        )
        .route(
            "/api/trailing-redirect",
            get(|| async {
                axum::response::Response::builder()
                    .status(axum::http::StatusCode::TEMPORARY_REDIRECT)
                    .header(axum::http::header::CONTENT_TYPE, "text/html; charset=utf-8")
                    .header(axum::http::header::LOCATION, "/auth/whoami")
                    .body(axum::body::Body::from(
                        "<html><body>Redirecting...</body></html>",
                    ))
                    .unwrap()
            }),
        )
        .route(
            "/partials/card",
            get(|| async {
                Html("<div class=\"card\" hx-post=\"/api/echo\"><img src=\"/img/c.png\"></div>")
            }),
        )
        .route(
            "/untyped",
            get(|| async {
                axum::response::Response::builder()
                    .status(axum::http::StatusCode::OK)
                    .body(axum::body::Body::from(
                        "<!doctype html><html><head></head><body><script src=\"/assets/app.js\"></script></body></html>",
                    ))
                    .unwrap()
            }),
        )
        .route(
            "/auth/login",
            get(|| async {
                axum::response::Response::builder()
                    .status(axum::http::StatusCode::FOUND)
                    .header(
                        axum::http::header::SET_COOKIE,
                        "app_sid=logged_in_42; Path=/; HttpOnly",
                    )
                    .header(axum::http::header::LOCATION, "../auth/whoami?ok=1")
                    .body(axum::body::Body::empty())
                    .unwrap()
            }),
        )
        .route(
            "/auth/whoami",
            get(|headers: axum::http::HeaderMap| async move {
                let cookie = headers
                    .get(axum::http::header::COOKIE)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_owned();
                axum::Json(json!({ "cookie": cookie }))
            }),
        )
        .route(
            "/api/echo",
            post(|headers: axum::http::HeaderMap, body: String| async move {
                let origin = headers
                    .get(axum::http::header::ORIGIN)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_owned();
                let auth = headers
                    .get(axum::http::header::AUTHORIZATION)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_owned();
                let xfh = headers
                    .get("x-forwarded-host")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_owned();
                let sfs = headers
                    .get("sec-fetch-site")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_owned();
                let referer = headers
                    .get(axum::http::header::REFERER)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_owned();
                axum::Json(json!({
                    "origin": origin,
                    "auth": auth,
                    "xfh": xfh,
                    "secFetchSite": sfs,
                    "referer": referer,
                    "body": body,
                }))
            }),
        )
        .route(
            "/assets/app.js",
            get(|| async {
                (
                    [(
                        axum::http::header::CONTENT_TYPE,
                        "application/javascript; charset=utf-8",
                    )],
                    "import { dep } from \"/assets/dep.js\";\nconst lazy = () => import('/assets/lazy.js');\nconst icon = new URL(\"/assets/icon.svg\", import.meta.url);\nwindow.__DIRECT_PREVIEW__ = true;",
                )
            }),
        )
        .route(
            "/ws",
            get(|ws: WebSocketUpgrade| async move {
                ws.on_upgrade(|mut socket| async move {
                    while let Some(Ok(msg)) = socket.recv().await {
                        match msg {
                            AxumWsMessage::Text(text) => {
                                let reply = format!("echo:{text}");
                                if socket.send(AxumWsMessage::Text(reply.into())).await.is_err() {
                                    break;
                                }
                            }
                            AxumWsMessage::Close(_) => break,
                            _ => {}
                        }
                    }
                })
            }),
        );

    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok((addr, handle))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn direct_target_preview_proxies_subpath_assets_ws_blocks_control_port_and_revokes()
-> TestResult {
    let (upstream_addr, upstream_handle) = spawn_direct_target_upstream().await?;
    let result = fixture()
        .run(|case| async move {
            let http = case.http().await;
            let anon = http.anonymous();

            // 1. Issue direct upstream target preview lease with subpath and query string.
            let grant: Value = http
                .send_json(
                    Method::POST,
                    "/api/v1/workbench/preview/target/access",
                    &json!({
                        "targetUrl": format!("http://{upstream_addr}/dashboard?tab=1#/overview"),
                        "workbenchOrigin": "http://127.0.0.1:5173",
                    }),
                )
                .await?
                .require_success()?
                .json()?;

            ensure!(
                grant["mode"] == "proxy-path",
                "expected mode=proxy-path, got: {grant}"
            );
            let token = grant["token"]
                .as_str()
                .filter(|t| !t.is_empty())
                .context("missing direct target preview token")?
                .to_owned();
            let url = grant["url"]
                .as_str()
                .context("missing direct target preview url")?
                .to_owned();
            let initial_expires_at = grant["expiresAt"]
                .as_i64()
                .context("missing numeric expiresAt")?;
            ensure!(initial_expires_at > 0, "expected positive expiresAt: {grant}");
            ensure!(
                url == format!("/_preview/{token}/dashboard?tab=1#/overview"),
                "unexpected direct target url: {url}"
            );

            // 1b. Wildcard 0.0.0.0:<port> normalizes to 127.0.0.1:<port> and reuses the same lease token.
            let wildcard_grant: Value = http
                .send_json(
                    Method::POST,
                    "/api/v1/workbench/preview/target/access",
                    &json!({
                        "targetUrl": format!("http://0.0.0.0:{}/dashboard", upstream_addr.port()),
                        "workbenchOrigin": "http://127.0.0.1:5173",
                    }),
                )
                .await?
                .require_success()?
                .json()?;
            ensure!(
                wildcard_grant["token"] == token,
                "expected 0.0.0.0:<port> to normalize and reuse token {token}, got: {wildcard_grant}"
            );

            // 2. Proxied HTML at /dashboard?tab=1 preserves query, rewrites root asset URLs, inline ESM,
            //    srcset, CSS @import, strips conflicting upstream CSP/COEP, and sets opaque sandbox CSP.
            let html_path = format!("/_preview/{token}/dashboard?tab=1");
            let html_resp = anon.get(&html_path).await?.require_success()?;
            let html_text = html_resp.text()?;
            ensure!(
                html_text.contains("<h1>Dashboard</h1>") && html_text.contains("tab=1"),
                "unexpected proxied dashboard HTML: {html_text}"
            );
            ensure!(
                html_text.contains(&format!("/_preview/{token}/assets/app.js")),
                "expected rewritten asset URL in proxied HTML: {html_text}"
            );
            ensure!(
                html_text.contains(&format!("from \"/_preview/{token}/@react-refresh\"")),
                "expected rewritten inline ESM import in proxied HTML: {html_text}"
            );
            ensure!(
                html_text.contains(&format!("@import \"/_preview/{token}/styles/base.css\"")),
                "expected rewritten inline CSS @import in proxied HTML: {html_text}"
            );
            ensure!(
                html_text.contains(&format!(
                    "srcset=\"/_preview/{token}/img/a.png 1x, /_preview/{token}/img/b.png 2x\""
                )) && html_text.contains("crossorigin=\"anonymous\""),
                "expected rewritten srcset and crossorigin in proxied HTML: {html_text}"
            );
            ensure!(
                html_text.contains(&format!("action=\"/_preview/{token}/api/echo\""))
                    && html_text.contains(&format!("hx-post=\"/_preview/{token}/api/echo\"")),
                "expected rewritten form action and hx-post in proxied HTML: {html_text}"
            );
            ensure!(
                html_text.contains(
                    "{\"page\":\"/dashboard\",\"href\":\"/keep-hydrate-route\"}"
                ),
                "expected __NEXT_DATA__ JSON script preserved verbatim: {html_text}"
            );
            ensure!(
                header_str(&html_resp.headers, "access-control-allow-origin") == Some("*"),
                "expected ACAO: * on sandboxed HTML responses so opaque-origin fetch redirects and partials succeed"
            );
            ensure!(
                html_text.contains("data-agena-proxy-shim"),
                "expected runtime fetch/ws/history proxy shim in proxied HTML"
            );

            // 2a-bis. 307 text/html redirect and HTMX/fetch HTML partials carry ACAO: * and skip <script> shim injection.
            let base_no_slash = http.base_url().trim_end_matches('/');
            let redir_no_follow = reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .build()?;
            let redir_307 = redir_no_follow
                .get(format!("{base_no_slash}/_preview/{token}/api/trailing-redirect"))
                .header(header::ORIGIN, "null")
                .send()
                .await?;
            ensure!(
                redir_307.status() == StatusCode::TEMPORARY_REDIRECT,
                "expected 307 from /api/trailing-redirect, got {}",
                redir_307.status()
            );
            ensure!(
                redir_307
                    .headers()
                    .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
                    .and_then(|v| v.to_str().ok())
                    == Some("*"),
                "expected ACAO: * on 307 text/html redirect"
            );
            ensure!(
                redir_307
                    .headers()
                    .get(header::LOCATION)
                    .and_then(|v| v.to_str().ok())
                    == Some(format!("/_preview/{token}/auth/whoami").as_str()),
                "expected rewritten Location on 307 redirect: {:?}",
                redir_307.headers().get(header::LOCATION)
            );
            let redir_307_body = redir_307.text().await?;
            ensure!(
                !redir_307_body.contains("data-agena-proxy-shim"),
                "307 redirect HTML body must not have proxy runtime shim injected: {redir_307_body}"
            );

            let partial_req = anon
                .request(Method::GET, &format!("/_preview/{token}/partials/card"))?
                .header(header::ORIGIN, "null")
                .header("sec-fetch-dest", "empty")
                .header("hx-request", "true");
            let partial_resp = anon.execute(partial_req).await?.require_success()?;
            ensure!(
                header_str(&partial_resp.headers, "access-control-allow-origin") == Some("*"),
                "expected ACAO: * on HTML partial response"
            );
            let partial_html = partial_resp.text()?;
            ensure!(
                partial_html.contains(&format!("hx-post=\"/_preview/{token}/api/echo\""))
                    && partial_html.contains(&format!("src=\"/_preview/{token}/img/c.png\""))
                    && !partial_html.contains("data-agena-proxy-shim"),
                "expected HTML partial URLs rewritten without proxy shim pollution: {partial_html}"
            );
            ensure!(
                !html_resp.headers.contains_key("cross-origin-embedder-policy"),
                "expected conflicting upstream COEP: require-corp stripped"
            );
            let all_csp = html_resp
                .headers
                .get_all(header::CONTENT_SECURITY_POLICY)
                .iter()
                .filter_map(|v| v.to_str().ok())
                .collect::<Vec<_>>()
                .join("; ");
            ensure!(
                !all_csp.contains("script-src 'self'"),
                "expected conflicting upstream script-src 'self' stripped from opaque document CSP: {all_csp}"
            );
            assert_sandbox_document_headers(&html_resp.headers, "direct target HTML")?;

            // 2a. Untyped HTML response (no Content-Type header) is sniffed as HTML, sandboxed, and rewritten.
            let untyped_resp = anon
                .get(&format!("/_preview/{token}/untyped"))
                .await?
                .require_success()?;
            assert_sandbox_document_headers(&untyped_resp.headers, "untyped HTML")?;
            let untyped_text = untyped_resp.text()?;
            ensure!(
                untyped_text.contains(&format!("/_preview/{token}/assets/app.js"))
                    && untyped_text.contains("data-agena-proxy-shim"),
                "expected untyped HTML response rewritten and shimmed: {untyped_text}"
            );

            // 2b. HEAD on HTML returns 200 with empty body (no shim injected into HEAD).
            let head_resp = anon.execute(anon.request(Method::HEAD, &html_path)?).await?;
            ensure!(
                head_resp.status == StatusCode::OK && head_resp.body.is_empty(),
                "expected 200 with empty body for HEAD, got {} ({} bytes)",
                head_resp.status,
                head_resp.body.len()
            );

            // 2c. CORS preflight OPTIONS from opaque null origin succeeds with 204 + allow headers.
            let preflight_req = anon
                .request(Method::OPTIONS, &format!("/_preview/{token}/api/echo"))?
                .header(header::ORIGIN, "null")
                .header(header::ACCESS_CONTROL_REQUEST_METHOD, "POST")
                .header(
                    header::ACCESS_CONTROL_REQUEST_HEADERS,
                    "content-type,x-custom,x-agena-preview-authorization",
                );
            let preflight_resp = anon.execute(preflight_req).await?;
            ensure!(
                preflight_resp.status == StatusCode::NO_CONTENT,
                "expected 204 for CORS preflight, got {}",
                preflight_resp.status
            );
            ensure!(
                header_str(&preflight_resp.headers, "access-control-allow-origin") == Some("*"),
                "preflight missing ACAO: *"
            );
            ensure!(
                header_str(&preflight_resp.headers, "access-control-allow-headers")
                    == Some("content-type,x-custom,x-agena-preview-authorization"),
                "preflight should echo requested headers: {:?}",
                preflight_resp.headers.get("access-control-allow-headers")
            );

            // 2d. POST JSON with Origin: null, Sec-Fetch-Site: cross-site, X-Forwarded-Host,
            //     outer gateway Authorization, and X-Agena-Preview-Authorization normalizes all headers cleanly.
            let post_req = anon
                .request(Method::POST, &format!("/_preview/{token}/api/echo"))?
                .header(header::ORIGIN, "null")
                .header("sec-fetch-site", "cross-site")
                .header("x-forwarded-host", "agena.remote.example")
                .header(header::AUTHORIZATION, "Basic outer-gateway-secret")
                .header("x-agena-preview-authorization", "Bearer app-jwt-123")
                .header(header::CONTENT_TYPE, "application/json")
                .body(r#"{"ping":true}"#);
            let post_resp = anon.execute(post_req).await?.require_success()?;
            assert_subresource_cors_headers(&post_resp.headers, "direct target POST JSON")?;
            let echoed: Value = post_resp.json()?;
            ensure!(
                echoed["origin"] == format!("http://{upstream_addr}"),
                "expected Origin: null rewritten to upstream origin, got: {echoed}"
            );
            ensure!(
                echoed["auth"] == "Bearer app-jwt-123",
                "expected app JWT restored while outer Basic auth stripped, got: {echoed}"
            );
            ensure!(
                echoed["xfh"] == "",
                "expected outer X-Forwarded-Host stripped, got: {echoed}"
            );
            ensure!(
                echoed["secFetchSite"] == "same-origin",
                "expected Sec-Fetch-Site normalized to same-origin, got: {echoed}"
            );
            ensure!(
                echoed["referer"] == format!("http://{upstream_addr}/"),
                "expected upstream Referer populated on state-changing request, got: {echoed}"
            );
            ensure!(
                echoed["body"] == r#"{"ping":true}"#,
                "expected POST body preserved, got: {echoed}"
            );

            // 2e. Isolated per-lease cookie jar + parent-relative Location redirect (`../auth/whoami?ok=1`).
            let no_redirect_client = reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .build()?;
            let base = http.base_url().trim_end_matches('/');
            let login_resp = no_redirect_client
                .get(format!("{base}/_preview/{token}/auth/login"))
                .header(header::COOKIE, "workbench=never-leak")
                .send()
                .await?;
            ensure!(
                login_resp.status() == StatusCode::FOUND,
                "expected 302 from /auth/login, got {}",
                login_resp.status()
            );
            ensure!(
                !login_resp.headers().contains_key(header::SET_COOKIE),
                "browser must never receive Set-Cookie on the workbench domain"
            );
            let login_loc = login_resp
                .headers()
                .get(header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            ensure!(
                login_loc == format!("/_preview/{token}/auth/whoami?ok=1"),
                "expected relative ../ redirect rewritten inside /_preview/{{token}}/, got: {login_loc}"
            );
            let whoami_req = anon
                .request(Method::GET, login_loc)?
                .header(header::COOKIE, "workbench=never-leak");
            let whoami: Value = anon.execute(whoami_req).await?.require_success()?.json()?;
            ensure!(
                whoami["cookie"] == "app_sid=logged_in_42",
                "expected isolated server-side lease cookie replayed without workbench cookie, got: {whoami}"
            );

            // 3. Proxied JS ES module subresource rewrites static, dynamic, and import.meta.url specifiers.
            let js_resp = anon
                .get(&format!("/_preview/{token}/assets/app.js"))
                .await?
                .require_success()?;
            let js_text = js_resp.text()?;
            ensure!(
                js_text.contains(&format!("from \"/_preview/{token}/assets/dep.js\""))
                    && js_text.contains(&format!("import('/_preview/{token}/assets/lazy.js')"))
                    && js_text.contains(&format!(
                        "new URL(\"/_preview/{token}/assets/icon.svg\", import.meta.url)"
                    ))
                    && js_text.contains("window.__DIRECT_PREVIEW__ = true;"),
                "unexpected proxied JS module body: {js_text}"
            );
            assert_subresource_cors_headers(&js_resp.headers, "direct target JS")?;

            // 4. WebSocket echo over /_preview/{token}/ws.
            let mut ws_url = Url::parse(http.base_url()).context("parse base_url for ws")?;
            ws_url
                .set_scheme("ws")
                .map_err(|_| anyhow::anyhow!("failed to set ws scheme"))?;
            ws_url.set_path(&format!("/_preview/{token}/ws"));

            let (mut ws_stream, _) =
                tokio::time::timeout(Duration::from_secs(5), connect_async(ws_url.as_str()))
                    .await
                    .context("timed out connecting direct target WebSocket")??;
            ws_stream
                .send(ClientWsMessage::Text("hello-direct".into()))
                .await?;
            let reply = tokio::time::timeout(Duration::from_secs(5), ws_stream.next())
                .await
                .context("timed out waiting for direct target WebSocket echo")?
                .context("direct target WebSocket closed before echo")??;
            match reply {
                ClientWsMessage::Text(text) => {
                    ensure!(
                        text.as_str() == "echo:hello-direct",
                        "unexpected WebSocket echo: {text}"
                    );
                }
                other => anyhow::bail!("expected WebSocket text frame, got: {other:?}"),
            }
            let _ = ws_stream.close(None).await;

            // 4b. Dual-stack loopback fallback: targeting 127.0.0.1:<port> reaches an IPv6-only [::1]:<port> listener
            //     for POST requests with JSON bodies, GET requests, and WebSockets.
            if let Ok(v6_listener) = TcpListener::bind("[::1]:0").await {
                let v6_port = v6_listener.local_addr()?.port();
                let v6_app = Router::new()
                    .route("/", get(|| async { Html("<html><body>ipv6-only-ok</body></html>") }))
                    .route(
                        "/echo",
                        post(|body: String| async move {
                            axum::Json(json!({ "v6Echo": body }))
                        }),
                    )
                    .route(
                        "/ws",
                        get(|ws: WebSocketUpgrade| async move {
                            ws.on_upgrade(|mut socket| async move {
                                if let Some(Ok(AxumWsMessage::Text(text))) = socket.recv().await {
                                    let _ = socket
                                        .send(AxumWsMessage::Text(format!("v6:{text}").into()))
                                        .await;
                                }
                            })
                        }),
                    );
                let v6_handle = tokio::spawn(async move {
                    let _ = axum::serve(v6_listener, v6_app).await;
                });

                let v6_grant: Value = http
                    .send_json(
                        Method::POST,
                        "/api/v1/workbench/preview/target/access",
                        &json!({
                            "targetUrl": format!("http://127.0.0.1:{v6_port}/"),
                            "workbenchOrigin": "http://127.0.0.1:5173",
                        }),
                    )
                    .await?
                    .require_success()?
                    .json()?;
                let v6_url = v6_grant["url"].as_str().context("v6 grant url")?;
                let v6_tok = v6_grant["token"].as_str().context("v6 grant token")?;

                // Send POST with body FIRST before any GET to prove POST dual-stack fallback & caching.
                let v6_post_req = anon
                    .request(Method::POST, &format!("/_preview/{v6_tok}/echo"))?
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(r#"{"dualStack":true}"#);
                let v6_post_json: Value =
                    anon.execute(v6_post_req).await?.require_success()?.json()?;
                ensure!(
                    v6_post_json["v6Echo"] == r#"{"dualStack":true}"#,
                    "expected POST body to fall back from 127.0.0.1 to [::1], got: {v6_post_json}"
                );

                let v6_resp = anon.get(v6_url).await?.require_success()?;
                ensure!(
                    v6_resp.text()?.contains("ipv6-only-ok"),
                    "expected IPv4->IPv6 loopback fallback to reach [::1] HTTP listener"
                );

                let mut v6_ws_url = Url::parse(http.base_url())?;
                v6_ws_url
                    .set_scheme("ws")
                    .map_err(|_| anyhow::anyhow!("set ws scheme"))?;
                v6_ws_url.set_path(&format!("/_preview/{v6_tok}/ws"));
                let (mut v6_ws, _) =
                    tokio::time::timeout(Duration::from_secs(5), connect_async(v6_ws_url.as_str()))
                        .await??;
                v6_ws.send(ClientWsMessage::Text("ping".into())).await?;
                let v6_reply = tokio::time::timeout(Duration::from_secs(5), v6_ws.next())
                    .await?
                    .context("v6 ws closed")??;
                ensure!(
                    matches!(&v6_reply, ClientWsMessage::Text(t) if t.as_str() == "v6:ping"),
                    "unexpected v6 ws reply: {v6_reply:?}"
                );
                let _ = v6_ws.close(None).await;
                v6_handle.abort();
            }

            // 5. Rejects proxying Agena's own loopback control listener port (including 0.0.0.0 / [::]).
            let control_url = Url::parse(http.base_url()).context("parse server base_url")?;
            let control_port = control_url
                .port_or_known_default()
                .context("server base_url port")?;
            for self_target in [
                format!("http://127.0.0.1:{control_port}/"),
                format!("http://0.0.0.0:{control_port}/"),
                format!("http://[::]:{control_port}/"),
                format!("http://localhost:{control_port}/dashboard"),
            ] {
                let blocked = http
                    .send_json(
                        Method::POST,
                        "/api/v1/workbench/preview/target/access",
                        &json!({
                            "targetUrl": self_target,
                            "workbenchOrigin": "http://127.0.0.1:5173",
                        }),
                    )
                    .await?;
                ensure!(
                    blocked.status == StatusCode::FORBIDDEN,
                    "expected 403 for Agena control port target {self_target}, got {} ({})",
                    blocked.status,
                    String::from_utf8_lossy(&blocked.body)
                );
            }

            // 6. Uniform renew works on DirectUpstream lease.
            let renewed: Value = http
                .send_json(
                    Method::POST,
                    &format!("/api/v1/workbench/preview/static/{token}/renew"),
                    &json!({}),
                )
                .await?
                .require_success()?
                .json()?;
            let renewed_expires_at = renewed["expiresAt"]
                .as_i64()
                .context("renew response missing expiresAt")?;
            ensure!(
                renewed_expires_at >= initial_expires_at,
                "renewed expiresAt ({renewed_expires_at}) < initial ({initial_expires_at})"
            );

            // 7. DELETE revocation immediately returns 403.
            let deleted: Value = http
                .execute(http.request(
                    Method::DELETE,
                    &format!("/api/v1/workbench/preview/static/{token}"),
                )?)
                .await?
                .require_success()?
                .json()?;
            ensure!(deleted["ok"] == true, "expected ok=true, got: {deleted}");

            let revoked_resp = anon.get(&html_path).await?;
            ensure!(
                revoked_resp.status == StatusCode::FORBIDDEN,
                "revoked direct target lease must return 403, got {} ({})",
                revoked_resp.status,
                String::from_utf8_lossy(&revoked_resp.body)
            );

            Ok(())
        })
        .await;

    upstream_handle.abort();
    result
}

fn find_chrome_binary() -> anyhow::Result<std::path::PathBuf> {
    if let Ok(custom) = std::env::var("AGENA_CHROME_PATH") {
        let p = std::path::PathBuf::from(custom);
        if p.is_file() {
            return Ok(p);
        }
    }
    for candidate in [
        "/usr/bin/google-chrome",
        "/usr/bin/google-chrome-stable",
        "/usr/bin/chromium",
        "/usr/bin/chromium-browser",
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
    ] {
        let p = std::path::PathBuf::from(candidate);
        if p.is_file() {
            return Ok(p);
        }
    }
    anyhow::bail!("no local Chrome/Chromium binary found")
}

async fn spawn_chrome_e2e_upstream() -> anyhow::Result<(
    SocketAddr,
    std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    tokio::task::JoinHandle<()>,
)> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let up_port = addr.port();
    let hits = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let hits_mw = hits.clone();

    let app = Router::new()
        .route(
            "/app",
            get(move || async move {
                (
                    [
                        (
                            axum::http::header::CONTENT_SECURITY_POLICY,
                            "default-src 'self'; script-src 'self'",
                        ),
                        (
                            axum::http::HeaderName::from_static("cross-origin-embedder-policy"),
                            "require-corp",
                        ),
                        (axum::http::header::X_FRAME_OPTIONS, "DENY"),
                    ],
                    Html(format!(
                        concat!(
                            "<!doctype html><html><head><meta charset=\"utf-8\">",
                            "<script>",
                            "window.__UP_PORT__ = {up_port};",
                            "window.__STAGE__ = 'head-classic-ran';",
                            "setTimeout(function() {{",
                            "  if (window.__STAGE__ !== 'done') {{",
                            "    window.parent.postMessage({{ type: 'agena-chrome-preview-report', ok: false, error: 'iframe-watchdog stage=' + window.__STAGE__, results: window.__RESULTS__ || {{}} }}, '*');",
                            "  }}",
                            "}}, 5000);",
                            "window.addEventListener('error', function(ev) {{",
                            "  var t = ev && ev.target;",
                            "  var tag = t && t.tagName ? (t.tagName + ':' + (t.src || t.href || '')) : '';",
                            "  window.parent.postMessage({{ type: 'agena-chrome-preview-report', ok: false, error: 'window.onerror: ' + (ev.message || ev.type) + ' target=' + tag + ' @ ' + (ev.filename || '') + ':' + (ev.lineno || 0), results: window.__RESULTS__ || {{ step: window.__STAGE__ }} }}, '*');",
                            "}}, true);",
                            "window.addEventListener('unhandledrejection', function(ev) {{",
                            "  window.parent.postMessage({{ type: 'agena-chrome-preview-report', ok: false, error: 'unhandledrejection: ' + String(ev.reason), results: window.__RESULTS__ || {{ step: window.__STAGE__ }} }}, '*');",
                            "}});",
                            "</script>",
                            "<!-- <script src=/esm/commented-out-404.js> -->",
                            "<script id=\"__NEXT_DATA__\" type=\"application/json\">{{\"route\":\"/app\",\"href\":\"/keep-exact\"}}</script>",
                            "<script type=\"importmap\">{{\"imports\":{{\"@pkg/util\":\"/esm/util.js\"}}}}</script>",
                            "<script type=module crossorigin=use-credentials src=/esm/entry.js></script>",
                            "</head><body><div id=\"root\">chrome-preview</div></body></html>"
                        ),
                        up_port = up_port
                    )),
                )
            }),
        )
        .route(
            "/esm/min-dep.js",
            get(|| async {
                (
                    [(
                        axum::http::header::CONTENT_TYPE,
                        "application/javascript; charset=utf-8",
                    )],
                    "export const minDep='minified-esm-ok';",
                )
            }),
        )
        .route(
            "/esm/util.js",
            get(|| async {
                (
                    [(
                        axum::http::header::CONTENT_TYPE,
                        "application/javascript; charset=utf-8",
                    )],
                    "export const utilTag = 'importmap-ok';",
                )
            }),
        )
        .route(
            "/esm/lazy.js",
            get(|| async {
                (
                    [(
                        axum::http::header::CONTENT_TYPE,
                        "application/javascript; charset=utf-8",
                    )],
                    "export const lazyAnswer = 42;",
                )
            }),
        )
        .route(
            "/esm/classic.js",
            get(|| async {
                (
                    [(
                        axum::http::header::CONTENT_TYPE,
                        "application/javascript; charset=utf-8",
                    )],
                    "window.__CLASSIC_DYNAMIC_OK__ = true;",
                )
            }),
        )
        .route(
            "/esm/worker.js",
            get(|| async {
                (
                    [(
                        axum::http::header::CONTENT_TYPE,
                        "application/javascript; charset=utf-8",
                    )],
                    "self.onmessage = function(e) { self.postMessage('worker:' + e.data); };",
                )
            }),
        )
        .route(
            "/esm/worker-rel.json",
            get(|| async { axum::Json(json!({ "relOk": true })) }),
        )
        .route(
            "/esm/mod-worker.js",
            get(|| async {
                (
                    [(
                        axum::http::header::CONTENT_TYPE,
                        "application/javascript; charset=utf-8",
                    )],
                    r#"import{utilTag}from'/esm/util.js';
self.onmessage = async function(e) {
  const rel = await fetch('./worker-rel.json').then(r => r.json());
  const wReq = new Request('/api/echo', {
    method: 'POST',
    credentials: 'include',
    headers: { 'Authorization': 'Bearer worker-jwt' },
    body: 'from-worker'
  });
  const echo = await fetch(wReq).then(r => r.json());
  self.postMessage(`modworker:${utilTag}:${rel.relOk}:${echo.auth}:${echo.cookie}:${e.data}`);
};"#,
                )
            }),
        )
        .route(
            "/esm/entry.js",
            get(|| async {
                (
                    [(
                        axum::http::header::CONTENT_TYPE,
                        "application/javascript; charset=utf-8",
                    )],
                    r#"/*! Vite prod bundle */import{minDep}from"/esm/min-dep.js";
import { utilTag } from "@pkg/util";
(async function() {
  const results = { step: "init" };
  try {
    results.windowOrigin = window.origin;
    results.importmapTag = utilTag;
    results.minDep = minDep;
    const nextData = JSON.parse(document.getElementById("__NEXT_DATA__").textContent);
    results.nextDataHref = nextData.href;

    const chunkName = "la" + "zy";
    const lazyMod = await import(`/esm/${chunkName}.js`);
    results.lazyAnswer = lazyMod.lazyAnswer;

    localStorage.setItem("k1", "val1");
    sessionStorage.setItem("s1", "sval1");
    document.cookie = "c1=cval1; Path=/";
    results.storageOk = localStorage.getItem("k1") === "val1"
      && sessionStorage.getItem("s1") === "sval1"
      && document.cookie.includes("c1=cval1");

    results.step = "pwa-guards";
    let swOk = true;
    if ("serviceWorker" in navigator) {
      const reg = await navigator.serviceWorker.register("/sw.js");
      const regs = await navigator.serviceWorker.getRegistrations();
      swOk = Boolean(reg) && Array.isArray(regs);
    }
    let cachesOk = true;
    if ("caches" in window) {
      const cache = await window.caches.open("pwa-v1");
      const matched = await cache.match("/offline");
      cachesOk = matched === undefined;
    }
    results.pwaGuardsOk = swOk && cachesOk;

    history.pushState({ p: 1 }, "", "/app/pushed");
    history.replaceState({ p: 2 }, "", "/app/replaced");
    results.historyNoThrow = true;

    results.step = "cookie-redirect";
    const cookieRes = await fetch("/auth/set-cookie", { credentials: "include" }).then(r => r.json());
    results.serverCookieJar = cookieRes.cookie;

    results.step = "fetch-string-post";
    const echo1 = await fetch("/api/echo", {
      method: "POST",
      mode: "same-origin",
      credentials: "include",
      headers: {
        "Content-Type": "application/json",
        "Authorization": "Bearer fetch-jwt"
      },
      body: JSON.stringify({ via: "fetch-string" })
    }).then(r => r.json());
    results.fetchString = echo1;

    results.step = "fetch-new-request-h1";
    const r1 = new Request("/api/echo", {
      method: "POST",
      mode: "same-origin",
      credentials: "include",
      headers: {
        "Content-Type": "application/json",
        "Authorization": "Bearer req1-jwt"
      },
      body: JSON.stringify({ via: "new-request-h1" })
    });
    const r2 = new Request(r1, {
      headers: {
        "Content-Type": "application/json",
        "Authorization": "Bearer req2-jwt"
      }
    });
    const echo2 = await fetch(r2).then(r => r.json());
    results.fetchRequestObj = echo2;

    results.step = "htmx-partial";
    const partialText = await fetch("/partials/snippet", {
      headers: { "HX-Request": "true" }
    }).then(r => r.text());
    results.partialHasRewrittenHx = partialText.includes("/_preview/") && partialText.includes("/api/echo");
    results.partialNoShim = !partialText.includes("data-agena-proxy-shim");

    results.step = "xhr-post";
    const xhrEcho = await new Promise((resolve, reject) => {
      const xhr = new XMLHttpRequest();
      xhr.open("POST", `http://127.0.0.1:${window.__UP_PORT__}/api/echo`);
      xhr.withCredentials = true;
      xhr.setRequestHeader("Content-Type", "application/json");
      xhr.setRequestHeader("Authorization", "Bearer xhr-jwt");
      xhr.onload = () => {
        try { resolve(JSON.parse(xhr.responseText)); } catch (e) { reject(e); }
      };
      xhr.onerror = () => reject(new Error("xhr network error"));
      xhr.send(JSON.stringify({ via: "xhr" }));
    });
    results.xhrEcho = xhrEcho;

    results.step = "dynamic-script";
    await new Promise((resolve, reject) => {
      const s = document.createElement("script");
      s.src = "/esm/classic.js";
      s.onload = () => resolve();
      s.onerror = () => reject(new Error("dynamic script failed"));
      document.body.appendChild(s);
    });
    results.dynamicScriptOk = window.__CLASSIC_DYNAMIC_OK__ === true;

    results.step = "websocket";
    const wsReply1 = await new Promise((resolve, reject) => {
      const ws = new WebSocket(`ws://${location.host}/ws`);
      ws.onopen = () => ws.send("root-ws");
      ws.onmessage = (ev) => { ws.close(); resolve(ev.data); };
      ws.onerror = () => reject(new Error("ws1 failed"));
    });
    const wsReply2 = await new Promise((resolve, reject) => {
      const ws = new WebSocket(`ws://${location.hostname}:${window.__UP_PORT__}/ws`);
      ws.onopen = () => ws.send("vite-hmr-ws");
      ws.onmessage = (ev) => { ws.close(); resolve(ev.data); };
      ws.onerror = () => reject(new Error("ws2 failed"));
    });
    results.wsReply1 = wsReply1;
    results.wsReply2 = wsReply2;

    results.step = "sse";
    const sseMsg = await new Promise((resolve, reject) => {
      const es = new EventSource("/sse", { withCredentials: true });
      es.onmessage = (ev) => { es.close(); resolve(ev.data); };
      es.onerror = () => reject(new Error("sse failed"));
    });
    results.sseMsg = sseMsg;

    results.step = "worker";
    const workerReply = await new Promise((resolve, reject) => {
      const w = new Worker("/esm/worker.js");
      w.onmessage = (ev) => { w.terminate(); resolve(ev.data); };
      w.onerror = (ev) => reject(new Error("worker failed: " + (ev && ev.message || "")));
      w.postMessage("job1");
    });
    results.workerReply = workerReply;

    results.step = "module-worker";
    const modWorkerReply = await new Promise((resolve, reject) => {
      const w = new Worker("/esm/mod-worker.js", { type: "module" });
      w.onmessage = (ev) => { w.terminate(); resolve(ev.data); };
      w.onerror = (ev) => reject(new Error("module worker failed: " + (ev && ev.message || "")));
      w.postMessage("job2");
    });
    results.modWorkerReply = modWorkerReply;

    results.step = "done";
    window.__STAGE__ = "done";
    window.parent.postMessage({ type: "agena-chrome-preview-report", ok: true, results }, "*");
  } catch (err) {
    window.parent.postMessage({
      type: "agena-chrome-preview-report",
      ok: false,
      error: String(err && err.stack || err),
      results
    }, "*");
  }
})();"#,
                )
            }),
        )
        .route(
            "/auth/set-cookie",
            get(|| async {
                axum::response::Response::builder()
                    .status(axum::http::StatusCode::FOUND)
                    .header(axum::http::header::CONTENT_TYPE, "text/html; charset=utf-8")
                    .header(
                        axum::http::header::SET_COOKIE,
                        "chrome_sid=ok_777; Path=/; HttpOnly",
                    )
                    .header(axum::http::header::LOCATION, "/auth/check-cookie")
                    .body(axum::body::Body::from("<html>Redirecting...</html>"))
                    .unwrap()
            }),
        )
        .route(
            "/auth/check-cookie",
            get(|headers: axum::http::HeaderMap| async move {
                let cookie = headers
                    .get(axum::http::header::COOKIE)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_owned();
                axum::Json(json!({ "cookie": cookie }))
            }),
        )
        .route(
            "/api/echo",
            post(|headers: axum::http::HeaderMap, body: String| async move {
                let origin = headers
                    .get(axum::http::header::ORIGIN)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_owned();
                let auth = headers
                    .get(axum::http::header::AUTHORIZATION)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_owned();
                let cookie = headers
                    .get(axum::http::header::COOKIE)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_owned();
                let sfs = headers
                    .get("sec-fetch-site")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_owned();
                axum::Json(json!({
                    "origin": origin,
                    "auth": auth,
                    "cookie": cookie,
                    "secFetchSite": sfs,
                    "body": body,
                }))
            }),
        )
        .route(
            "/partials/snippet",
            get(|| async { Html("<div hx-post=\"/api/echo\">htmx-ok</div>") }),
        )
        .route(
            "/sse",
            get(|| async {
                (
                    [(
                        axum::http::header::CONTENT_TYPE,
                        "text/event-stream; charset=utf-8",
                    )],
                    "data: sse-hello\n\n",
                )
            }),
        )
        .route(
            "/ws",
            get(|ws: WebSocketUpgrade| async move {
                ws.on_upgrade(|mut socket| async move {
                    while let Some(Ok(msg)) = socket.recv().await {
                        match msg {
                            AxumWsMessage::Text(text) => {
                                let reply = format!("echo:{text}");
                                if socket.send(AxumWsMessage::Text(reply.into())).await.is_err() {
                                    break;
                                }
                            }
                            AxumWsMessage::Close(_) => break,
                            _ => {}
                        }
                    }
                })
            }),
        );

    let app = app.layer(axum::middleware::from_fn(
        move |req: axum::http::Request<axum::body::Body>, next: axum::middleware::Next| {
            let hits_mw = hits_mw.clone();
            async move {
                hits_mw
                    .lock()
                    .unwrap()
                    .push(format!("{} {}", req.method(), req.uri()));
                next.run(req).await
            }
        },
    ));
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok((addr, hits, handle))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires local Chrome; validates sandboxed iframe ip:port preview runtime in real Chromium"]
async fn direct_target_preview_executes_modern_web_app_stack_inside_real_chrome_sandboxed_iframe()
-> TestResult {
    let chrome_bin = find_chrome_binary()?;
    let (upstream_addr, upstream_hits, upstream_handle) = spawn_chrome_e2e_upstream().await?;

    let result = fixture()
        .env("AGENA_SANDBOX", "disabled")
        .run(|case| async move {
            let http = case.http().await;
            let agena_base = http.base_url().trim_end_matches('/').to_owned();

            // Bind workbench host listener first so workbenchOrigin matches frame-ancestors in real Chrome.
            let host_listener = TcpListener::bind("127.0.0.1:0").await?;
            let host_addr = host_listener.local_addr()?;
            let workbench_origin = format!("http://{host_addr}");
            let host_hits = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
            let host_hits_get = host_hits.clone();

            let grant: Value = http
                .send_json(
                    Method::POST,
                    "/api/v1/workbench/preview/target/access",
                    &json!({
                        "targetUrl": format!("{upstream_addr}/app"),
                        "workbenchOrigin": workbench_origin,
                    }),
                )
                .await?
                .require_success()?
                .json()?;
            let preview_path = grant["url"]
                .as_str()
                .context("missing target preview url")?
                .to_owned();
            let iframe_src = format!("{agena_base}{preview_path}");

            let (report_tx, mut report_rx) = tokio::sync::mpsc::unbounded_channel::<Value>();
            let host_html = format!(
                concat!(
                    "<!doctype html><html><head><meta charset=\"utf-8\"></head><body>",
                    "<script>",
                    "window.addEventListener('message', function(e) {{",
                    "  if (e.data && e.data.type === 'agena-chrome-preview-report') {{",
                    "    fetch('/report', {{ method: 'POST', headers: {{ 'content-type': 'application/json' }}, body: JSON.stringify(e.data) }});",
                    "  }}",
                    "}});",
                    "</script>",
                    "<iframe id=\"preview\" sandbox=\"allow-scripts allow-forms allow-downloads allow-popups allow-modals\" src=\"{iframe_src}\"></iframe>",
                    "</body></html>"
                ),
                iframe_src = iframe_src
            );

            let host_app = Router::new()
                .route("/", get(move || {
                    host_hits_get.lock().unwrap().push("GET /".to_owned());
                    let body = host_html.clone();
                    async move { Html(body) }
                }))
                .route(
                    "/report",
                    post(move |axum::Json(payload): axum::Json<Value>| {
                        let tx = report_tx.clone();
                        async move {
                            let _ = tx.send(payload);
                            axum::Json(json!({ "received": true }))
                        }
                    }),
                );
            let host_handle = tokio::spawn(async move {
                let _ = axum::serve(host_listener, host_app).await;
            });

            let chrome_profile = case.paths().root.join("chrome-profile");
            tokio::fs::create_dir_all(&chrome_profile).await?;
            let mut child = tokio::process::Command::new(&chrome_bin)
                .arg("--headless=new")
                .arg("--no-sandbox")
                .arg("--password-store=basic")
                .arg("--no-proxy-server")
                .arg("--disable-gpu")
                .arg("--disable-dev-shm-usage")
                .arg("--no-first-run")
                .arg("--no-default-browser-check")
                .arg("--disable-background-networking")
                .arg("--disable-component-update")
                .arg("--disable-sync")
                .arg("--disable-extensions")
                .arg("--remote-debugging-address=127.0.0.1")
                .arg("--remote-debugging-port=0")
                .arg(format!("--user-data-dir={}", chrome_profile.display()))
                .arg("about:blank")
                .env("HOME", &case.paths().root)
                .env_remove("http_proxy")
                .env_remove("https_proxy")
                .env_remove("HTTP_PROXY")
                .env_remove("HTTPS_PROXY")
                .env_remove("all_proxy")
                .env_remove("ALL_PROXY")
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .kill_on_drop(true)
                .spawn()
                .with_context(|| format!("spawn Chrome at {}", chrome_bin.display()))?;

            let active_port_file = chrome_profile.join("DevToolsActivePort");
            let mut cdp_port: Option<u16> = None;
            for _ in 0..100 {
                if let Ok(raw) = tokio::fs::read_to_string(&active_port_file).await
                    && let Some(first_line) = raw.lines().next()
                    && let Ok(port) = first_line.trim().parse::<u16>()
                    && port > 0
                {
                    cdp_port = Some(port);
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            let cdp_port = cdp_port.context("timed out waiting for Chrome DevToolsActivePort")?;
            let cdp_http = reqwest::Client::builder().no_proxy().build()?;
            let cdp_tab: Value = cdp_http
                .put(format!("http://127.0.0.1:{cdp_port}/json/new?about:blank"))
                .send()
                .await
                .context("open tab via Chrome DevTools HTTP endpoint")?
                .error_for_status()
                .context("Chrome /json/new returned error status")?
                .json()
                .await
                .context("parse Chrome /json/new JSON")?;
            let ws_debug_url = cdp_tab["webSocketDebuggerUrl"]
                .as_str()
                .context("missing webSocketDebuggerUrl in /json/new response")?;
            let (mut cdp_ws, _) = connect_async(ws_debug_url)
                .await
                .context("connect to Chrome CDP WebSocket")?;
            cdp_ws
                .send(ClientWsMessage::Text(
                    json!({
                        "id": 1,
                        "method": "Page.navigate",
                        "params": { "url": format!("http://{host_addr}/") }
                    })
                    .to_string()
                    .into(),
                ))
                .await
                .context("send CDP Page.navigate")?;
            let nav_reply = tokio::time::timeout(Duration::from_secs(5), cdp_ws.next()).await;
            let _ = nav_reply;

            let report = match tokio::time::timeout(Duration::from_secs(10), report_rx.recv()).await
            {
                Ok(Some(rep)) => rep,
                other => {
                    let status = child.try_wait().ok().flatten();
                    let _ = child.kill().await;
                    host_handle.abort();
                    let h_hits = host_hits.lock().unwrap().clone();
                    let u_hits = upstream_hits.lock().unwrap().clone();
                    anyhow::bail!(
                        "Chrome sandboxed iframe report did not arrive ({other:?}), chrome_status={status:?}, host_hits={h_hits:?}, upstream_hits={u_hits:?}"
                    );
                }
            };

            let _ = child.kill().await;
            host_handle.abort();

            ensure!(
                report["ok"] == true,
                "Chrome sandboxed iframe runtime failed at step {:?}: error={:?}, full={report}",
                report["results"]["step"],
                report["error"]
            );

            let r = &report["results"];
            let expected_up_origin = format!("http://{upstream_addr}");
            ensure!(r["windowOrigin"] == "null", "iframe must execute in opaque null origin: {r}");
            ensure!(r["importmapTag"] == "importmap-ok", "importmap failed: {r}");
            ensure!(r["minDep"] == "minified-esm-ok", "minified whitespace-free ESM import failed: {r}");
            ensure!(r["nextDataHref"] == "/keep-exact", "__NEXT_DATA__ corrupted: {r}");
            ensure!(r["lazyAnswer"] == 42, "template dynamic import failed: {r}");
            ensure!(r["storageOk"] == true, "storage/cookie shim failed: {r}");
            ensure!(r["pwaGuardsOk"] == true, "navigator.serviceWorker / window.caches opaque-origin guard failed: {r}");
            ensure!(r["historyNoThrow"] == true, "history pushState/replaceState threw: {r}");
            ensure!(
                r["serverCookieJar"] == "chrome_sid=ok_777",
                "server-side cookie jar across 302 text/html redirect failed: {r}"
            );
            ensure!(
                r["fetchString"]["origin"] == expected_up_origin
                    && r["fetchString"]["auth"] == "Bearer fetch-jwt"
                    && r["fetchString"]["cookie"] == "chrome_sid=ok_777"
                    && r["fetchString"]["secFetchSite"] == "same-origin"
                    && r["fetchString"]["body"] == r#"{"via":"fetch-string"}"#,
                "fetch(string, POST) failed: {r}"
            );
            ensure!(
                r["fetchRequestObj"]["origin"] == expected_up_origin
                    && r["fetchRequestObj"]["auth"] == "Bearer req2-jwt"
                    && r["fetchRequestObj"]["cookie"] == "chrome_sid=ok_777"
                    && r["fetchRequestObj"]["body"] == r#"{"via":"new-request-h1"}"#,
                "fetch(new Request(req1), POST) over HTTP/1.1 failed: {r}"
            );
            ensure!(
                r["partialHasRewrittenHx"] == true && r["partialNoShim"] == true,
                "HTMX HTML partial fetch failed: {r}"
            );
            ensure!(
                r["xhrEcho"]["origin"] == expected_up_origin
                    && r["xhrEcho"]["auth"] == "Bearer xhr-jwt"
                    && r["xhrEcho"]["cookie"] == "chrome_sid=ok_777"
                    && r["xhrEcho"]["body"] == r#"{"via":"xhr"}"#,
                "XHR POST failed: {r}"
            );
            ensure!(r["dynamicScriptOk"] == true, "dynamic <script> injection failed: {r}");
            ensure!(r["wsReply1"] == "echo:root-ws", "root WebSocket failed: {r}");
            ensure!(r["wsReply2"] == "echo:vite-hmr-ws", "Vite HMR host:port WebSocket failed: {r}");
            ensure!(r["sseMsg"] == "sse-hello", "EventSource SSE failed: {r}");
            ensure!(r["workerReply"] == "worker:job1", "Blob Worker trampoline failed: {r}");
            ensure!(
                r["modWorkerReply"]
                    == "modworker:importmap-ok:true:Bearer worker-jwt:chrome_sid=ok_777:job2",
                "Module Worker ESM trampoline + worker-internal relative & root fetch failed: {r}"
            );

            Ok(())
        })
        .await;

    upstream_handle.abort();
    result
}
