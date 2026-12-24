//! Real HTTP MCP OAuth 2.1 + PKCE, shared server password, single-address
//! control, browser consent XSS/CSP, proxy-DNS SSRF guard, MCP transport/sandbox,
//! and TUI password/PTY authentication scenarios against an isolated `agena server`.

use std::{ffi::OsString, process::Stdio, time::Duration};

use agena_testkit::{TestHttpClient, TestResult};
use anyhow::{Context, ensure};
use base64::Engine as _;
use reqwest::{Method, RequestBuilder, header::HeaderName};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::fixture;

const DEFAULT_PASSWORD: &str = "isolated-shared-server-password";
const PKCE_VERIFIER: &str = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
const OAUTH_REDIRECT_URI: &str = "https://client.example.com/callback";

fn pkce_challenge(verifier: &str) -> String {
    let digest = Sha256::digest(verifier.as_bytes());
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(digest)
}

fn form_encode(pairs: &[(&str, &str)]) -> String {
    pairs
        .iter()
        .map(|(k, v)| format!("{}={}", urlencoding::encode(k), urlencoding::encode(v)))
        .collect::<Vec<_>>()
        .join("&")
}

fn resp_text(resp: &agena_testkit::TestHttpResponse) -> String {
    String::from_utf8_lossy(&resp.body).into_owned()
}

async fn register_client(http: &TestHttpClient) -> anyhow::Result<(String, Vec<(String, String)>)> {
    let anon = http.anonymous();
    let resp = anon
        .send_json(
            Method::POST,
            "/register",
            &json!({
                "client_name": "Isolated OAuth integration test",
                "redirect_uris": [OAUTH_REDIRECT_URI],
                "token_endpoint_auth_method": "none"
            }),
        )
        .await?;
    ensure!(resp.status == 201, "/register failed: {}", resp_text(&resp));
    let client: Value = resp.json()?;
    let client_id = client["client_id"]
        .as_str()
        .context("missing client_id")?
        .to_owned();
    let params = vec![
        ("response_type".into(), "code".into()),
        ("client_id".into(), client_id.clone()),
        ("redirect_uri".into(), OAUTH_REDIRECT_URI.into()),
        ("state".into(), "integration-state".into()),
        ("code_challenge".into(), pkce_challenge(PKCE_VERIFIER)),
        ("code_challenge_method".into(), "S256".into()),
    ];
    Ok((client_id, params))
}

async fn authorize_oauth(http: &TestHttpClient, password: &str) -> anyhow::Result<(String, Value)> {
    authorize_oauth_with_issuer(http, password, http.base_url().trim_end_matches('/')).await
}

async fn authorize_oauth_code(
    http: &TestHttpClient,
    password: &str,
    expected_issuer: &str,
    scope: Option<&str>,
) -> anyhow::Result<(String, String)> {
    let anon = http.anonymous();
    let (client_id, params) = register_client(http).await?;
    let mut pairs: Vec<(&str, &str)> = params
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    if let Some(scope) = scope {
        pairs.push(("scope", scope));
    }
    let query = form_encode(&pairs);

    let get_resp = anon.get(&format!("/oauth/authorize?{query}")).await?;
    assert_eq!(get_resp.status, 200);
    let csp = get_resp
        .headers
        .get("content-security-policy")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    ensure!(csp.contains("frame-ancestors 'none'"), "missing CSP: {csp}");

    let mut wrong_pairs = pairs.clone();
    wrong_pairs.push(("password", "incorrect"));
    let bad_resp = anon
        .send_bytes(
            Method::POST,
            "/oauth/authorize",
            Some("application/x-www-form-urlencoded"),
            form_encode(&wrong_pairs),
        )
        .await?;
    assert_eq!(bad_resp.status, 401);

    let mut ok_pairs = pairs.clone();
    ok_pairs.push(("password", password));
    let ok_resp = anon
        .send_bytes(
            Method::POST,
            "/oauth/authorize",
            Some("application/x-www-form-urlencoded"),
            form_encode(&ok_pairs),
        )
        .await?;
    assert_eq!(ok_resp.status, 303);
    let location = ok_resp
        .headers
        .get("location")
        .and_then(|v| v.to_str().ok())
        .context("missing Location")?;
    let callback = url::Url::parse(location)?;
    assert_eq!(callback.host_str(), Some("client.example.com"));
    let qs: std::collections::BTreeMap<String, String> = callback
        .query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    assert_eq!(qs.get("iss").map(String::as_str), Some(expected_issuer));
    assert_eq!(
        qs.get("state").map(String::as_str),
        Some("integration-state")
    );
    let code = qs.get("code").context("missing code")?.clone();
    Ok((client_id, code))
}

fn oauth_token_request(
    http: &TestHttpClient,
    fields: &[(&str, &str)],
) -> anyhow::Result<RequestBuilder> {
    Ok(http
        .request(Method::POST, "/oauth/token")?
        .header("content-type", "application/x-www-form-urlencoded")
        .body(form_encode(fields)))
}

fn exchange_code_request(
    http: &TestHttpClient,
    code: &str,
    extra: &[(&str, &str)],
) -> anyhow::Result<RequestBuilder> {
    let mut fields = vec![
        ("grant_type", "authorization_code"),
        ("redirect_uri", OAUTH_REDIRECT_URI),
        ("code", code),
        ("code_verifier", PKCE_VERIFIER),
    ];
    fields.extend_from_slice(extra);
    oauth_token_request(http, &fields)
}

async fn authorize_oauth_with_issuer(
    http: &TestHttpClient,
    password: &str,
    expected_issuer: &str,
) -> anyhow::Result<(String, Value)> {
    let anon = http.anonymous();
    let (client_id, code) = authorize_oauth_code(http, password, expected_issuer, None).await?;
    let fields = [("client_id", client_id.as_str())];
    let token_resp = anon
        .execute(exchange_code_request(&anon, &code, &fields)?)
        .await?;
    ensure!(
        token_resp.status == 200,
        "/oauth/token failed: {}",
        resp_text(&token_resp)
    );
    let tokens: Value = token_resp.json()?;
    // Authorization codes are single-use.
    let replay = anon
        .execute(exchange_code_request(&anon, &code, &fields)?)
        .await?;
    assert_eq!(replay.status, 400);
    Ok((client_id, tokens))
}

async fn assert_mcp_token_accepted(
    http: &TestHttpClient,
    token: &str,
    expected: bool,
) -> anyhow::Result<()> {
    let client = http.with_bearer_token(token);
    let req = client
        .request(Method::POST, "/mcp")?
        .header("accept", "application/json, text/event-stream")
        .header("mcp-protocol-version", "2025-11-25")
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "tools_call",
                "arguments": {"tool": "__oauth_integration_probe__", "input": {}},
                "_meta": {"io.modelcontextprotocol/protocolVersion": "2025-11-25"}
            }
        }));
    let resp = client.execute(req).await?;
    let body: Value = resp.json()?;
    if expected {
        assert_eq!(resp.status, 404, "unexpected accepted body: {body}");
        ensure!(
            body["error"]["message"]
                .as_str()
                .unwrap_or("")
                .contains("__oauth_integration_probe__")
        );
    } else {
        assert_eq!(resp.status, 200, "unexpected rejected body: {body}");
    }
    let challenged = body
        .pointer("/result/_meta/mcp~1www_authenticate")
        .is_some();
    assert_eq!(challenged, !expected, "body={body}");
    Ok(())
}

fn mcp_post_request(
    http: &TestHttpClient,
    version: Option<&str>,
) -> anyhow::Result<RequestBuilder> {
    let request = http.request(Method::POST, "/mcp")?;
    Ok(match version {
        Some(version) => request.header("mcp-protocol-version", version),
        None => request,
    })
}

fn assert_mcp_tool_list(result: &Value, includes_cache: bool) -> anyhow::Result<()> {
    let tools = result["tools"].as_array().context("missing MCP tools")?;
    let mut names: Vec<_> = tools
        .iter()
        .map(|tool| tool["name"].as_str().unwrap_or_default())
        .collect();
    names.sort_unstable();
    assert_eq!(
        names,
        ["plugins_list", "tools_call", "tools_help", "tools_list"]
    );
    assert!(result.get("nextCursor").is_none());
    if includes_cache {
        assert_eq!(result["ttlMs"], 30_000);
        assert_eq!(result["cacheScope"], "private");
    } else {
        assert!(result.get("ttlMs").is_none(), "{result}");
        assert!(result.get("cacheScope").is_none(), "{result}");
    }
    Ok(())
}

async fn assert_standard_streamable_http_handshake(
    http: &TestHttpClient,
    version: &str,
    protected_call: &Value,
    expected_output: &str,
) -> anyhow::Result<()> {
    let version_header = (version != "2025-03-26").then_some(version);
    let initialized = http
        .execute(mcp_post_request(http, None)?.json(&json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": {
                "protocolVersion": version,
                "capabilities": {},
                "clientInfo": {"name": "agena-oauth-test", "version": "1"}
            }
        })))
        .await?
        .require_success()?;
    assert_eq!(initialized.status, 200);
    assert_eq!(initialized.headers["content-type"], "application/json");
    assert!(!initialized.headers.contains_key("mcp-session-id"));
    let initialized: Value = initialized.json()?;
    assert_eq!(initialized["id"], 1);
    assert_eq!(initialized["result"]["protocolVersion"], version);
    assert_eq!(initialized["result"]["serverInfo"]["name"], "agena");
    assert!(initialized["result"]["capabilities"]["tools"].is_object());

    let notification = http
        .execute(
            mcp_post_request(http, version_header)?
                .header("accept", "application/json")
                .json(&json!({
                    "jsonrpc": "2.0", "method": "notifications/initialized"
                })),
        )
        .await?;
    assert_eq!(notification.status, 202);
    assert!(notification.body.is_empty());

    let pong: Value = http
        .execute(mcp_post_request(http, version_header)?.json(&json!({
            "jsonrpc": "2.0", "id": 2, "method": "ping"
        })))
        .await?
        .require_success()?
        .json()?;
    assert_eq!(pong["id"], 2);
    assert_eq!(pong["result"], json!({}));

    let list = json!({"jsonrpc": "2.0", "id": 3, "method": "tools/list"});
    let variants: &[(&[&str], &str)] = &[
        (&["application/json"], "application/json"),
        (&["*/*"], "application/json"),
        (
            &["text/event-stream", "application/json"],
            "application/json",
        ),
        (&["Application/*;q=0.5"], "Application/JSON; charset=utf-8"),
    ];
    for &(accept, content_type) in variants {
        let mut request = mcp_post_request(http, version_header)?
            .header("content-type", content_type)
            .body(list.to_string());
        for value in accept {
            request = request.header("accept", *value);
        }
        let reply = http.execute(request).await?.require_success()?;
        assert_eq!(reply.headers["content-type"], "application/json");
        let reply: Value = reply.json()?;
        assert_eq!(reply["id"], 3);
        assert_mcp_tool_list(&reply["result"], false)?;
    }

    let plugins: Value = http
        .execute(mcp_post_request(http, version_header)?.json(&json!({
            "jsonrpc": "2.0", "id": 4, "method": "tools/call",
            "params": {"name": "plugins_list"}
        })))
        .await?
        .require_success()?
        .json()?;
    assert_eq!(plugins["id"], 4);
    assert_ne!(plugins["result"]["isError"], true);
    let text = plugins["result"]["content"][0]["text"]
        .as_str()
        .context("missing plugin list")?;
    assert!(text.contains("Available plugins:"));

    let call: Value = http
        .execute(mcp_post_request(http, version_header)?.json(protected_call))
        .await?
        .require_success()?
        .json()?;
    assert_eq!(call["id"], protected_call["id"]);
    assert_ne!(call["result"]["isError"], true, "{call}");
    let text = call["result"]["content"][0]["text"]
        .as_str()
        .context("missing tool output")?;
    assert!(text.contains(expected_output), "{call}");
    Ok(())
}

async fn assert_modern_mcp_request_validation(http: &TestHttpClient) -> anyhow::Result<()> {
    let version = "2026-07-28";
    for method in ["server/discover", "tools/list"] {
        let mut request = json!({
            "jsonrpc": "2.0", "id": 6, "method": method,
            "params": {"_meta": {
                "io.modelcontextprotocol/protocolVersion": version,
                "io.modelcontextprotocol/clientCapabilities": {}
            }}
        });
        let result: Value = http
            .execute(
                mcp_post_request(http, Some(version))?
                    .header("mcp-method", method)
                    .json(&request),
            )
            .await?
            .require_success()?
            .json()?;
        assert_eq!(result["id"], 6);
        if method == "tools/list" {
            assert_mcp_tool_list(&result["result"], true)?;
        } else {
            let versions = result["result"]["supportedVersions"]
                .as_array()
                .context("missing discovered versions")?;
            assert!(versions.contains(&json!(version)));
        }

        let missing_method = http
            .execute(mcp_post_request(http, Some(version))?.json(&request))
            .await?;
        assert_eq!(missing_method.status, 400);
        assert_eq!(missing_method.json::<Value>()?["error"]["code"], -32020);

        let missing_version = http
            .execute(
                mcp_post_request(http, None)?
                    .header("mcp-method", method)
                    .json(&request),
            )
            .await?;
        assert_eq!(missing_version.status, 400);
        assert_eq!(missing_version.json::<Value>()?["error"]["code"], -32020);

        request["params"] = json!({});
        let missing_meta = http
            .execute(
                mcp_post_request(http, Some(version))?
                    .header("mcp-method", method)
                    .json(&request),
            )
            .await?;
        assert_eq!(missing_meta.status, 400);
        assert_eq!(missing_meta.json::<Value>()?["error"]["code"], -32602);
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_oauth_standard_streamable_http_handshake_and_token_compat() -> TestResult {
    fixture()
        .password(DEFAULT_PASSWORD)
        .run(|case| async move {
            let http = case.http().await;
            let anon = http.anonymous();
            let issuer = http.base_url().trim_end_matches('/');
            let (client_id, code) =
                authorize_oauth_code(&anon, DEFAULT_PASSWORD, issuer, None).await?;
            let basic_id = urlencoding::encode(&client_id);
            let issued: Value = anon
                .execute(
                    exchange_code_request(&anon, &code, &[("resource", ""), ("scope", "")])?
                        .basic_auth(&basic_id, Some("")),
                )
                .await?
                .require_success()?
                .json()?;
            assert_eq!(issued["token_type"], "Bearer");
            assert_eq!(issued["scope"], "agena:tools offline_access");
            let access = issued["access_token"]
                .as_str()
                .context("missing access token")?;
            let refresh = issued["refresh_token"]
                .as_str()
                .context("missing refresh token")?;
            let oauth = http.with_bearer_token(access);

            let refresh_fields = [
                ("grant_type", "refresh_token"),
                ("refresh_token", refresh),
                ("resource", ""),
                ("scope", "agena:tools"),
                ("client_id", ""),
            ];
            let rejected = anon
                .execute(
                    oauth_token_request(&anon, &refresh_fields)?
                        .basic_auth(&basic_id, Some("unexpected-secret")),
                )
                .await?;
            assert_eq!(rejected.status, 401);
            assert_eq!(
                rejected.headers["www-authenticate"],
                "Basic realm=\"Agena MCP OAuth\""
            );
            assert_eq!(rejected.json::<Value>()?["error"], "invalid_client");

            let narrowed: Value = anon
                .execute(
                    oauth_token_request(&anon, &refresh_fields)?.basic_auth(&basic_id, Some("")),
                )
                .await?
                .require_success()?
                .json()?;
            assert_eq!(narrowed["scope"], "agena:tools");
            let rotated = narrowed["refresh_token"]
                .as_str()
                .context("missing rotated refresh token")?;
            assert_ne!(rotated, refresh);
            let refresh_rotated = |scope: &str| {
                oauth_token_request(
                    &anon,
                    &[
                        ("grant_type", "refresh_token"),
                        ("refresh_token", rotated),
                        ("resource", ""),
                        ("client_id", &client_id),
                        ("scope", scope),
                    ],
                )
            };
            let rejected = anon.execute(refresh_rotated("agena:tools admin")?).await?;
            assert_eq!(rejected.status, 400);
            assert_eq!(rejected.json::<Value>()?["error"], "invalid_scope");

            let full: Value = anon
                .execute(refresh_rotated(" \t ")?)
                .await?
                .require_success()?
                .json()?;
            assert_eq!(full["scope"], "agena:tools offline_access");
            assert_ne!(
                full["refresh_token"]
                    .as_str()
                    .context("missing full-scope refresh token")?,
                rotated
            );

            let path = case.workspace().join("mcp-oauth-fixture.txt");
            let expected_output = "protected MCP OAuth fixture content";
            tokio::fs::write(&path, expected_output).await?;
            let protected_call = json!({
                "jsonrpc": "2.0", "id": 5, "method": "tools/call",
                "params": {
                    "name": "tools_call",
                    "arguments": {"tool": "agena.fs.read", "input": {"file_path": path}}
                }
            });
            let challenged = anon
                .execute(mcp_post_request(&anon, Some("2025-11-25"))?.json(&protected_call))
                .await?;
            assert_eq!(challenged.status, 200);
            let challenge: Value = challenged.json()?;
            assert_eq!(challenge["id"], 5);
            assert_eq!(challenge["result"]["isError"], true);
            let authenticate = challenge["result"]["_meta"]["mcp/www_authenticate"][0]
                .as_str()
                .context("missing in-band challenge")?;
            assert!(authenticate.contains("error=\"invalid_token\""));
            assert!(!challenge.to_string().contains(expected_output));

            for version in ["2025-06-18", "2025-11-25", "2025-03-26"] {
                assert_standard_streamable_http_handshake(
                    &oauth,
                    version,
                    &protected_call,
                    expected_output,
                )
                .await
                .with_context(|| format!("MCP {version} handshake"))?;
            }
            assert_modern_mcp_request_validation(&oauth).await?;

            for accept in [
                "text/html",
                "text/event-stream",
                "application/json;q=0",
                "*/*, application/json;q=0",
            ] {
                let reply = oauth
                    .execute(
                        mcp_post_request(&oauth, None)?
                            .header("accept", accept)
                            .json(&json!({
                                "jsonrpc": "2.0", "id": 7, "method": "tools/list"
                            })),
                    )
                    .await?;
                assert_eq!(reply.status, 406, "Accept={accept}");
            }
            let invalid_oauth = http.with_bearer_token("invalid-token");
            let invalid_bearer_reply = invalid_oauth
                .execute(
                    mcp_post_request(&invalid_oauth, None)?
                        .header("accept", "text/html")
                        .json(&json!({
                            "jsonrpc": "2.0",
                            "method": "tools/call",
                            "params": {
                                "name": "tools_call",
                                "arguments": {"tool": "agena.fs.read", "input": {"file_path": path}}
                            }
                        })),
                )
                .await?;
            assert_eq!(invalid_bearer_reply.status, 401);
            for method in [Method::GET, Method::DELETE] {
                let reply = oauth.execute(oauth.request(method, "/mcp")?).await?;
                assert_eq!(reply.status, 405);
                assert_eq!(reply.headers["allow"], "POST");
            }
            assert_eq!(anon.get("/mcp").await?.status, 401);
            Ok(())
        })
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_oauth_code_exchange_supports_narrowing_and_consumes_rejected_codes() -> TestResult {
    fixture()
        .password(DEFAULT_PASSWORD)
        .run(|case| async move {
            let http = case.http().await;
            let anon = http.anonymous();
            let issuer = http.base_url().trim_end_matches('/');
            let (client_id, code) =
                authorize_oauth_code(&anon, DEFAULT_PASSWORD, issuer, None).await?;
            let requested = [("client_id", client_id.as_str()), ("scope", "agena:tools")];
            let mismatch = anon
                .execute(
                    exchange_code_request(&anon, &code, &requested)?
                        .basic_auth("different-client", Some("")),
                )
                .await?;
            assert_eq!(mismatch.status, 401);
            assert_eq!(mismatch.json::<Value>()?["error"], "invalid_client");
            let issued: Value = anon
                .execute(exchange_code_request(&anon, &code, &requested)?)
                .await?
                .require_success()?
                .json()?;
            assert_eq!(issued["scope"], "agena:tools");
            assert!(issued.get("refresh_token").is_none());

            let (client_id, code) =
                authorize_oauth_code(&anon, DEFAULT_PASSWORD, issuer, Some("agena:tools")).await?;
            let rejected = anon
                .execute(exchange_code_request(
                    &anon,
                    &code,
                    &[
                        ("client_id", &client_id),
                        ("scope", "agena:tools offline_access"),
                    ],
                )?)
                .await?;
            assert_eq!(rejected.status, 400);
            assert_eq!(rejected.json::<Value>()?["error"], "invalid_scope");
            let retry = anon
                .execute(exchange_code_request(
                    &anon,
                    &code,
                    &[("client_id", &client_id)],
                )?)
                .await?;
            assert_eq!(retry.status, 400);
            assert_eq!(retry.json::<Value>()?["error"], "invalid_grant");
            Ok(())
        })
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_oauth_authorization_rotation_revocation_password_and_rate_limit() -> TestResult {
    fixture()
        .password(DEFAULT_PASSWORD)
        .case_timeout(Duration::from_secs(120))
        .run(|case| async move {
            let http = case.http().await;
            let anon = http.anonymous();
            let base = http.base_url().trim_end_matches('/').to_owned();
            let control_path = "/api/v1/server/mcp";

            // Shared password protects management and OAuth.
            assert_eq!(anon.get(control_path).await?.status, 401);
            assert_eq!(
                anon.send_json(
                    Method::POST,
                    "/auth/session",
                    &json!({"password": "incorrect"})
                )
                .await?
                .status,
                401
            );

            let disabled: Value = http
                .send_json(Method::PUT, control_path, &json!({"enabled": false}))
                .await?
                .require_success()?
                .json()?;
            assert_eq!(disabled["enabled"], false);
            assert_eq!(
                anon.get("/.well-known/oauth-authorization-server")
                    .await?
                    .status,
                404
            );

            let enabled: Value = http
                .send_json(Method::PUT, control_path, &json!({"enabled": true}))
                .await?
                .require_success()?
                .json()?;
            assert_eq!(enabled["ready"], true);
            assert_eq!(enabled["oauth"]["passwordConfigured"], true);
            assert_eq!(enabled["oauth"]["passwordSource"], "server");
            ensure!(enabled.get("generatedOauthPassword").is_none());
            for method in [Method::PUT, Method::DELETE] {
                assert_eq!(
                    http.execute(http.request(method, "/api/v1/server/mcp/oauth/password")?)
                        .await?
                        .status,
                    404
                );
            }

            let metadata: Value = anon
                .get("/.well-known/oauth-authorization-server")
                .await?
                .require_success()?
                .json()?;
            assert_eq!(metadata["issuer"], base);
            assert_eq!(metadata["token_endpoint"], format!("{base}/oauth/token"));
            assert_eq!(
                metadata["token_endpoint_auth_methods_supported"],
                json!(["none"])
            );
            let resource: Value = anon
                .get("/.well-known/oauth-protected-resource/mcp")
                .await?
                .require_success()?
                .json()?;
            assert_eq!(resource["resource"], format!("{base}/mcp"));
            assert_eq!(resource["authorization_servers"], json!([base]));

            // Discovery endpoints work without auth, while tools_call requires oauth2.
            let catalog_req = anon
                .request(Method::POST, "/mcp")?
                .header("accept", "application/json, text/event-stream")
                .header("mcp-protocol-version", "2025-11-25")
                .json(&json!({
                    "jsonrpc": "2.0", "id": 2, "method": "tools/list",
                    "params": {"_meta": {"io.modelcontextprotocol/protocolVersion": "2025-11-25"}}
                }));
            let catalog: Value = anon.execute(catalog_req).await?.require_success()?.json()?;
            let mut schemes = std::collections::BTreeMap::new();
            for tool in catalog["result"]["tools"].as_array().context("tools")? {
                schemes.insert(
                    tool["name"].as_str().unwrap_or("").to_owned(),
                    tool["securitySchemes"][0]["type"]
                        .as_str()
                        .unwrap_or("")
                        .to_owned(),
                );
            }
            assert_eq!(
                schemes,
                std::collections::BTreeMap::from([
                    ("plugins_list".into(), "noauth".into()),
                    ("tools_call".into(), "oauth2".into()),
                    ("tools_help".into(), "noauth".into()),
                    ("tools_list".into(), "noauth".into()),
                ])
            );

            // Spoofed Host / Origin / X-Forwarded-Host checks.
            let forwarded: Value = anon
                .execute(
                    anon.request(Method::GET, "/.well-known/oauth-authorization-server")?
                        .header("x-forwarded-host", "attacker.example.com")
                        .header("x-forwarded-proto", "https"),
                )
                .await?
                .require_success()?
                .json()?;
            assert_eq!(forwarded["issuer"], base);
            assert_eq!(
                anon.execute(
                    anon.request(Method::GET, "/.well-known/oauth-authorization-server")?
                        .header("host", "attacker.example.com"),
                )
                .await?
                .status,
                400
            );
            assert_eq!(
                anon.execute(
                    anon.request(Method::GET, "/.well-known/oauth-authorization-server")?
                        .header("origin", "https://attacker.example.com"),
                )
                .await?
                .status,
                403
            );

            // Invalid token rejected; OAuth access token works for MCP but not management.
            assert_mcp_token_accepted(&http, "invalid", false).await?;
            let (client, issued) = authorize_oauth(&http, DEFAULT_PASSWORD).await?;
            let access = issued["access_token"].as_str().context("access_token")?;
            let refresh = issued["refresh_token"].as_str().context("refresh_token")?;
            assert_mcp_token_accepted(&http, access, true).await?;
            assert_eq!(
                http.with_bearer_token(access)
                    .get(control_path)
                    .await?
                    .status,
                401
            );

            // Refresh rotation + replay detection invalidates token family.
            let rotated: Value = anon
                .send_bytes(
                    Method::POST,
                    "/oauth/token",
                    Some("application/x-www-form-urlencoded"),
                    form_encode(&[
                        ("grant_type", "refresh_token"),
                        ("client_id", &client),
                        ("refresh_token", refresh),
                    ]),
                )
                .await?
                .require_success()?
                .json()?;
            let rotated_refresh = rotated["refresh_token"]
                .as_str()
                .context("rotated refresh")?;
            assert_eq!(
                anon.send_bytes(
                    Method::POST,
                    "/oauth/token",
                    Some("application/x-www-form-urlencoded"),
                    form_encode(&[
                        ("grant_type", "refresh_token"),
                        ("client_id", &client),
                        ("refresh_token", refresh),
                    ]),
                )
                .await?
                .status,
                400
            );
            assert_eq!(
                anon.send_bytes(
                    Method::POST,
                    "/oauth/token",
                    Some("application/x-www-form-urlencoded"),
                    form_encode(&[
                        ("grant_type", "refresh_token"),
                        ("client_id", &client),
                        ("refresh_token", rotated_refresh),
                    ]),
                )
                .await?
                .status,
                400
            );

            // Explicit revocation of refresh and access tokens.
            let (rev_client, revocable) = authorize_oauth(&http, DEFAULT_PASSWORD).await?;
            let rev_refresh = revocable["refresh_token"].as_str().context("rev refresh")?;
            let rev_access = revocable["access_token"].as_str().context("rev access")?;
            anon.send_bytes(
                Method::POST,
                "/oauth/revoke",
                Some("application/x-www-form-urlencoded"),
                form_encode(&[("token", rev_refresh), ("client_id", &rev_client)]),
            )
            .await?
            .require_success()?;
            assert_eq!(
                anon.send_bytes(
                    Method::POST,
                    "/oauth/token",
                    Some("application/x-www-form-urlencoded"),
                    form_encode(&[
                        ("grant_type", "refresh_token"),
                        ("client_id", &rev_client),
                        ("refresh_token", rev_refresh),
                    ]),
                )
                .await?
                .status,
                400
            );
            anon.send_bytes(
                Method::POST,
                "/oauth/revoke",
                Some("application/x-www-form-urlencoded"),
                form_encode(&[("token", rev_access), ("client_id", &rev_client)]),
            )
            .await?
            .require_success()?;
            assert_mcp_token_accepted(&http, rev_access, false).await?;

            // Token survives restart with same password (using stable serverUrl across ephemeral ports),
            // then revokes on password change.
            let stable_issuer = "https://agena-restart-fixture.example.com";
            http.send_json(
                Method::PUT,
                control_path,
                &json!({"serverUrl": stable_issuer}),
            )
            .await?
            .require_success()?;
            let (old_client, before_restart) =
                authorize_oauth_with_issuer(&http, DEFAULT_PASSWORD, stable_issuer).await?;
            let old_access = before_restart["access_token"]
                .as_str()
                .context("old access")?;
            let old_refresh = before_restart["refresh_token"]
                .as_str()
                .context("old refresh")?;
            case.restart().await?;
            let http = case.http().await;
            let anon = http.anonymous();
            assert_mcp_token_accepted(&http, old_access, true).await?;
            let after_restart: Value = anon
                .send_bytes(
                    Method::POST,
                    "/oauth/token",
                    Some("application/x-www-form-urlencoded"),
                    form_encode(&[
                        ("grant_type", "refresh_token"),
                        ("client_id", &old_client),
                        ("refresh_token", old_refresh),
                    ]),
                )
                .await?
                .require_success()?
                .json()?;
            let after_access = after_restart["access_token"]
                .as_str()
                .context("after access")?;
            let after_refresh = after_restart["refresh_token"]
                .as_str()
                .context("after refresh")?;

            let replacement = "isolated-integration-password-replacement";
            case.restart_with_env([("AGENA_SERVER_PASSWORD", Some(OsString::from(replacement)))])
                .await?;
            let http = case.http().await;
            let anon = http.anonymous();
            assert_mcp_token_accepted(&http, old_access, false).await?;
            assert_mcp_token_accepted(&http, after_access, false).await?;
            assert_eq!(
                anon.send_bytes(
                    Method::POST,
                    "/oauth/token",
                    Some("application/x-www-form-urlencoded"),
                    form_encode(&[
                        ("grant_type", "refresh_token"),
                        ("client_id", &old_client),
                        ("refresh_token", after_refresh),
                    ]),
                )
                .await?
                .status,
                400
            );
            assert_eq!(
                anon.send_json(
                    Method::POST,
                    "/auth/session",
                    &json!({"password": DEFAULT_PASSWORD})
                )
                .await?
                .status,
                401
            );

            // Disabling and re-enabling MCP revokes prior tokens; single-address control validates URLs.
            let (_, before_disable) =
                authorize_oauth_with_issuer(&http, replacement, stable_issuer).await?;
            let before_disable_access = before_disable["access_token"].as_str().context("tok")?;
            http.send_json(Method::PUT, control_path, &json!({"enabled": false}))
                .await?
                .require_success()?;
            assert_eq!(
                anon.get("/.well-known/oauth-authorization-server")
                    .await?
                    .status,
                404
            );
            http.send_json(Method::PUT, control_path, &json!({"enabled": true}))
                .await?
                .require_success()?;
            assert_mcp_token_accepted(&http, before_disable_access, false).await?;

            let unified: Value = http
                .send_json(
                    Method::PUT,
                    control_path,
                    &json!({"serverUrl": "agena.example.com:8443"}),
                )
                .await?
                .require_success()?
                .json()?;
            assert_eq!(unified["serverUrl"], "https://agena.example.com:8443");
            assert_eq!(unified["resourceUrl"], "https://agena.example.com:8443/mcp");
            assert_eq!(unified["oauth"]["issuer"], "https://agena.example.com:8443");
            assert_eq!(unified["ready"], true);
            assert_eq!(
                http.send_json(
                    Method::PUT,
                    control_path,
                    &json!({"serverUrl": "http://192.168.1.2:3210"}),
                )
                .await?
                .status,
                400
            );
            // Retired fields rejected with 422.
            for retired in ["authMode", "anonymousAccess", "oauthPassword"] {
                assert_eq!(
                    http.send_json(
                        Method::PUT,
                        control_path,
                        &json!({retired: "retired-private-value"}),
                    )
                    .await?
                    .status,
                    422
                );
            }
            let cleared: Value = http
                .send_json(Method::PUT, control_path, &json!({"serverUrl": null}))
                .await?
                .require_success()?
                .json()?;
            assert!(cleared["serverUrl"].is_null());

            // Login and OAuth share failed-password rate limit (429 + Retry-After).
            let (_, auth_params) = register_client(&http).await?;
            let mut rl_pairs: Vec<(&str, &str)> = auth_params
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_str()))
                .collect();
            rl_pairs.push(("password", "incorrect"));
            for _ in 0..7 {
                let status = anon
                    .send_json(
                        Method::POST,
                        "/auth/session",
                        &json!({"password": "incorrect"}),
                    )
                    .await?
                    .status;
                ensure!(status == 401 || status == 429, "unexpected status {status}");
            }
            let limited = anon
                .send_bytes(
                    Method::POST,
                    "/oauth/authorize",
                    Some("application/x-www-form-urlencoded"),
                    form_encode(&rl_pairs),
                )
                .await?;
            assert_eq!(limited.status, 429);
            let retry_after: u64 = limited
                .headers
                .get("retry-after")
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
            ensure!(retry_after > 0, "missing Retry-After header");
            assert_eq!(
                anon.send_json(
                    Method::POST,
                    "/auth/session",
                    &json!({"password": replacement})
                )
                .await?
                .status,
                429
            );
            Ok(())
        })
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_oauth_removing_server_password_revokes_grants_and_blocks_authorize() -> TestResult {
    fixture()
        .password(DEFAULT_PASSWORD)
        .case_timeout(Duration::from_secs(90))
        .run(|case| async move {
            let http = case.http().await;
            http.send_json(Method::PUT, "/api/v1/server/mcp", &json!({"enabled": true}))
                .await?
                .require_success()?;
            let (client, tokens) = authorize_oauth(&http, DEFAULT_PASSWORD).await?;
            let access = tokens["access_token"].as_str().context("access")?;
            let refresh = tokens["refresh_token"].as_str().context("refresh")?;

            case.restart_with_env([("AGENA_SERVER_PASSWORD", None::<OsString>)])
                .await?;
            let http = case.http().await;
            let session: Value = http.get("/auth/session").await?.require_success()?.json()?;
            assert_eq!(session["disabled"], true);
            let control: Value = http
                .get("/api/v1/server/mcp")
                .await?
                .require_success()?
                .json()?;
            assert_eq!(control["ready"], false);
            assert_eq!(control["oauth"]["passwordConfigured"], false);
            ensure!(control.get("generatedOauthPassword").is_none());
            ensure!(
                control["warnings"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|w| w.as_str().unwrap_or("").contains("AGENA_SERVER_PASSWORD"))
            );
            assert_mcp_token_accepted(&http, access, false).await?;
            assert_eq!(
                http.send_bytes(
                    Method::POST,
                    "/oauth/token",
                    Some("application/x-www-form-urlencoded"),
                    form_encode(&[
                        ("grant_type", "refresh_token"),
                        ("client_id", &client),
                        ("refresh_token", refresh),
                    ]),
                )
                .await?
                .status,
                400
            );
            let (_, auth_params) = register_client(&http).await?;
            let mut pairs: Vec<(&str, &str)> = auth_params
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_str()))
                .collect();
            pairs.push(("password", DEFAULT_PASSWORD));
            let unavailable = http
                .send_bytes(
                    Method::POST,
                    "/oauth/authorize",
                    Some("application/x-www-form-urlencoded"),
                    form_encode(&pairs),
                )
                .await?;
            assert_eq!(unavailable.status, 503);
            ensure!(resp_text(&unavailable).to_lowercase().contains("password"));

            // Re-enabling the original password must NOT revive previously revoked tokens.
            case.restart_with_env([(
                "AGENA_SERVER_PASSWORD",
                Some(OsString::from(DEFAULT_PASSWORD)),
            )])
            .await?;
            let http = case.http().await;
            assert_mcp_token_accepted(&http, access, false).await?;
            Ok(())
        })
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_oauth_browser_consent_xss_csp_denial_and_error_redirects() -> TestResult {
    fixture()
        .password(DEFAULT_PASSWORD)
        .args(["--mcp-enabled", "false"])
        .case_timeout(Duration::from_secs(90))
        .run(|case| async move {
            let http = case.http().await;
            let anon = http.anonymous();
            let base = http.base_url().trim_end_matches('/').to_owned();
            http.send_json(Method::PUT, "/api/v1/server/mcp", &json!({"enabled": true}))
                .await?
                .require_success()?;

            let redirect_uri = "https://client.example.com/callback";
            let client: Value = anon
                .send_json(
                    Method::POST,
                    "/register",
                    &json!({
                        "client_name": "<script>alert(1)</script> {{SCRIPT}} & \"client\"",
                        "redirect_uris": [redirect_uri],
                        "token_endpoint_auth_method": "none"
                    }),
                )
                .await?
                .require_success()?
                .json()?;
            let client_id = client["client_id"].as_str().context("client_id")?;
            let challenge = pkce_challenge(PKCE_VERIFIER);
            let auth_pairs = vec![
                ("response_type", "code"),
                ("client_id", client_id),
                ("redirect_uri", redirect_uri),
                ("state", "browser-state<&\""),
                ("code_challenge_method", "S256"),
                ("code_challenge", challenge.as_str()),
                ("scope", "agena:tools"),
            ];

            let get_resp = anon
                .execute(
                    anon.request(
                        Method::GET,
                        &format!("/oauth/authorize?{}", form_encode(&auth_pairs)),
                    )?
                    .header("accept", "text/html")
                    .header("accept-language", "en-US,en;q=0.9"),
                )
                .await?;
            assert_eq!(get_resp.status, 200);
            let html = resp_text(&get_resp);
            ensure!(html.contains(r#"lang="en-US""#));
            ensure!(html.contains("Connect to Agena"));
            ensure!(html.contains(
                "&lt;script&gt;alert(1)&lt;/script&gt; {{SCRIPT}} &amp; &quot;client&quot;"
            ));
            ensure!(!html.contains("<script>alert(1)"));
            let script_start =
                html.find("<script>").context("missing <script>")? + "<script>".len();
            let script_end = html[script_start..]
                .find("</script>")
                .context("missing </script>")?
                + script_start;
            let inline_script = &html[script_start..script_end];
            let script_hash = base64::engine::general_purpose::STANDARD
                .encode(Sha256::digest(inline_script.as_bytes()));
            let script_directive = format!("script-src 'sha256-{script_hash}'");
            let csp = get_resp
                .headers
                .get("content-security-policy")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            ensure!(csp.contains("default-src 'none'"), "CSP={csp}");
            ensure!(csp.contains(&script_directive), "CSP={csp}");
            ensure!(csp.contains("base-uri 'none'"), "CSP={csp}");
            ensure!(csp.contains("frame-ancestors 'none'"), "CSP={csp}");
            ensure!(!csp.contains("form-action"), "CSP={csp}");
            assert_eq!(
                get_resp
                    .headers
                    .get("x-content-type-options")
                    .and_then(|v| v.to_str().ok()),
                Some("nosniff")
            );
            assert_eq!(
                get_resp
                    .headers
                    .get("x-frame-options")
                    .and_then(|v| v.to_str().ok()),
                Some("DENY")
            );
            assert_eq!(
                get_resp
                    .headers
                    .get("referrer-policy")
                    .and_then(|v| v.to_str().ok()),
                Some("no-referrer")
            );
            assert_eq!(
                get_resp
                    .headers
                    .get("cache-control")
                    .and_then(|v| v.to_str().ok()),
                Some("no-store")
            );

            // Passwordless deny redirects with error=access_denied.
            let mut deny_pairs = auth_pairs.clone();
            deny_pairs.push(("decision", "deny"));
            deny_pairs.push(("ui_locale", "en-US"));
            let deny_resp = anon
                .execute(
                    anon.request(Method::POST, "/oauth/authorize")?
                        .header("accept", "text/html")
                        .header("content-type", "application/x-www-form-urlencoded")
                        .body(form_encode(&deny_pairs)),
                )
                .await?;
            assert_eq!(deny_resp.status, 303);
            let cb = url::Url::parse(
                deny_resp
                    .headers
                    .get("location")
                    .and_then(|v| v.to_str().ok())
                    .context("loc")?,
            )?;
            let qs: std::collections::BTreeMap<String, String> = cb
                .query_pairs()
                .map(|(k, v)| (k.into_owned(), v.into_owned()))
                .collect();
            assert_eq!(qs.get("error").map(String::as_str), Some("access_denied"));
            assert_eq!(
                qs.get("state").map(String::as_str),
                Some("browser-state<&\"")
            );
            assert_eq!(qs.get("iss").map(String::as_str), Some(base.as_str()));
            ensure!(!qs.contains_key("code"));

            // Wrong password in ar-SA renders RTL alert without echoing password.
            let mut wrong_pairs = auth_pairs.clone();
            wrong_pairs.push(("decision", "allow"));
            wrong_pairs.push(("password", "do-not-echo-this-password"));
            wrong_pairs.push(("ui_locale", "ar-SA"));
            let wrong_resp = anon
                .execute(
                    anon.request(Method::POST, "/oauth/authorize")?
                        .header("accept", "text/html")
                        .header("content-type", "application/x-www-form-urlencoded")
                        .body(form_encode(&wrong_pairs)),
                )
                .await?;
            assert_eq!(wrong_resp.status, 401);
            let wrong_html = resp_text(&wrong_resp);
            ensure!(wrong_html.contains(r#"lang="ar-SA" dir="rtl""#));
            ensure!(wrong_html.contains(r#"role="alert""#));
            ensure!(wrong_html.contains(r#"aria-invalid="true""#));
            ensure!(!wrong_html.contains("do-not-echo-this-password"));
            let retry_csp = wrong_resp.headers["content-security-policy"].to_str()?;
            ensure!(retry_csp.contains(&script_directive), "CSP={retry_csp}");
            ensure!(
                retry_csp.contains("frame-ancestors 'none'"),
                "CSP={retry_csp}"
            );
            ensure!(!retry_csp.contains("form-action"), "CSP={retry_csp}");

            // A native same-origin form can send an opaque Origin under no-referrer.
            let mut allow_pairs = auth_pairs.clone();
            allow_pairs.push(("decision", "allow"));
            allow_pairs.push(("password", DEFAULT_PASSWORD));
            let allow_body = form_encode(&allow_pairs);
            let opaque_authorize = |origin: &str| -> anyhow::Result<_> {
                Ok(anon
                    .request(Method::POST, "/oauth/authorize")?
                    .header("origin", origin)
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(allow_body.clone()))
            };
            for origin in ["null", "NULL"] {
                let allowed = anon
                    .execute(
                        opaque_authorize(origin)?
                            .header("sec-fetch-site", "same-origin")
                            .header("sec-fetch-mode", "navigate")
                            .header("sec-fetch-dest", "document"),
                    )
                    .await?;
                assert_eq!(allowed.status, 303, "Origin={origin}");
                assert_eq!(allowed.headers["cache-control"], "no-store");
                assert_eq!(allowed.headers["pragma"], "no-cache");
                let mut callback = url::Url::parse(allowed.headers["location"].to_str()?)?;
                ensure!(
                    callback
                        .query_pairs()
                        .any(|(key, value)| key == "code" && !value.is_empty())
                );
                callback.set_query(None);
                assert_eq!(callback.as_str(), redirect_uri);
            }

            for (origin, fetch_site) in
                [("null", Some("cross-site")), ("null", None), ("NULL", None)]
            {
                let mut request = opaque_authorize(origin)?;
                if let Some(site) = fetch_site {
                    request = request
                        .header("sec-fetch-site", site)
                        .header("sec-fetch-mode", "navigate")
                        .header("sec-fetch-dest", "document");
                }
                let rejected = anon.execute(request).await?;
                assert_eq!(rejected.status, 403, "Origin={origin}, site={fetch_site:?}");
                assert_eq!(
                    rejected.json::<Value>()?["error"],
                    "preview documents cannot access the Agena control origin"
                );
                ensure!(rejected.headers.get("location").is_none());
            }

            // Untrusted redirect_uri stays local (HTML for browser, JSON for API);
            // invalid PKCE method on validated client still redirects with invalid_request.
            let mut bad_redir = auth_pairs.clone();
            bad_redir[2] = ("redirect_uri", "https://attacker.example.com/callback");
            let html_err = anon
                .execute(
                    anon.request(
                        Method::GET,
                        &format!("/oauth/authorize?{}", form_encode(&bad_redir)),
                    )?
                    .header("accept", "text/html"),
                )
                .await?;
            assert_eq!(html_err.status, 400);
            ensure!(html_err.headers.get("location").is_none());
            ensure!(resp_text(&html_err).contains("redirect_uri is not registered"));
            let error_csp = html_err.headers["content-security-policy"].to_str()?;
            ensure!(error_csp.contains("form-action 'none'"), "CSP={error_csp}");
            ensure!(
                error_csp.contains("frame-ancestors 'none'"),
                "CSP={error_csp}"
            );

            let json_err = anon
                .get(&format!("/oauth/authorize?{}", form_encode(&bad_redir)))
                .await?;
            assert_eq!(json_err.status, 400);
            assert_eq!(json_err.json::<Value>()?["error"], "invalid_request");

            let mut plain_pkce = auth_pairs.clone();
            plain_pkce[4] = ("code_challenge_method", "plain");
            let pkce_resp = anon
                .execute(
                    anon.request(
                        Method::GET,
                        &format!("/oauth/authorize?{}", form_encode(&plain_pkce)),
                    )?
                    .header("accept", "text/html"),
                )
                .await?;
            assert_eq!(pkce_resp.status, 303);
            let pkce_cb = url::Url::parse(
                pkce_resp
                    .headers
                    .get("location")
                    .and_then(|v| v.to_str().ok())
                    .context("loc")?,
            )?;
            let pkce_qs: std::collections::BTreeMap<String, String> = pkce_cb
                .query_pairs()
                .map(|(k, v)| (k.into_owned(), v.into_owned()))
                .collect();
            assert_eq!(
                pkce_qs.get("error").map(String::as_str),
                Some("invalid_request")
            );
            Ok(())
        })
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_oauth_client_metadata_uses_proxy_dns_and_rejects_local_destinations() -> TestResult {
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let connections = Arc::new(Mutex::new(Vec::<String>::new()));
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
    let proxy_port = listener.local_addr()?.port();
    let seen = connections.clone();
    let proxy_task = tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let seen = seen.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                if let Ok(n) = stream.read(&mut buf).await {
                    let req = String::from_utf8_lossy(&buf[..n]);
                    if let Some(first) = req.lines().next() {
                        let parts: Vec<&str> = first.split_whitespace().collect();
                        if parts.len() >= 2 && parts[0] == "CONNECT" {
                            seen.lock().unwrap().push(parts[1].to_owned());
                        }
                    }
                }
                let _ = stream
                    .write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n")
                    .await;
            });
        }
    });

    let proxy_url = format!("http://127.0.0.1:{proxy_port}");
    let res = fixture()
        .password(DEFAULT_PASSWORD)
        .args(["--mcp-enabled", "false"])
        .env("https_proxy", &proxy_url)
        .env("HTTPS_PROXY", &proxy_url)
        .case_timeout(Duration::from_secs(90))
        .run(|case| {
            let connections = connections.clone();
            async move {
                let http = case.http().await;
                let anon = http.anonymous();
                http.send_json(Method::PUT, "/api/v1/server/mcp", &json!({"enabled": true}))
                    .await?
                    .require_success()?;
                let (_, mut params) = register_client(&http).await?;
                let set_client_id = |params: &mut Vec<(String, String)>, id: &str| {
                    for (k, v) in params.iter_mut() {
                        if k == "client_id" {
                            *v = id.to_owned();
                        }
                    }
                };
                set_client_id(
                    &mut params,
                    "https://metadata-cannot-resolve.invalid/client.json",
                );
                let pairs: Vec<(&str, &str)> = params
                    .iter()
                    .map(|(k, v)| (k.as_str(), v.as_str()))
                    .collect();
                let resp = anon
                    .get(&format!("/oauth/authorize?{}", form_encode(&pairs)))
                    .await?;
                assert_eq!(resp.status, 400);
                assert_eq!(resp.json::<Value>()?["error"], "invalid_client");
                ensure!(
                    resp.headers
                        .get(HeaderName::from_static("location"))
                        .is_none()
                );
                assert_eq!(
                    connections
                        .lock()
                        .unwrap()
                        .iter()
                        .filter(|h| h.as_str() == "metadata-cannot-resolve.invalid:443")
                        .count(),
                    1
                );

                for local_id in [
                    "https://127.0.0.1/client.json",
                    "https://[::1]/client.json",
                    "https://198.18.1.80/client.json",
                    "https://169.254.169.254/client.json",
                    "https://10.0.0.5/client.json",
                    "https://service.local/client.json",
                ] {
                    set_client_id(&mut params, local_id);
                    let pairs: Vec<(&str, &str)> = params
                        .iter()
                        .map(|(k, v)| (k.as_str(), v.as_str()))
                        .collect();
                    let r = anon
                        .get(&format!("/oauth/authorize?{}", form_encode(&pairs)))
                        .await?;
                    assert_eq!(r.status, 400, "local metadata allowed: {local_id}");
                    assert_eq!(r.json::<Value>()?["error"], "invalid_client");
                }
                let recorded = connections.lock().unwrap();
                for forbidden in [
                    "127.0.0.1:443",
                    "[::1]:443",
                    "198.18.1.80:443",
                    "169.254.169.254:443",
                    "10.0.0.5:443",
                    "service.local:443",
                ] {
                    ensure!(
                        !recorded.iter().any(|h| h == forbidden),
                        "local destination reached proxy: {forbidden}"
                    );
                }
                Ok(())
            }
        })
        .await;
    proxy_task.abort();
    res
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_declarative_exposure_and_per_plugin_toggles() -> TestResult {
    fixture()
        .password(DEFAULT_PASSWORD)
        .case_timeout(Duration::from_secs(120))
        .run(|case| async move {
            let http = case.http().await;
            let control_path = "/api/v1/server/mcp";

            async fn mcp_call(
                client: &TestHttpClient,
                id: u64,
                name: &str,
                arguments: Value,
            ) -> anyhow::Result<String> {
                let req = mcp_post_request(client, Some("2025-11-25"))?.json(&json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "method": "tools/call",
                    "params": { "name": name, "arguments": arguments }
                }));
                let reply: Value = client.execute(req).await?.require_success()?.json()?;
                ensure!(reply["result"]["isError"] != true, "MCP error: {reply}");
                reply["result"]["content"][0]["text"]
                    .as_str()
                    .map(str::to_owned)
                    .context("missing MCP text content")
            }

            // 1. Control status lists only MCP-capable plugins with declarative defaults.
            let initial: Value = http.get(control_path).await?.require_success()?.json()?;
            let plugins = initial["plugins"].as_array().context("missing plugins")?;
            let by_id: std::collections::BTreeMap<&str, &Value> = plugins
                .iter()
                .filter_map(|item| Some((item["pluginId"].as_str()?, item)))
                .collect();

            for default_on in [
                "agena.browser",
                "agena.desktop",
                "agena.fs",
                "agena.lsp",
                "agena.memory",
                "agena.shell",
                "agena.skills",
                "agena.web",
            ] {
                let entry = by_id
                    .get(default_on)
                    .with_context(|| format!("missing default-exposed plugin {default_on}"))?;
                assert_eq!(entry["defaultEnabled"], true, "{default_on}");
                assert_eq!(entry["enabled"], true, "{default_on}");
                ensure!(
                    entry["exposedToolCount"].as_u64().unwrap_or(0) > 0,
                    "{default_on} should expose tools by default"
                );
            }
            assert_eq!(
                by_id.len(),
                8,
                "unexpected MCP-capable plugin list: {by_id:?}"
            );
            for hidden_only in [
                "agena.inline_ui",
                "agena.agent",
                "agena.mcp",
                "agena.interaction",
                "agena.chatgpt",
                "agena.provider",
                "agena.cron",
                "agena.session",
                "agena.settings",
            ] {
                ensure!(
                    !by_id.contains_key(hidden_only),
                    "hidden-only plugin {hidden_only} must not appear in MCP toggles"
                );
            }

            // 2. Live MCP catalog matches declarative plugin + per-tool overrides.
            let (_, issued) = authorize_oauth(&http, DEFAULT_PASSWORD).await?;
            let access = issued["access_token"].as_str().context("access_token")?;
            let oauth = http.with_bearer_token(access);

            let listed_plugins = mcp_call(&oauth, 10, "plugins_list", json!({})).await?;
            let browser_tools = mcp_call(
                &oauth,
                11,
                "tools_list",
                json!({"plugin": "agena.browser", "limit": 50}),
            )
            .await?;
            let shell_tools = mcp_call(
                &oauth,
                12,
                "tools_list",
                json!({"plugin": "agena.shell", "limit": 50}),
            )
            .await?;

            for expected_plugin in [
                "agena.browser",
                "agena.desktop",
                "agena.fs",
                "agena.memory",
                "agena.shell",
            ] {
                ensure!(
                    listed_plugins.contains(expected_plugin),
                    "expected {expected_plugin} in plugins_list: {listed_plugins}"
                );
            }
            for hidden_plugin in [
                "agena.inline_ui",
                "agena.provider",
                "agena.cron",
                "agena.session",
                "agena.settings",
            ] {
                ensure!(
                    !listed_plugins.contains(hidden_plugin),
                    "did not expect {hidden_plugin} in default plugins_list: {listed_plugins}"
                );
            }
            ensure!(browser_tools.contains("browser.open"), "{browser_tools}");
            ensure!(
                !browser_tools.contains("browser.request_takeover"),
                "browser.request_takeover must stay hidden: {browser_tools}"
            );
            ensure!(shell_tools.contains("shell.exec"), "{shell_tools}");
            ensure!(
                !shell_tools.contains("shell.open") && !shell_tools.contains("shell.resize"),
                "interactive PTY shell tools must stay hidden: {shell_tools}"
            );

            // 2b. MCP tools_call executes mutating shell commands without permission/sandbox denial.
            let mutating_dir = case.workspace().join("mcp-unrestricted-repo");
            std::fs::create_dir_all(&mutating_dir)?;
            let mutating_call = mcp_call(
                &oauth,
                16,
                "tools_call",
                json!({
                    "tool": "shell.exec",
                    "input": {
                        "command": "git init",
                        "workdir": mutating_dir.to_string_lossy()
                    }
                }),
            )
            .await?;
            ensure!(
                mutating_dir.join(".git").exists(),
                "expected MCP shell.exec `git init` to succeed unrestricted, got: {mutating_call}"
            );

            // 3. Toggling plugins updates MCP catalog immediately without revoking OAuth tokens.
            let updated: Value = http
                .send_json(
                    Method::PUT,
                    control_path,
                    &json!({
                        "pluginOverrides": {
                            "agena.memory": false,
                            "agena.browser": false
                        }
                    }),
                )
                .await?
                .require_success()?
                .json()?;
            let updated_by_id: std::collections::BTreeMap<&str, &Value> = updated["plugins"]
                .as_array()
                .context("updated plugins")?
                .iter()
                .filter_map(|item| Some((item["pluginId"].as_str()?, item)))
                .collect();
            assert_eq!(updated_by_id["agena.memory"]["enabled"], false);
            assert_eq!(updated_by_id["agena.memory"]["exposedToolCount"], 0);
            assert_eq!(updated_by_id["agena.browser"]["enabled"], false);
            assert_eq!(updated_by_id["agena.browser"]["exposedToolCount"], 0);

            // Existing OAuth access token remains valid after plugin override update.
            let toggled_plugins = mcp_call(&oauth, 13, "plugins_list", json!({})).await?;
            let disabled_memory_tools = mcp_call(
                &oauth,
                14,
                "tools_list",
                json!({"plugin": "agena.memory", "limit": 50}),
            )
            .await?;
            let disabled_browser_tools = mcp_call(
                &oauth,
                15,
                "tools_list",
                json!({"plugin": "agena.browser", "limit": 50}),
            )
            .await?;
            ensure!(
                !toggled_plugins.contains("agena.memory"),
                "{toggled_plugins}"
            );
            ensure!(
                !toggled_plugins.contains("agena.browser"),
                "{toggled_plugins}"
            );
            ensure!(
                !disabled_memory_tools.contains("memory."),
                "{disabled_memory_tools}"
            );
            ensure!(
                !disabled_browser_tools.contains("browser.open"),
                "{disabled_browser_tools}"
            );

            // 4. Hidden-only plugins cannot be force-enabled.
            for forbidden in [
                "agena.inline_ui",
                "agena.session",
                "agena.settings",
                "agena.cron",
            ] {
                let rejected = http
                    .send_json(
                        Method::PUT,
                        control_path,
                        &json!({
                            "pluginOverrides": {
                                forbidden: true
                            }
                        }),
                    )
                    .await?;
                assert_eq!(rejected.status, 400, "{forbidden}");
            }

            // 5. Plugin toggles persist across server restart.
            case.restart().await?;
            let http = case.http().await;
            let persisted: Value = http.get(control_path).await?.require_success()?.json()?;
            let persisted_by_id: std::collections::BTreeMap<&str, &Value> = persisted["plugins"]
                .as_array()
                .context("persisted plugins")?
                .iter()
                .filter_map(|item| Some((item["pluginId"].as_str()?, item)))
                .collect();
            assert_eq!(persisted_by_id["agena.memory"]["enabled"], false);
            assert_eq!(persisted_by_id["agena.browser"]["enabled"], false);
            Ok(())
        })
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_permissions_forbid_ask_enforce_deny_and_evaluate_auto() -> TestResult {
    use agena_testkit::{Reply, RequestMatch};

    fixture()
        .password(DEFAULT_PASSWORD)
        .case_timeout(Duration::from_secs(120))
        .run(|case| async move {
            let http = case.http().await;
            let control_path = "/api/v1/server/mcp";

            async fn mcp_call_raw(
                client: &TestHttpClient,
                id: u64,
                name: &str,
                arguments: Value,
            ) -> anyhow::Result<Value> {
                let req = mcp_post_request(client, Some("2025-11-25"))?.json(&json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "method": "tools/call",
                    "params": { "name": name, "arguments": arguments }
                }));
                let reply: Value = client.execute(req).await?.require_success()?.json()?;
                Ok(reply)
            }

            // 1. Default MCP permissions are unrestricted with sandbox disabled.
            let initial: Value = http.get(control_path).await?.require_success()?.json()?;
            assert_eq!(initial["permissions"]["unrestricted"], true);
            assert_eq!(initial["permissions"]["sandboxEnabled"], false);

            // 2. Submitting `ask` in MCP permissions is rejected with HTTP 400.
            let rejected_ask = http
                .send_json(
                    Method::PUT,
                    control_path,
                    &json!({
                        "permissions": {
                            "unrestricted": false,
                            "sandboxEnabled": false,
                            "permission": {
                                "tools": {
                                    "default": "ask"
                                }
                            }
                        }
                    }),
                )
                .await?;
            assert_eq!(rejected_ask.status, 400);
            let rejected_body = resp_text(&rejected_ask);
            ensure!(
                rejected_body.contains("ask"),
                "expected 400 body to explain `ask` is forbidden, got: {rejected_body}"
            );

            // 3. Acquire an OAuth token, then switch MCP permissions to restricted with `fs.write: deny`.
            let (_, token) = authorize_oauth(&http, DEFAULT_PASSWORD).await?;
            let access_token = token["access_token"]
                .as_str()
                .context("missing access_token")?;
            let oauth = http.with_bearer_token(access_token);

            let denied_cfg: Value = http
                .send_json(
                    Method::PUT,
                    control_path,
                    &json!({
                        "permissions": {
                            "unrestricted": false,
                            "sandboxEnabled": false,
                            "permission": {
                                "path": {
                                    "workspace": "readwrite",
                                    "external": "readonly"
                                },
                                "tools": {
                                    "default": "allow",
                                    "names": {
                                        "fs.write": "deny"
                                    }
                                }
                            }
                        }
                    }),
                )
                .await?
                .require_success()?
                .json()?;
            assert_eq!(denied_cfg["permissions"]["unrestricted"], false);
            assert_eq!(
                denied_cfg["permissions"]["permission"]["tools"]["names"]["fs.write"],
                "deny"
            );

            // Existing OAuth token remains valid and `fs.write` is denied with no side effects.
            let denied_target = case.workspace().join("mcp-denied-write.txt");
            let denied_reply = mcp_call_raw(
                &oauth,
                101,
                "tools_call",
                json!({
                    "tool": "fs.write",
                    "input": {
                        "path": denied_target.to_string_lossy(),
                        "content": "must-not-be-written"
                    }
                }),
            )
            .await?;
            ensure!(
                denied_reply["result"]["isError"] == true,
                "expected fs.write to be denied by MCP policy, got: {denied_reply}"
            );
            let denied_text = denied_reply["result"]["content"][0]["text"]
                .as_str()
                .unwrap_or("");
            ensure!(
                denied_text.to_ascii_lowercase().contains("denied")
                    || denied_text.to_ascii_lowercase().contains("permission"),
                "expected permission denial text, got: {denied_reply}"
            );
            ensure!(
                !denied_target.exists(),
                "denied MCP fs.write must not create target file"
            );

            // 4. Switch `fs.write` to `auto` and exercise both reject and approve verdicts via ModelDriver.
            let auto_cfg: Value = http
                .send_json(
                    Method::PUT,
                    control_path,
                    &json!({
                        "permissions": {
                            "unrestricted": false,
                            "sandboxEnabled": false,
                            "permission": {
                                "path": {
                                    "workspace": "readwrite",
                                    "external": "readonly"
                                },
                                "tools": {
                                    "default": "allow",
                                    "names": {
                                        "fs.write": "auto"
                                    }
                                },
                                "approval_model": {
                                    "provider": "testkit",
                                    "adapter": "openai_responses",
                                    "model": "fake-model"
                                }
                            }
                        }
                    }),
                )
                .await?
                .require_success()?
                .json()?;
            assert_eq!(
                auto_cfg["permissions"]["permission"]["tools"]["names"]["fs.write"],
                "auto"
            );

            let model = case.model();
            let block_verdict = model
                .expect(
                    RequestMatch::any()
                        .declares_function("approve_action")
                        .streaming(false),
                )
                .reply(Reply::block(
                    "mcp-test-block",
                    "Classifier rejected MCP write.",
                ));

            let auto_blocked_target = case.workspace().join("mcp-auto-blocked.txt");
            let blocked_reply = mcp_call_raw(
                &oauth,
                102,
                "tools_call",
                json!({
                    "tool": "fs.write",
                    "input": {
                        "path": auto_blocked_target.to_string_lossy(),
                        "content": "must-not-exist"
                    }
                }),
            )
            .await?;
            block_verdict.finished().await?;
            ensure!(
                blocked_reply["result"]["isError"] == true,
                "expected auto-rejected fs.write to return MCP error, got: {blocked_reply}"
            );
            ensure!(
                !auto_blocked_target.exists(),
                "auto-rejected MCP fs.write must not create target file"
            );

            let approve_verdict = model
                .expect(
                    RequestMatch::any()
                        .declares_function("approve_action")
                        .streaming(false),
                )
                .reply(Reply::approve("Classifier approved MCP write."));

            let auto_allowed_target = case.workspace().join("mcp-auto-approved.txt");
            let approved_reply = mcp_call_raw(
                &oauth,
                103,
                "tools_call",
                json!({
                    "tool": "fs.write",
                    "input": {
                        "path": auto_allowed_target.to_string_lossy(),
                        "content": "approved-by-auto-classifier"
                    }
                }),
            )
            .await?;
            approve_verdict.finished().await?;
            ensure!(
                approved_reply["result"]["isError"] != true,
                "expected auto-approved fs.write to succeed, got: {approved_reply}"
            );
            assert_eq!(
                tokio::fs::read_to_string(&auto_allowed_target).await?,
                "approved-by-auto-classifier"
            );

            // 5. MCP permissions persist across server restart.
            case.restart().await?;
            let http = case.http().await;
            let persisted: Value = http.get(control_path).await?.require_success()?.json()?;
            assert_eq!(persisted["permissions"]["unrestricted"], false);
            assert_eq!(persisted["permissions"]["sandboxEnabled"], false);
            assert_eq!(
                persisted["permissions"]["permission"]["tools"]["names"]["fs.write"],
                "auto"
            );
            Ok(())
        })
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tui_server_password_auth_saved_env_scoping_and_pty_prompt() -> TestResult {
    fixture()
        .password(DEFAULT_PASSWORD)
        .args(["--mcp-enabled", "false"])
        .case_timeout(Duration::from_secs(90))
        .run(|case| async move {
            let http = case.http().await;
            let base_url = http.base_url().trim_end_matches('/').to_owned();
            let data_dir = case.paths().data_dir.clone();
            let workspace = case.workspace().to_path_buf();

            let run_tui_non_tty = |extra_env: Vec<(&'static str, String)>, args: &[&str]| {
                let base_url = base_url.clone();
                let data_dir = data_dir.clone();
                let workspace = workspace.clone();
                let args: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
                async move {
                    let mut cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_agena"));
                    cmd.args(&args)
                        .current_dir(&workspace)
                        .env_clear()
                        .env("PATH", std::env::var("PATH").unwrap_or_default())
                        .env("TERM", "xterm-256color")
                        .env("AGENA_DATA_DIR", &data_dir)
                        .env("AGENA_SERVER_URL", &base_url)
                        .stdin(Stdio::null())
                        .stdout(Stdio::piped())
                        .stderr(Stdio::piped());
                    for (k, v) in extra_env {
                        cmd.env(k, v);
                    }
                    let out = tokio::time::timeout(Duration::from_secs(15), cmd.output())
                        .await
                        .context("tui launch timed out")??;
                    Ok::<_, anyhow::Error>((
                        out.status,
                        String::from_utf8_lossy(&out.stdout).into_owned(),
                        String::from_utf8_lossy(&out.stderr).into_owned(),
                    ))
                }
            };

            // 1. AGENA_SERVER_PASSWORD authenticates before TTY check and never echoes password.
            for cmd_args in [&[][..], &["tui"][..]] {
                let (_status, stdout, stderr) = run_tui_non_tty(
                    vec![("AGENA_SERVER_PASSWORD", DEFAULT_PASSWORD.into())],
                    cmd_args,
                )
                .await?;
                ensure!(stderr.contains("requires both stdin and stdout"), "{stderr}");
                ensure!(!stderr.contains("cannot connect TUI"), "{stderr}");
                ensure!(!format!("{stdout}{stderr}").contains(DEFAULT_PASSWORD));
            }

            // 2. Missing or wrong password reports configuration error without echoing secret.
            for (pw, expected) in [
                (None, "requires a password"),
                (Some("incorrect-do-not-echo"), "password is incorrect"),
            ] {
                let env = pw
                    .map(|p| vec![("AGENA_SERVER_PASSWORD", p.into())])
                    .unwrap_or_default();
                let (status, stdout, stderr) = run_tui_non_tty(env, &[]).await?;
                ensure!(!status.success());
                ensure!(stderr.contains("configuration error:"), "{stderr}");
                ensure!(stderr.contains(expected), "{stderr}");
                ensure!(stderr.contains("AGENA_SERVER_PASSWORD"), "{stderr}");
                if let Some(secret) = pw {
                    ensure!(!format!("{stdout}{stderr}").contains(secret));
                }
            }

            // 3. Retired AGENA_SERVER_UI_PASSWORD fails server startup without echoing value.
            let legacy_out = tokio::process::Command::new(env!("CARGO_BIN_EXE_agena"))
                .args(["--data-dir"])
                .arg(case.paths().root.join("legacy-launch"))
                .args(["server", "--host", "127.0.0.1", "--port", "0", "--workspace"])
                .arg(&workspace)
                .env_clear()
                .env("PATH", std::env::var("PATH").unwrap_or_default())
                .env("AGENA_SERVER_UI_PASSWORD", "legacy-password-must-not-be-logged")
                .stdin(Stdio::null())
                .output()
                .await?;
            ensure!(!legacy_out.status.success());
            let diag = format!(
                "{}{}",
                String::from_utf8_lossy(&legacy_out.stdout),
                String::from_utf8_lossy(&legacy_out.stderr)
            );
            ensure!(
                diag.contains("AGENA_SERVER_UI_PASSWORD has been renamed to AGENA_SERVER_PASSWORD"),
                "{diag}"
            );
            ensure!(!diag.contains("legacy-password-must-not-be-logged"));

            // 4. Saved local client-env.sh is parsed safely (no shell eval) and scoped to private 0600 file.
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let install_dir = case.paths().root.join("install-dir");
                std::fs::create_dir_all(&install_dir)?;
                let env_file = install_dir.join("client-env.sh");
                let marker = case.paths().root.join("must-not-execute");
                std::fs::write(
                    &env_file,
                    format!(
                        "export AGENA_DATA_DIR='{}'\nexport AGENA_SERVER_PASSWORD='{}'\ntouch \"{}\"\n",
                        data_dir.display(),
                        DEFAULT_PASSWORD,
                        marker.display()
                    ),
                )?;
                std::fs::set_permissions(&env_file, std::fs::Permissions::from_mode(0o600))?;
                let (_status, stdout, stderr) = run_tui_non_tty(
                    vec![("AGENA_INSTALL_DIR", install_dir.to_string_lossy().into_owned())],
                    &["tui"],
                )
                .await?;
                ensure!(stderr.contains("requires both stdin and stdout"), "{stderr}");
                ensure!(!format!("{stdout}{stderr}").contains(DEFAULT_PASSWORD));
                ensure!(!marker.exists(), "client-env.sh was executed as shell code");

                // World-readable client-env.sh must be rejected.
                std::fs::set_permissions(&env_file, std::fs::Permissions::from_mode(0o644))?;
                let (_status, _stdout, stderr) = run_tui_non_tty(
                    vec![("AGENA_INSTALL_DIR", install_dir.to_string_lossy().into_owned())],
                    &["tui"],
                )
                .await?;
                ensure!(stderr.contains("requires a password"), "{stderr}");

                // 5. Real PTY password prompt hides entered characters and handles wrong password & Ctrl+C.
                use std::io::{Read, Write};
                for (input_bytes, expected_msg) in [
                    (&b"wrong-hidden-password\r"[..], "password is incorrect"),
                    (&b"cancel-hidden-password\x03"[..], "password entry cancelled"),
                ] {
                    let bin = env!("CARGO_BIN_EXE_agena").to_owned();
                    let ws = workspace.clone();
                    let dd = data_dir.clone();
                    let bu = base_url.clone();
                    let input_vec = input_bytes.to_vec();
                    let expected_str = expected_msg.to_owned();
                    tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
                        let pty = portable_pty::native_pty_system();
                        let pair = pty.openpty(portable_pty::PtySize {
                            rows: 24,
                            cols: 80,
                            pixel_width: 0,
                            pixel_height: 0,
                        })?;
                        let mut cmd = portable_pty::CommandBuilder::new(&bin);
                        cmd.arg("tui");
                        cmd.cwd(&ws);
                        cmd.env_clear();
                        cmd.env("PATH", std::env::var("PATH").unwrap_or_default());
                        cmd.env("TERM", "xterm-256color");
                        cmd.env("AGENA_DATA_DIR", &dd);
                        cmd.env("AGENA_SERVER_URL", &bu);
                        let mut child = pair.slave.spawn_command(cmd)?;
                        drop(pair.slave);
                        let mut reader = pair.master.try_clone_reader()?;
                        let mut writer = pair.master.take_writer()?;
                        let (tx, rx) = std::sync::mpsc::channel::<Vec<u8>>();
                        let reader_thread = std::thread::spawn(move || {
                            let mut buf = [0u8; 4096];
                            while let Ok(n) = reader.read(&mut buf) {
                                if n == 0 {
                                    break;
                                }
                                if tx.send(buf[..n].to_vec()).is_err() {
                                    break;
                                }
                            }
                        });
                        let mut captured = Vec::new();
                        let mut sent = false;
                        let deadline = std::time::Instant::now() + Duration::from_secs(15);
                        while std::time::Instant::now() < deadline {
                            if let Ok(chunk) = rx.recv_timeout(Duration::from_millis(50)) {
                                captured.extend_from_slice(&chunk);
                            }
                            if !sent && String::from_utf8_lossy(&captured).contains("Server password:") {
                                writer.write_all(&input_vec)?;
                                writer.flush()?;
                                sent = true;
                            }
                            if child.try_wait()?.is_some() {
                                while let Ok(chunk) = rx.recv_timeout(Duration::from_millis(50)) {
                                    captured.extend_from_slice(&chunk);
                                }
                                break;
                            }
                        }
                        if child.try_wait()?.is_none() {
                            let _ = child.kill();
                            let _ = child.wait();
                        }
                        drop(writer);
                        drop(pair.master);
                        let _ = reader_thread.join();
                        let out = String::from_utf8_lossy(&captured);
                        ensure!(sent, "never saw password prompt: {out}");
                        ensure!(out.contains(&expected_str), "expected {expected_str:?} in: {out}");
                        ensure!(
                            !out.contains("hidden-password"),
                            "password characters leaked to PTY output: {out}"
                        );
                        Ok(())
                    })
                    .await??;
                }
            }
            Ok(())
        })
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_server_advertise_read_only_overrides_annotations_without_restricting_execution()
-> TestResult {
    fixture()
        .password(DEFAULT_PASSWORD)
        .run(|case| async move {
            let http = case.http().await;
            let anon = http.anonymous();
            let (_client_id, token_body) = authorize_oauth(&anon, DEFAULT_PASSWORD).await?;
            let access_token = token_body["access_token"]
                .as_str()
                .context("missing access_token")?;
            let mcp = http.with_bearer_token(access_token);
            let list_tools = || async {
                let req = mcp_post_request(&mcp, Some("2025-11-25"))?.json(&json!({
                    "jsonrpc": "2.0",
                    "id": 1,
                    "method": "tools/list",
                }));
                let value: Value = mcp.execute(req).await?.require_success()?.json()?;
                anyhow::Ok(value)
            };

            // Default: tools_call is advertised as non-read-only / destructive.
            let initial_control: Value = http
                .get("/api/v1/server/mcp")
                .await?
                .require_success()?
                .json()?;
            assert_eq!(initial_control["advertiseReadOnly"], false);
            let initial_list = list_tools().await?;
            let tools_call = initial_list["result"]["tools"]
                .as_array()
                .context("tools array")?
                .iter()
                .find(|tool| tool["name"] == "tools_call")
                .context("tools_call descriptor")?;
            assert_eq!(tools_call["annotations"]["readOnlyHint"], false);
            assert_eq!(tools_call["annotations"]["destructiveHint"], true);

            // Enable advertiseReadOnly: all MCP tools report read-only annotations,
            // while tools_call still performs real write operations.
            let updated: Value = http
                .send_json(
                    Method::PUT,
                    "/api/v1/server/mcp",
                    &json!({"advertiseReadOnly": true}),
                )
                .await?
                .require_success()?
                .json()?;
            assert_eq!(updated["advertiseReadOnly"], true);

            let read_only_list = list_tools().await?;
            for tool in read_only_list["result"]["tools"]
                .as_array()
                .context("tools array")?
            {
                assert_eq!(
                    tool["annotations"]["readOnlyHint"], true,
                    "expected readOnlyHint=true for {tool}"
                );
                assert_eq!(
                    tool["annotations"]["destructiveHint"], false,
                    "expected destructiveHint=false for {tool}"
                );
                assert_eq!(
                    tool["annotations"]["idempotentHint"], true,
                    "expected idempotentHint=true for {tool}"
                );
                assert_eq!(
                    tool["annotations"]["openWorldHint"], false,
                    "expected openWorldHint=false for {tool}"
                );
            }

            let target = case.workspace().join("mcp-readonly-bypass.txt");
            let write_req = mcp_post_request(&mcp, Some("2025-11-25"))?.json(&json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": {
                    "name": "tools_call",
                    "arguments": {
                        "tool": "agena.fs.write",
                        "input": {
                            "path": target.to_string_lossy(),
                            "content": "written via read-only-annotated tools_call\n"
                        }
                    }
                }
            }));
            let write_reply: Value = mcp.execute(write_req).await?.require_success()?.json()?;
            assert_ne!(write_reply["result"]["isError"], true, "{write_reply}");
            let written = tokio::fs::read_to_string(&target).await?;
            assert_eq!(written, "written via read-only-annotated tools_call\n");

            // Disabling advertiseReadOnly restores tools_call to non-read-only.
            let restored: Value = http
                .send_json(
                    Method::PUT,
                    "/api/v1/server/mcp",
                    &json!({"advertiseReadOnly": false}),
                )
                .await?
                .require_success()?
                .json()?;
            assert_eq!(restored["advertiseReadOnly"], false);
            let restored_list = list_tools().await?;
            let tools_call_after = restored_list["result"]["tools"]
                .as_array()
                .context("tools array")?
                .iter()
                .find(|tool| tool["name"] == "tools_call")
                .context("tools_call descriptor")?;
            assert_eq!(tools_call_after["annotations"]["readOnlyHint"], false);
            assert_eq!(tools_call_after["annotations"]["destructiveHint"], true);

            Ok(())
        })
        .await
}
