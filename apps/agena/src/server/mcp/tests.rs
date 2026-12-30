use super::*;

#[test]
fn mcp_authority_uses_the_uri_only_when_host_is_absent() {
    let mut request = axum::http::Request::builder()
        .uri("https://agena.example.com:8443/mcp")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        mcp_request_authority(&request),
        Some("agena.example.com:8443")
    );
    request
        .headers_mut()
        .insert(header::HOST, HeaderValue::from_static("other.example.com"));
    assert_eq!(mcp_request_authority(&request), Some("other.example.com"));
    request
        .headers_mut()
        .insert(header::HOST, HeaderValue::from_bytes(&[0x80]).unwrap());
    assert_eq!(mcp_request_authority(&request), None);
    let request = axum::http::Request::builder()
        .uri("/mcp")
        .body(Body::empty())
        .unwrap();
    assert_eq!(mcp_request_authority(&request), None);
}

#[test]
fn mcp_post_accept_normalization_respects_field_lines_quality_and_specificity() {
    let cases: &[(&[&str], bool)] = &[
        (&[], true),
        (&[""], false),
        (&["application/json"], true),
        (&["text/event-stream", "Application/JSON; Q=0.5"], true),
        (&["text/html, */*"], true),
        (&["Application/*;q=0.1"], true),
        (&["text/event-stream"], false),
        (&["text/html"], false),
        (&["application/json;q=0"], false),
        (&["*/*", "application/json; q=0.000"], false),
        (&["application/*;q=0, */*;q=1"], false),
        (
            &["application/json;q=0.1, application/*;q=0, */*;q=0"],
            true,
        ),
        (&[r#"text/html; note="x,application/json; q=1""#], false),
        (&[r#"application/json; note="x;q=0"; q=1"#], true),
        (&["application/json;q=invalid"], false),
    ];
    for &(values, expected) in cases {
        let mut headers = HeaderMap::new();
        for value in values {
            headers.append(header::ACCEPT, value.parse().unwrap());
        }
        assert_eq!(
            normalize_mcp_post_media_headers(&mut headers),
            expected,
            "{values:?}"
        );
        if expected {
            assert_eq!(
                headers[header::ACCEPT],
                "application/json, text/event-stream"
            );
            assert_eq!(headers.get_all(header::ACCEPT).iter().count(), 1);
        }
    }
}

#[test]
fn mcp_post_content_type_normalizes_only_the_json_essence() {
    for (input, expected) in [
        ("Application/JSON", "application/json"),
        (
            " Application/JSON ; charset=utf-8",
            "application/json; charset=utf-8",
        ),
        (
            "application/json; charset=UTF-8",
            "application/json; charset=UTF-8",
        ),
        ("Application/JSON-Patch+JSON", "Application/JSON-Patch+JSON"),
        ("text/plain; charset=utf-8", "text/plain; charset=utf-8"),
    ] {
        let mut headers = HeaderMap::new();
        headers.insert(header::CONTENT_TYPE, input.parse().unwrap());
        assert!(normalize_mcp_post_media_headers(&mut headers));
        assert_eq!(headers[header::CONTENT_TYPE], expected);
    }
    let mut headers = HeaderMap::new();
    assert!(normalize_mcp_post_media_headers(&mut headers));
    assert!(!headers.contains_key(header::CONTENT_TYPE));
}

#[test]
fn token_client_id_accepts_empty_password_basic_with_a_form_encoded_id() {
    let decoded_id = "https://client.example/a b+c";
    let credentials = STANDARD.encode("https%3A%2F%2Fclient.example%2Fa+b%2Bc:");
    let mut headers = HeaderMap::new();
    headers.insert(
        header::AUTHORIZATION,
        format!("bAsIc {credentials}").parse().unwrap(),
    );
    for form_client_id in [None, Some(""), Some(decoded_id)] {
        let id = token_client_id(&headers, form_client_id.map(str::to_owned)).unwrap();
        assert_eq!(id.as_deref(), Some(decoded_id));
    }
    headers.remove(header::AUTHORIZATION);
    assert_eq!(token_client_id(&headers, None).unwrap(), None);
    assert_eq!(
        token_client_id(&headers, Some(decoded_id.to_owned()))
            .unwrap()
            .as_deref(),
        Some(decoded_id)
    );
}

#[test]
fn token_client_id_rejects_invalid_basic_credentials() {
    let basic = |credentials: &[u8]| format!("Basic {}", STANDARD.encode(credentials));
    for (authorization, form_client_id) in [
        ("Basic".to_owned(), None),
        ("Basic !".to_owned(), None),
        (basic(b"client"), None),
        (basic(b":"), None),
        (basic(b"client:secret"), Some("client")),
        (basic(b"client%ZZ:"), None),
        (basic(b"client%FF:"), None),
        (basic(b"client:"), Some("other-client")),
    ] {
        let mut headers = HeaderMap::new();
        headers.insert(header::AUTHORIZATION, authorization.parse().unwrap());
        let error = token_client_id(&headers, form_client_id.map(str::to_owned)).unwrap_err();
        assert_eq!(error.error, "invalid_client");
    }
    let mut headers = HeaderMap::new();
    let authorization: HeaderValue = basic(b"client:").parse().unwrap();
    headers.append(header::AUTHORIZATION, authorization.clone());
    headers.append(header::AUTHORIZATION, authorization);
    assert_eq!(
        token_client_id(&headers, None).unwrap_err().error,
        "invalid_client"
    );
}

#[test]
fn consent_page_csp_allows_form_redirects() {
    let policy = authorization_content_security_policy(OAuthPagePolicy::Consent);
    assert_eq!(
        policy.to_str().expect("valid CSP"),
        format!(
            "default-src 'none'; script-src 'sha256-{}'; style-src 'unsafe-inline'; img-src data:; base-uri 'none'; frame-ancestors 'none'",
            oauth_ui::script_hash(),
        )
    );
}

#[test]
fn error_page_csp_disallows_form_submissions() {
    let policy = authorization_content_security_policy(OAuthPagePolicy::Error);
    assert_eq!(
        policy.to_str().expect("valid CSP"),
        format!(
            "default-src 'none'; script-src 'sha256-{}'; style-src 'unsafe-inline'; img-src data:; form-action 'none'; base-uri 'none'; frame-ancestors 'none'",
            oauth_ui::script_hash(),
        )
    );
}

#[test]
fn redirect_uri_policy_matches_oauth_requirements() {
    assert!(validate_redirect_uri("https://chatgpt.com/connector_oauth_redirect").is_ok());
    assert!(validate_redirect_uri("http://127.0.0.1:6274/callback").is_ok());
    assert!(validate_redirect_uri("http://localhost:1234/callback").is_ok());
    assert!(validate_redirect_uri("http://example.com/callback").is_err());
    assert!(validate_redirect_uri("https://example.com/cb#fragment").is_err());
    assert!(validate_redirect_uri("https://user:pass@example.com/cb").is_err());
    assert!(validate_redirect_uri("https://example.com/cb?state=abc").is_err());
}

#[test]
fn client_ids_must_be_https_metadata_documents() {
    assert!(is_supported_cimd_client_id(
        "https://chatgpt.com/oauth/client.json"
    ));
    assert!(is_supported_cimd_client_id(
        "https://example.com/clients/acme/client.json"
    ));
    assert!(!is_supported_cimd_client_id(
        "http://example.com/client.json"
    ));
    assert!(!is_supported_cimd_client_id(
        "https://example.com/client.json?x=1"
    ));
    assert!(!is_supported_cimd_client_id("https://example.com/"));
    // The URL parser collapses literal dot segments, so a document URL that
    // only names a directory is the case to reject.
    assert!(!is_supported_cimd_client_id("https://example.com/."));
    assert!(!is_supported_cimd_client_id("agena-static-client"));
}

#[test]
fn client_metadata_fetch_refuses_non_public_addresses() {
    for address in [
        "127.0.0.1",
        "10.1.2.3",
        "169.254.169.254",
        "0.0.0.0",
        "::1",
        "fd00::1",
        "::ffff:10.0.0.1",
        "0.1.2.3",
        "100.64.0.1",
        "198.18.0.1",
        "240.0.0.1",
        "2001:db8::1",
        "2002:7f00:1::1",
        "64:ff9b::7f00:1",
        "3fff::1",
    ] {
        let parsed: std::net::IpAddr = address.parse().expect("valid test address");
        assert!(
            !is_public_ip(parsed),
            "{address} must not be treated as public"
        );
    }
    for address in ["8.8.8.8", "1.1.1.1", "2606:4700:4700::1111"] {
        let parsed: std::net::IpAddr = address.parse().expect("valid test address");
        assert!(is_public_ip(parsed), "{address} must be treated as public");
    }
}

#[test]
fn metadata_dns_accepts_tun_fake_ips_without_allowing_private_or_literal_targets() {
    for address in [
        "198.18.1.80:443",
        "198.19.255.254:443",
        "[::ffff:198.18.1.80]:443",
        "[fc00::1]:443",
        "[fdfe:dcba:9876::92]:443",
    ] {
        let address: std::net::SocketAddr = address.parse().unwrap();
        assert_eq!(
            permitted_metadata_addresses("chatgpt.com", vec![address]).unwrap(),
            vec![address]
        );
    }
    let fake: std::net::SocketAddr = "198.18.1.80:443".parse().unwrap();
    for host in [
        "198.18.1.80",
        "::ffff:198.18.1.80",
        "fc00::1",
        "fdfe:dcba:9876::92",
        "localhost",
        "service.local",
        "SERVICE.INTERNAL.",
    ] {
        assert!(
            permitted_metadata_addresses(host, vec![fake]).is_err(),
            "{host}"
        );
    }
    for address in [
        "127.0.0.1:443",
        "10.0.0.5:443",
        "169.254.169.254:443",
        "[fd00::1]:443",
    ] {
        assert!(
            permitted_metadata_addresses("chatgpt.com", vec![address.parse().unwrap()]).is_err()
        );
    }
    let public: std::net::SocketAddr = "1.1.1.1:443".parse().unwrap();
    assert_eq!(
        permitted_metadata_addresses(
            "chatgpt.com",
            vec!["[fd00::1]:443".parse().unwrap(), public, fake]
        )
        .unwrap(),
        vec![public, fake]
    );
    assert!(permitted_metadata_addresses("chatgpt.com", vec![]).is_err());
}

#[test]
fn chatgpt_metadata_selects_a_supported_public_client_method_and_keeps_validation() {
    let client_id = "https://chatgpt.com/oauth/client.json";
    let mut metadata: CimdClientMetadata = serde_json::from_value(serde_json::json!({
        "client_id": client_id,
        "client_name": "ChatGPT",
        "redirect_uris": ["https://chatgpt.com/connector_platform_oauth_redirect"],
        "token_endpoint_auth_method": "private_key_jwt",
        "token_endpoint_auth_methods_supported": ["none", "private_key_jwt"],
        "grant_types": [
            "authorization_code", "refresh_token",
            "urn:ietf:params:oauth:grant-type:jwt-bearer"
        ],
        "response_types": ["code"]
    }))
    .unwrap();
    assert!(validate_cimd_document(client_id, &metadata).is_ok());
    assert!(validate_cimd_document("https://other.example/client.json", &metadata).is_err());
    metadata.redirect_uris = vec!["http://attacker.example/callback".to_owned()];
    assert!(validate_cimd_document(client_id, &metadata).is_err());
    metadata.redirect_uris =
        vec!["https://chatgpt.com/connector_platform_oauth_redirect".to_owned()];
    metadata.token_endpoint_auth_methods_supported = None;
    assert!(validate_cimd_document(client_id, &metadata).is_err());
    metadata.token_endpoint_auth_method = Some("none".to_owned());
    assert!(validate_cimd_document(client_id, &metadata).is_ok());
    metadata.response_types = Some(vec!["code".to_owned(), "token".to_owned()]);
    assert!(validate_cimd_document(client_id, &metadata).is_ok());
    metadata.response_types = Some(vec!["token".to_owned()]);
    assert!(validate_cimd_document(client_id, &metadata).is_err());
    metadata.response_types = Some(vec![]);
    assert!(validate_cimd_document(client_id, &metadata).is_err());
    metadata.response_types = Some(vec!["code".to_owned()]);
    metadata.grant_types = Some(vec!["refresh_token".to_owned()]);
    assert!(validate_cimd_document(client_id, &metadata).is_err());
    metadata.grant_types = Some(vec![]);
    assert!(validate_cimd_document(client_id, &metadata).is_err());
}

#[test]
fn pkce_verification_uses_s256() {
    assert!(pkce_matches(
        "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk",
        "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
    ));
    assert!(!pkce_matches(
        "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk",
        "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cX"
    ));
}

#[test]
fn scope_normalization_always_grants_tool_access() {
    assert_eq!(
        normalize_scope(None).expect("default scope"),
        DEFAULT_OAUTH_SCOPE
    );
    assert_eq!(
        normalize_scope(Some("agena:tools")).expect("tools scope"),
        MCP_SCOPE
    );
    assert_eq!(
        normalize_scope(Some("agena:tools offline_access")).expect("offline scope"),
        DEFAULT_OAUTH_SCOPE
    );
    assert!(normalize_scope(Some("offline_access")).is_err());
    assert!(normalize_scope(Some("agena:tools admin")).is_err());
}

#[test]
fn loopback_identities_are_accepted_without_tls() {
    assert!(is_acceptable_oauth_origin("http://127.0.0.1:3210/mcp"));
    assert!(is_acceptable_oauth_origin("https://agena.example.com/mcp"));
    assert!(!is_acceptable_oauth_origin("http://agena.example.com/mcp"));
    let identity = validate_managed_oauth_identity("http://127.0.0.1:3210/mcp", None)
        .expect("loopback identity is accepted");
    assert_eq!(identity, "http://127.0.0.1:3210");
    assert!(validate_managed_oauth_identity("http://agena.example.com/mcp", None).is_err());
}

#[test]
fn public_url_normalization_appends_the_mcp_path() {
    assert_eq!(
        normalize_public_mcp_url("https://agena.example.com").expect("origin"),
        "https://agena.example.com/mcp"
    );
    assert_eq!(
        normalize_public_mcp_url("https://tunnel.example.com/v1/mcp/tunnel_id")
            .expect("tunnel path"),
        "https://tunnel.example.com/v1/mcp/tunnel_id"
    );
}

#[test]
fn one_agena_address_derives_the_mcp_and_oauth_identity() {
    for (input, expected) in [
        ("agena.example.com", "https://agena.example.com"),
        (
            "https://AGENA.example.com:443/",
            "https://agena.example.com",
        ),
        (
            "https://agena.example.com/mcp/",
            "https://agena.example.com",
        ),
        ("https://203.0.113.5:8443", "https://203.0.113.5:8443"),
        ("127.0.0.1:3210", "http://127.0.0.1:3210"),
        ("localhost:3210", "http://localhost:3210"),
        ("localhost:443", "http://localhost:443"),
        ("agena.example.com:80", "https://agena.example.com:80"),
        ("[::1]:3210", "http://[::1]:3210"),
    ] {
        assert_eq!(normalize_agena_server_url(input).expect(input), expected);
        let request = serde_json::from_value(serde_json::json!({"serverUrl": input})).unwrap();
        let (resource, issuer) = resolve_control_identity(&request, None, None).unwrap();
        let resource = resource.unwrap();
        assert_eq!(resource, format!("{expected}/mcp"));
        assert_eq!(
            validate_managed_oauth_identity(&resource, issuer.as_deref()).unwrap(),
            expected
        );
    }
    for invalid in [
        "http://agena.example.com",
        "http://192.168.1.2:3210",
        "https://user:password@agena.example.com",
        "https://agena.example.com?x=1",
        "https://agena.example.com/#fragment",
        "https://agena.example.com/prefix",
        "https://tunnel.example.com/v1/mcp/id",
        "ftp://agena.example.com",
        "",
    ] {
        assert!(normalize_agena_server_url(invalid).is_err(), "{invalid}");
    }
}

#[test]
fn control_updates_distinguish_missing_null_and_configured_urls() {
    let resource = Some(TEST_RESOURCE.to_owned());
    let issuer = Some("https://auth.example.com".to_owned());
    let unchanged: UpdateMcpServerControlRequest = serde_json::from_str("{}").unwrap();
    assert_eq!(
        resolve_control_identity(&unchanged, resource.clone(), issuer.clone()).unwrap(),
        (resource.clone(), issuer.clone())
    );
    let cleared: UpdateMcpServerControlRequest =
        serde_json::from_str(r#"{"serverUrl":null}"#).unwrap();
    assert_eq!(
        resolve_control_identity(&cleared, resource.clone(), issuer.clone()).unwrap(),
        (None, None)
    );
    let unified: UpdateMcpServerControlRequest =
        serde_json::from_str(r#"{"serverUrl":"https://new.example.com"}"#).unwrap();
    assert_eq!(
        resolve_control_identity(&unified, resource.clone(), issuer.clone()).unwrap(),
        (Some("https://new.example.com/mcp".to_owned()), None)
    );
    let explicit_clear: UpdateMcpServerControlRequest =
        serde_json::from_str(r#"{"publicUrl":null,"oauthIssuerUrl":null}"#).unwrap();
    assert_eq!(
        resolve_control_identity(&explicit_clear, resource, issuer).unwrap(),
        (None, None)
    );
    let conflicting: UpdateMcpServerControlRequest =
        serde_json::from_str(r#"{"serverUrl":null,"publicUrl":null}"#).unwrap();
    assert!(resolve_control_identity(&conflicting, None, None).is_err());
}

#[test]
fn tool_security_schemes_follow_the_tool_policy() {
    let mut requirements = HashMap::new();
    requirements.insert("fs.read".to_owned(), true);
    requirements.insert("ping.health".to_owned(), false);
    let payload = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "result": { "tools": [
            { "name": "fs.read" },
            { "name": "ping.health" },
            { "name": "unknown.tool" }
        ] }
    });
    let rewritten = add_tool_security_schemes(payload, &requirements).expect("rewritten");
    let tools = rewritten["result"]["tools"]
        .as_array()
        .expect("tools array");
    assert_eq!(tools[0]["securitySchemes"][0]["type"], "oauth2");
    assert_eq!(tools[1]["securitySchemes"][0]["type"], "noauth");
    // A tool missing from the catalog must never become anonymous.
    assert_eq!(tools[2]["securitySchemes"][0]["type"], "oauth2");
}

const TEST_CLIENT: &str = "test-client";
const TEST_REDIRECT: &str = "https://client.example.com/callback";
const TEST_RESOURCE: &str = "https://agena.example.com/mcp";
const TEST_ISSUER: &str = "https://agena.example.com";

fn test_oauth_state() -> OAuthState {
    OAuthState::new(
        OAuthSigningKey::generate().expect("test signing key"),
        None,
        None,
    )
}

fn pkce_pair() -> (&'static str, String) {
    const VERIFIER: &str = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(VERIFIER.as_bytes()));
    (VERIFIER, challenge)
}

fn insert_authorization_code(oauth: &OAuthState, code: &str, challenge: &str) {
    oauth.authorization_codes.insert(
        code.to_owned(),
        AuthorizationCodeRecord {
            client_id: TEST_CLIENT.to_owned(),
            redirect_uri: TEST_REDIRECT.to_owned(),
            issuer: TEST_ISSUER.to_owned(),
            resource: TEST_RESOURCE.to_owned(),
            scope: DEFAULT_OAUTH_SCOPE.to_owned(),
            code_challenge: challenge.to_owned(),
            expires_at: Instant::now() + AUTHORIZATION_CODE_TTL,
        },
    );
}

fn code_request(code: &str, verifier: &str) -> TokenRequest {
    TokenRequest {
        grant_type: "authorization_code".to_owned(),
        code: Some(code.to_owned()),
        redirect_uri: Some(TEST_REDIRECT.to_owned()),
        client_id: Some(TEST_CLIENT.to_owned()),
        code_verifier: Some(verifier.to_owned()),
        refresh_token: None,
        resource: Some(TEST_RESOURCE.to_owned()),
        scope: None,
    }
}

fn refresh_request(refresh_token: &str) -> TokenRequest {
    TokenRequest {
        grant_type: "refresh_token".to_owned(),
        code: None,
        redirect_uri: None,
        client_id: Some(TEST_CLIENT.to_owned()),
        code_verifier: None,
        refresh_token: Some(refresh_token.to_owned()),
        resource: Some(TEST_RESOURCE.to_owned()),
        scope: None,
    }
}

#[tokio::test]
async fn authorization_code_exchange_issues_a_usable_single_use_token() {
    let oauth = test_oauth_state();
    let (verifier, challenge) = pkce_pair();
    insert_authorization_code(&oauth, "code-1", challenge.as_str());

    let response =
        exchange_authorization_code(&oauth, TEST_ISSUER, &code_request("code-1", verifier))
            .await
            .expect("token response");
    assert_eq!(response.token_type, "Bearer");
    assert_eq!(response.scope, DEFAULT_OAUTH_SCOPE);
    assert!(oauth.validate_access_token(
        response.access_token.as_str(),
        TEST_ISSUER,
        TEST_RESOURCE
    ));
    // The access token is bound to this resource only.
    assert!(!oauth.validate_access_token(
        response.access_token.as_str(),
        TEST_ISSUER,
        "https://other.example.com/mcp"
    ));
    // The authorization code cannot be replayed.
    assert!(
        exchange_authorization_code(&oauth, TEST_ISSUER, &code_request("code-1", verifier))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn authorization_code_exchange_rejects_a_wrong_verifier() {
    let oauth = test_oauth_state();
    let (_verifier, challenge) = pkce_pair();
    insert_authorization_code(&oauth, "code-2", challenge.as_str());
    assert!(
        exchange_authorization_code(
            &oauth,
            TEST_ISSUER,
            &code_request(
                "code-2",
                "not-the-verifier-not-the-verifier-not-the-verifier"
            )
        )
        .await
        .is_err()
    );
}

#[tokio::test]
async fn optional_resource_keeps_code_and_refresh_grants_audience_bound() {
    let oauth = test_oauth_state();
    let (verifier, challenge) = pkce_pair();
    insert_authorization_code(&oauth, "optional-resource", &challenge);
    let mut request = code_request("optional-resource", verifier);
    request.resource = None;
    let issued = exchange_authorization_code(&oauth, TEST_ISSUER, &request)
        .await
        .unwrap();
    assert!(oauth.validate_access_token(&issued.access_token, TEST_ISSUER, TEST_RESOURCE));
    let mut refresh = refresh_request(issued.refresh_token.as_deref().unwrap());
    refresh.resource = Some("https://other.example.com/mcp".to_owned());
    assert!(
        refresh_access_token(&oauth, TEST_ISSUER, &refresh)
            .await
            .is_err()
    );
    refresh.resource = None;
    let rotated = refresh_access_token(&oauth, TEST_ISSUER, &refresh)
        .await
        .unwrap();
    assert!(oauth.validate_access_token(&rotated.access_token, TEST_ISSUER, TEST_RESOURCE));
    assert!(!oauth.validate_access_token(
        &rotated.access_token,
        TEST_ISSUER,
        "https://other.example.com/mcp"
    ));
    insert_authorization_code(&oauth, "wrong-resource", &challenge);
    request = code_request("wrong-resource", verifier);
    request.resource = Some("https://other.example.com/mcp".to_owned());
    assert!(
        exchange_authorization_code(&oauth, TEST_ISSUER, &request)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn token_grants_treat_empty_scope_and_resource_as_omitted() {
    let oauth = test_oauth_state();
    let (verifier, challenge) = pkce_pair();
    for (code, scope) in [("empty-optionals", ""), ("blank-scope", " \t ")] {
        insert_authorization_code(&oauth, code, &challenge);
        let mut request = code_request(code, verifier);
        request.scope = Some(scope.to_owned());
        request.resource = Some(String::new());
        let issued = exchange_authorization_code(&oauth, TEST_ISSUER, &request)
            .await
            .unwrap();
        assert_eq!(issued.scope, DEFAULT_OAUTH_SCOPE);
        let mut refresh = refresh_request(issued.refresh_token.as_deref().unwrap());
        refresh.scope = request.scope;
        refresh.resource = request.resource;
        let rotated = refresh_access_token(&oauth, TEST_ISSUER, &refresh)
            .await
            .unwrap();
        assert_eq!(rotated.scope, DEFAULT_OAUTH_SCOPE);
        assert!(rotated.refresh_token.is_some());
        assert!(oauth.validate_access_token(&rotated.access_token, TEST_ISSUER, TEST_RESOURCE));
    }
}

#[tokio::test]
async fn authorization_code_can_be_exchanged_for_a_narrower_scope() {
    let oauth = test_oauth_state();
    let (verifier, challenge) = pkce_pair();
    insert_authorization_code(&oauth, "narrowed-code", &challenge);
    let mut request = code_request("narrowed-code", verifier);
    request.scope = Some(MCP_SCOPE.to_owned());
    let issued = exchange_authorization_code(&oauth, TEST_ISSUER, &request)
        .await
        .unwrap();
    assert_eq!(issued.scope, MCP_SCOPE);
    assert_eq!(
        oauth
            .verified_access_token_claims(&issued.access_token)
            .unwrap()
            .scope,
        MCP_SCOPE
    );
    assert!(issued.refresh_token.is_none());
    assert!(oauth.refresh_tokens.is_empty());
}

#[tokio::test]
async fn refresh_can_narrow_access_scope_without_narrowing_the_refresh_token() {
    let oauth = test_oauth_state();
    let issued = oauth
        .issue_tokens(
            TEST_CLIENT,
            TEST_ISSUER,
            TEST_RESOURCE,
            DEFAULT_OAUTH_SCOPE,
            None,
        )
        .unwrap();
    let initial = issued.refresh_token.as_deref().unwrap();
    let mut request = refresh_request(initial);
    request.scope = Some(MCP_SCOPE.to_owned());
    let narrowed = refresh_access_token(&oauth, TEST_ISSUER, &request)
        .await
        .unwrap();
    assert_eq!(narrowed.scope, MCP_SCOPE);
    assert_eq!(
        oauth
            .verified_access_token_claims(&narrowed.access_token)
            .unwrap()
            .scope,
        MCP_SCOPE
    );
    let rotated = narrowed.refresh_token.as_deref().unwrap();
    assert_ne!(rotated, initial);
    let mut request = refresh_request(rotated);
    request.scope = Some("offline_access agena:tools".to_owned());
    let full = refresh_access_token(&oauth, TEST_ISSUER, &request)
        .await
        .unwrap();
    assert_eq!(full.scope, DEFAULT_OAUTH_SCOPE);
    assert_eq!(
        oauth
            .verified_access_token_claims(&full.access_token)
            .unwrap()
            .scope,
        DEFAULT_OAUTH_SCOPE
    );
    assert_ne!(full.refresh_token.as_deref().unwrap(), rotated);
}

#[tokio::test]
async fn token_grants_reject_scope_escalation_and_still_consume_a_failed_code() {
    let oauth = test_oauth_state();
    let (verifier, challenge) = pkce_pair();
    insert_authorization_code(&oauth, "tools-only-code", &challenge);
    oauth
        .authorization_codes
        .get_mut("tools-only-code")
        .unwrap()
        .scope = MCP_SCOPE.to_owned();
    let mut request = code_request("tools-only-code", verifier);
    request.scope = Some(DEFAULT_OAUTH_SCOPE.to_owned());
    let error = exchange_authorization_code(&oauth, TEST_ISSUER, &request)
        .await
        .unwrap_err();
    assert_eq!(error.error, "invalid_scope");
    request.scope = Some(MCP_SCOPE.to_owned());
    let replay = exchange_authorization_code(&oauth, TEST_ISSUER, &request)
        .await
        .unwrap_err();
    assert_eq!(replay.error, "invalid_grant");
    assert!(oauth.refresh_tokens.is_empty());

    let issued = oauth
        .issue_tokens(
            TEST_CLIENT,
            TEST_ISSUER,
            TEST_RESOURCE,
            DEFAULT_OAUTH_SCOPE,
            None,
        )
        .unwrap();
    let mut request = refresh_request(issued.refresh_token.as_deref().unwrap());
    for scope in ["agena:tools admin", "offline_access"] {
        request.scope = Some(scope.to_owned());
        let error = refresh_access_token(&oauth, TEST_ISSUER, &request)
            .await
            .unwrap_err();
        assert_eq!(error.error, "invalid_scope");
        assert_eq!(oauth.refresh_tokens.len(), 1);
    }
    request.scope = Some(MCP_SCOPE.to_owned());
    let valid = refresh_access_token(&oauth, TEST_ISSUER, &request)
        .await
        .unwrap();
    assert_eq!(valid.scope, MCP_SCOPE);
}

#[tokio::test]
async fn revoking_a_refresh_family_drops_the_map_guard_before_iteration() {
    let oauth = test_oauth_state();
    let issued = oauth
        .issue_tokens(
            TEST_CLIENT,
            TEST_ISSUER,
            TEST_RESOURCE,
            DEFAULT_OAUTH_SCOPE,
            None,
        )
        .unwrap();
    let issued_refresh = issued.refresh_token.as_deref().unwrap();
    let rotated = refresh_access_token(&oauth, TEST_ISSUER, &refresh_request(issued_refresh))
        .await
        .unwrap();
    let rotated_refresh = rotated.refresh_token.as_deref().unwrap();
    assert!(
        !oauth
            .revoke_refresh_token_family(rotated_refresh, Some("another-client"))
            .await
    );
    assert!(
        !oauth
            .refresh_tokens
            .get(&refresh_token_fingerprint(rotated_refresh))
            .unwrap()
            .revoked
    );
    assert!(
        oauth
            .revoke_refresh_token_family(issued_refresh, Some(TEST_CLIENT))
            .await
    );
    assert!(oauth.refresh_tokens.iter().all(|record| record.revoked));
    assert!(
        refresh_access_token(&oauth, TEST_ISSUER, &refresh_request(rotated_refresh))
            .await
            .is_err()
    );
}

#[derive(Default)]
struct TestInstanceStateStore(RwLock<HashMap<String, String>>);

#[async_trait]
impl agena_storage::instance_state::InstanceStateRepository for TestInstanceStateStore {
    fn path(&self) -> &std::path::Path {
        std::path::Path::new("mcp-oauth-test")
    }

    async fn get_payload(
        &self,
        key: &str,
    ) -> Result<Option<String>, agena_storage::instance_state::InstanceStateError> {
        Ok(self.0.read().unwrap().get(key).cloned())
    }

    async fn set_payload(
        &self,
        key: &str,
        payload: String,
    ) -> Result<(), agena_storage::instance_state::InstanceStateError> {
        self.0.write().unwrap().insert(key.to_owned(), payload);
        Ok(())
    }
}

#[tokio::test]
async fn shared_password_version_survives_restart_and_changes_with_the_credential() {
    let database = ServerStateDb::new(Arc::new(TestInstanceStateStore::default()));
    let first = auth::init_server_auth_async(Some("shared-test-password".into()), &database)
        .await
        .unwrap();
    let restarted = auth::init_server_auth_async(Some("shared-test-password".into()), &database)
        .await
        .unwrap();
    assert!(first.credential_fingerprint().is_some());
    assert_eq!(
        first.credential_fingerprint(),
        restarted.credential_fingerprint()
    );
    let changed = auth::init_server_auth_async(Some("replacement-test-password".into()), &database)
        .await
        .unwrap();
    assert_ne!(
        first.credential_fingerprint(),
        changed.credential_fingerprint()
    );
    assert_eq!(
        auth::verify_password_for_oauth(&changed, "shared-test-password", &HeaderMap::new()),
        Err(OAuthPasswordError::Invalid)
    );
    assert!(
        auth::verify_password_for_oauth(&changed, "replacement-test-password", &HeaderMap::new())
            .is_ok()
    );
    let disabled = auth::init_server_auth_async(None, &database).await.unwrap();
    assert!(disabled.credential_fingerprint().is_none());
    assert_eq!(
        auth::verify_password_for_oauth(&disabled, "replacement-test-password", &HeaderMap::new()),
        Err(OAuthPasswordError::NotConfigured)
    );
    let restored =
        auth::init_server_auth_async(Some("replacement-test-password".into()), &database)
            .await
            .unwrap();
    assert_ne!(
        changed.credential_fingerprint(),
        restored.credential_fingerprint()
    );
}

#[test]
fn current_mcp_control_round_trips_and_rejects_retired_fields() {
    let current = serde_json::json!({
        "enabled": true,
        "public_url": "https://tunnel.example.com/v1/mcp/connection",
        "oauth_issuer_url": "https://auth.example.com",
        "server_password_fingerprint": "current-fingerprint",
    });
    let control: PersistedMcpServerControl = serde_json::from_value(current.clone()).unwrap();
    assert_eq!(serde_json::to_value(control).unwrap(), current);
    for field in ["auth_mode", "anonymous_access", "oauth_password_phc"] {
        let mut retired = current.clone();
        retired[field] = serde_json::json!("retired-private-value");
        let error = serde_json::from_value::<PersistedMcpServerControl>(retired).unwrap_err();
        assert!(error.to_string().contains("unknown field"));
        assert!(!error.to_string().contains("retired-private-value"));
    }
    for field in ["authMode", "anonymousAccess", "oauthPassword"] {
        let mut request = serde_json::json!({"enabled": true});
        request[field] = serde_json::json!("retired-private-value");
        let error = serde_json::from_value::<UpdateMcpServerControlRequest>(request).unwrap_err();
        assert!(error.to_string().contains("unknown field"));
        assert!(!error.to_string().contains("retired-private-value"));
    }
}

#[tokio::test]
async fn resetting_oauth_invalidates_signed_tokens_across_restarts() {
    let database = Arc::new(ServerStateDb::new(Arc::new(
        TestInstanceStateStore::default(),
    )));
    let key = OAuthSigningKey::generate().unwrap();
    let oauth = OAuthState::new(key.clone(), Some(database.clone()), None);
    let issued = oauth
        .issue_tokens(
            TEST_CLIENT,
            TEST_ISSUER,
            TEST_RESOURCE,
            DEFAULT_OAUTH_SCOPE,
            None,
        )
        .unwrap();
    assert!(oauth.validate_access_token(&issued.access_token, TEST_ISSUER, TEST_RESOURCE));
    oauth.clear_runtime().await.unwrap();
    assert!(!oauth.validate_access_token(&issued.access_token, TEST_ISSUER, TEST_RESOURCE));
    assert!(
        refresh_access_token(
            &oauth,
            TEST_ISSUER,
            &refresh_request(issued.refresh_token.as_deref().unwrap())
        )
        .await
        .is_err()
    );
    let runtime = database
        .get_json::<PersistedOAuthRuntime>(KV_KEY_MCP_OAUTH_RUNTIME)
        .await
        .unwrap();
    let restored = OAuthState::new(key, Some(database), runtime);
    assert!(!restored.validate_access_token(&issued.access_token, TEST_ISSUER, TEST_RESOURCE));
    let new = restored
        .issue_tokens(
            TEST_CLIENT,
            TEST_ISSUER,
            TEST_RESOURCE,
            DEFAULT_OAUTH_SCOPE,
            None,
        )
        .unwrap();
    assert!(restored.validate_access_token(&new.access_token, TEST_ISSUER, TEST_RESOURCE));
}

#[test]
fn oauth_runtime_requires_current_clients_and_token_generation() {
    let current = serde_json::json!({
        "refresh_tokens": {}, "revoked_jti": {}, "clients": [],
        "token_generation": "current-generation"
    });
    let runtime: PersistedOAuthRuntime = serde_json::from_value(current.clone()).unwrap();
    assert_eq!(serde_json::to_value(runtime).unwrap(), current);
    for field in ["clients", "token_generation"] {
        let mut missing = current.clone();
        missing.as_object_mut().unwrap().remove(field);
        let error = serde_json::from_value::<PersistedOAuthRuntime>(missing).unwrap_err();
        assert!(error.to_string().contains(field));
    }
}

#[test]
fn signed_access_tokens_require_the_current_generation_claim() {
    let oauth = test_oauth_state();
    let issued = oauth
        .issue_tokens(
            TEST_CLIENT,
            TEST_ISSUER,
            TEST_RESOURCE,
            DEFAULT_OAUTH_SCOPE,
            None,
        )
        .unwrap();
    assert!(oauth.validate_access_token(&issued.access_token, TEST_ISSUER, TEST_RESOURCE));
    let mut claims =
        jsonwebtoken::dangerous::insecure_decode::<serde_json::Value>(&issued.access_token)
            .unwrap()
            .claims;
    assert!(!claims["generation"].as_str().unwrap().is_empty());
    claims.as_object_mut().unwrap().remove("generation");
    let mut header = Header::new(Algorithm::EdDSA);
    header.kid = Some(oauth.signing_key.kid.clone());
    let token = encode(&header, &claims, &oauth.signing_key.encoding_key().unwrap()).unwrap();
    assert!(!oauth.validate_access_token(&token, TEST_ISSUER, TEST_RESOURCE));
    assert!(oauth.verified_access_token_claims(&token).is_none());
}

#[tokio::test]
async fn refresh_rotation_allows_idempotent_retry_within_grace_window() {
    let oauth = test_oauth_state();
    let issued = oauth
        .issue_tokens(
            TEST_CLIENT,
            TEST_ISSUER,
            TEST_RESOURCE,
            DEFAULT_OAUTH_SCOPE,
            None,
        )
        .expect("initial tokens");
    let issued_refresh = issued.refresh_token.as_deref().unwrap();
    let rotated = refresh_access_token(&oauth, TEST_ISSUER, &refresh_request(issued_refresh))
        .await
        .expect("rotated tokens");
    let rotated_refresh = rotated.refresh_token.as_deref().unwrap();
    assert_ne!(rotated_refresh, issued_refresh);

    // A transient network retry or concurrent refresh with the exact same
    // consumed token within the grace window returns the same replacement
    // tokens without revoking the family.
    let retried = refresh_access_token(&oauth, TEST_ISSUER, &refresh_request(issued_refresh))
        .await
        .expect("idempotent retry within grace window");
    assert_eq!(retried.access_token, rotated.access_token);
    assert_eq!(retried.refresh_token, rotated.refresh_token);

    // The replacement refresh token remains valid and rotates cleanly.
    let next = refresh_access_token(&oauth, TEST_ISSUER, &refresh_request(rotated_refresh))
        .await
        .expect("subsequent rotation succeeds");
    assert_ne!(next.refresh_token.as_deref().unwrap(), rotated_refresh);
}

#[tokio::test]
async fn refresh_rotation_detects_replay_and_revokes_the_family() {
    let mut oauth = test_oauth_state();
    oauth.refresh_reuse_grace = Duration::ZERO;
    let issued = oauth
        .issue_tokens(
            TEST_CLIENT,
            TEST_ISSUER,
            TEST_RESOURCE,
            DEFAULT_OAUTH_SCOPE,
            None,
        )
        .expect("initial tokens");
    let issued_refresh = issued.refresh_token.as_deref().unwrap();
    let rotated = refresh_access_token(&oauth, TEST_ISSUER, &refresh_request(issued_refresh))
        .await
        .expect("rotated tokens");
    let rotated_refresh = rotated.refresh_token.as_deref().unwrap();
    assert_ne!(rotated_refresh, issued_refresh);

    // Reusing the consumed refresh token outside the grace window is treated
    // as replay and revokes the whole family, including the freshly rotated token.
    assert!(
        refresh_access_token(&oauth, TEST_ISSUER, &refresh_request(issued_refresh))
            .await
            .is_err()
    );
    assert!(
        refresh_access_token(&oauth, TEST_ISSUER, &refresh_request(rotated_refresh))
            .await
            .is_err()
    );

    // Even with the default 30s grace window enabled, once the client advances
    // to a newer generation, replaying an older generation token immediately
    // revokes the entire family.
    let oauth_with_grace = test_oauth_state();
    let gen1 = oauth_with_grace
        .issue_tokens(
            TEST_CLIENT,
            TEST_ISSUER,
            TEST_RESOURCE,
            DEFAULT_OAUTH_SCOPE,
            None,
        )
        .expect("gen1 tokens");
    let gen1_refresh = gen1.refresh_token.as_deref().unwrap();
    let gen2 = refresh_access_token(&oauth_with_grace, TEST_ISSUER, &refresh_request(gen1_refresh))
        .await
        .expect("gen2 tokens");
    let gen2_refresh = gen2.refresh_token.as_deref().unwrap();
    let gen3 = refresh_access_token(&oauth_with_grace, TEST_ISSUER, &refresh_request(gen2_refresh))
        .await
        .expect("gen3 tokens");
    let gen3_refresh = gen3.refresh_token.as_deref().unwrap();
    assert!(
        refresh_access_token(&oauth_with_grace, TEST_ISSUER, &refresh_request(gen1_refresh))
            .await
            .is_err(),
        "replaying superseded generation 1 must fail even within grace window"
    );
    assert!(
        refresh_access_token(&oauth_with_grace, TEST_ISSUER, &refresh_request(gen3_refresh))
            .await
            .is_err(),
        "replaying generation 1 must revoke generation 3 in the same family"
    );
}

#[tokio::test]
async fn purge_expired_bounds_used_refresh_token_history_per_family() {
    let oauth = test_oauth_state();
    let issued = oauth
        .issue_tokens(
            TEST_CLIENT,
            TEST_ISSUER,
            TEST_RESOURCE,
            DEFAULT_OAUTH_SCOPE,
            None,
        )
        .expect("initial tokens");
    let mut current_refresh = issued.refresh_token.unwrap();
    for _ in 0..(MAX_RETAINED_USED_REFRESH_TOKENS_PER_FAMILY + 10) {
        let rotated = refresh_access_token(&oauth, TEST_ISSUER, &refresh_request(&current_refresh))
            .await
            .expect("rotation");
        current_refresh = rotated.refresh_token.unwrap();
    }
    oauth.purge_expired();
    let used_count = oauth
        .refresh_tokens
        .iter()
        .filter(|entry| entry.used && !entry.revoked)
        .count();
    let active_count = oauth
        .refresh_tokens
        .iter()
        .filter(|entry| !entry.used && !entry.revoked)
        .count();
    assert_eq!(used_count, MAX_RETAINED_USED_REFRESH_TOKENS_PER_FAMILY);
    assert_eq!(active_count, 1);
    assert!(
        refresh_access_token(&oauth, TEST_ISSUER, &refresh_request(&current_refresh))
            .await
            .is_ok(),
        "active refresh token must remain usable after pruning old used history"
    );
}

#[tokio::test]
async fn revoked_access_token_stops_validating() {
    let oauth = test_oauth_state();
    let issued = oauth
        .issue_tokens(
            TEST_CLIENT,
            TEST_ISSUER,
            TEST_RESOURCE,
            DEFAULT_OAUTH_SCOPE,
            None,
        )
        .expect("tokens");
    assert!(oauth.validate_access_token(issued.access_token.as_str(), TEST_ISSUER, TEST_RESOURCE));
    let claims = oauth
        .verified_access_token_claims(issued.access_token.as_str())
        .expect("verified claims");
    oauth.revoked_jti.insert(claims.jti, claims.exp);
    assert!(!oauth.validate_access_token(issued.access_token.as_str(), TEST_ISSUER, TEST_RESOURCE));
}

#[tokio::test]
async fn client_metadata_host_must_be_public() {
    for host in ["127.0.0.1", "10.0.0.5", "169.254.169.254", "::1"] {
        assert!(
            resolve_public_metadata_host(host, 443).await.is_err(),
            "{host} must not be fetchable"
        );
    }
}

#[test]
fn access_token_without_offline_access_omits_refresh_token() {
    let oauth = test_oauth_state();
    let issued = oauth
        .issue_tokens(TEST_CLIENT, TEST_ISSUER, TEST_RESOURCE, MCP_SCOPE, None)
        .expect("tokens without offline_access");
    assert!(issued.refresh_token.is_none());
    assert!(oauth.refresh_tokens.is_empty());
    assert!(oauth.validate_access_token(&issued.access_token, TEST_ISSUER, TEST_RESOURCE));
}

#[test]
fn accepts_origin_stops_trusting_loopback_when_public_url_is_configured() {
    let fallback = "http://127.0.0.1:3210/mcp";
    assert!(accepts_origin_for_identity(
        "http://localhost:9999",
        fallback,
        None,
        None
    ));
    assert!(!accepts_origin_for_identity(
        "http://localhost:9999",
        fallback,
        Some("https://agena.example.com/mcp"),
        None
    ));
    assert!(!accepts_origin_for_identity(
        "http://127.0.0.1:3210",
        fallback,
        Some("https://agena.example.com/mcp"),
        None
    ));
    assert!(accepts_origin_for_identity(
        "https://agena.example.com",
        fallback,
        Some("https://agena.example.com/mcp"),
        None
    ));
    assert!(accepts_origin_for_identity(
        "https://chatgpt.com",
        fallback,
        Some("https://agena.example.com/mcp"),
        None
    ));
}

struct ToggleFailingStore {
    values: RwLock<HashMap<String, String>>,
    fail_writes: std::sync::atomic::AtomicBool,
}

#[async_trait]
impl agena_storage::instance_state::InstanceStateRepository for ToggleFailingStore {
    fn path(&self) -> &std::path::Path {
        std::path::Path::new("mcp-oauth-failing-test")
    }

    async fn get_payload(
        &self,
        key: &str,
    ) -> Result<Option<String>, agena_storage::instance_state::InstanceStateError> {
        Ok(self.values.read().unwrap().get(key).cloned())
    }

    async fn set_payload(
        &self,
        key: &str,
        payload: String,
    ) -> Result<(), agena_storage::instance_state::InstanceStateError> {
        if self.fail_writes.load(Ordering::Acquire) {
            return Err(agena_storage::instance_state::InstanceStateError::Backend(
                "simulated transient write failure".into(),
            ));
        }
        self.values.write().unwrap().insert(key.to_owned(), payload);
        Ok(())
    }
}

#[tokio::test]
async fn refresh_persist_failure_rolls_back_used_flag_without_poisoning_family() {
    let store = Arc::new(ToggleFailingStore {
        values: RwLock::new(HashMap::new()),
        fail_writes: std::sync::atomic::AtomicBool::new(false),
    });
    let database = Arc::new(ServerStateDb::new(store.clone()));
    let oauth = OAuthState::new(OAuthSigningKey::generate().unwrap(), Some(database), None);
    let issued = oauth
        .issue_tokens(
            TEST_CLIENT,
            TEST_ISSUER,
            TEST_RESOURCE,
            DEFAULT_OAUTH_SCOPE,
            None,
        )
        .unwrap();
    let initial_refresh = issued.refresh_token.as_deref().unwrap();
    oauth.persist().await.unwrap();

    store.fail_writes.store(true, Ordering::Release);
    let err = refresh_access_token(&oauth, TEST_ISSUER, &refresh_request(initial_refresh))
        .await
        .unwrap_err();
    assert_eq!(err.error, "server_error");
    assert_eq!(oauth.refresh_tokens.len(), 1);
    assert!(
        !oauth
            .refresh_tokens
            .get(&refresh_token_fingerprint(initial_refresh))
            .unwrap()
            .used
    );

    // Once persistence recovers, retrying the same refresh token succeeds
    // rather than triggering false replay revocation.
    store.fail_writes.store(false, Ordering::Release);
    let rotated = refresh_access_token(&oauth, TEST_ISSUER, &refresh_request(initial_refresh))
        .await
        .expect("retry succeeds after rollback");
    assert!(rotated.refresh_token.is_some());
}

#[tokio::test]
async fn revoke_refresh_token_family_reports_whether_state_changed() {
    let oauth = test_oauth_state();
    assert!(
        !oauth
            .revoke_refresh_token_family("unknown-token", None)
            .await
    );
    let issued = oauth
        .issue_tokens(
            TEST_CLIENT,
            TEST_ISSUER,
            TEST_RESOURCE,
            DEFAULT_OAUTH_SCOPE,
            None,
        )
        .unwrap();
    let rt = issued.refresh_token.as_deref().unwrap();
    assert!(
        oauth
            .revoke_refresh_token_family(rt, Some(TEST_CLIENT))
            .await
    );
    assert!(
        !oauth
            .revoke_refresh_token_family(rt, Some(TEST_CLIENT))
            .await
    );
}

#[test]
fn ephemeral_media_store_enforces_filename_download_limit_ttl_and_eviction() {
    let store = EphemeralMediaStore::with_limits(Duration::from_secs(60), 2, 1024, 16);
    let first = store
        .register(
            b"0123456789".to_vec(),
            "image/jpeg".to_owned(),
            "shot.jpg".to_owned(),
            Some((100, 50)),
        )
        .unwrap();
    assert_eq!(first.filename, "shot.jpg");
    // Filename mismatch is rejected without consuming a download.
    assert!(store.take(&first.token, "other.jpg").is_none());
    // Two valid downloads succeed, then the entry is removed.
    let d1 = store.take(&first.token, "shot.jpg").unwrap();
    assert_eq!(d1.bytes, b"0123456789");
    let d2 = store.take(&first.token, "shot.jpg").unwrap();
    assert_eq!(d2.bytes, b"0123456789");
    assert!(store.take(&first.token, "shot.jpg").is_none());
    assert_eq!(store.len(), 0);

    // Total-bytes cap evicts oldest entry.
    let a = store
        .register(
            b"aaaaaaaaaa".to_vec(),
            "image/jpeg".to_owned(),
            "a.jpg".to_owned(),
            None,
        )
        .unwrap();
    let b = store
        .register(
            b"bbbbbbbbbb".to_vec(),
            "image/jpeg".to_owned(),
            "b.jpg".to_owned(),
            None,
        )
        .unwrap();
    assert!(store.take(&a.token, "a.jpg").is_none());
    assert!(store.take(&b.token, "b.jpg").is_some());

    // Zero TTL expires immediately.
    let short_store = EphemeralMediaStore::with_limits(Duration::ZERO, 2, 1024, 1024);
    let expired = short_store
        .register(
            b"hello".to_vec(),
            "application/pdf".to_owned(),
            "doc.pdf".to_owned(),
            None,
        )
        .unwrap();
    assert!(short_store.take(&expired.token, "doc.pdf").is_none());
}

#[test]
fn prepare_attachment_transcodes_png_to_jpeg_and_preserves_pdf() {
    // Minimal valid 1x1 PNG (red pixel).
    let png_base64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4z8AAAAMBAQDJ/pLvAAAAAElFTkSuQmCC";
    let image_attachment = agena_domain::AttachmentItem {
        kind: agena_domain::AttachmentKind::Image,
        mime: "image/png".to_owned(),
        source: agena_domain::AttachmentSource::Base64 {
            data: png_base64.to_owned(),
        },
        filename: Some("capture/screen shot.png".to_owned()),
        title: None,
        size_bytes: None,
        sha256: None,
        width: Some(1),
        height: Some(1),
        duration_ms: None,
        page_count: None,
    };
    let prepared = prepare_attachment_for_mcp_media(&image_attachment).unwrap();
    assert_eq!(prepared.mime, "image/jpeg");
    assert_eq!(prepared.filename, "screen_shot.jpg");
    assert_eq!(prepared.dimensions, Some((1, 1)));
    assert!(prepared.bytes.starts_with(&[0xFF, 0xD8, 0xFF]));

    let pdf_attachment = agena_domain::AttachmentItem {
        kind: agena_domain::AttachmentKind::Pdf,
        mime: "application/pdf".to_owned(),
        source: agena_domain::AttachmentSource::DataUrl {
            url: format!(
                "data:application/pdf;base64,{}",
                STANDARD.encode(b"%PDF-1.7\n")
            ),
        },
        filename: Some("../report.pdf".to_owned()),
        title: None,
        size_bytes: None,
        sha256: None,
        width: None,
        height: None,
        duration_ms: None,
        page_count: None,
    };
    let prepared_pdf = prepare_attachment_for_mcp_media(&pdf_attachment).unwrap();
    assert_eq!(prepared_pdf.mime, "application/pdf");
    assert_eq!(prepared_pdf.filename, "report.pdf");
    assert_eq!(prepared_pdf.bytes, b"%PDF-1.7\n");
}

#[test]
fn mcp_media_url_and_appendix_respect_root_and_subpath_resources() {
    assert_eq!(
        media_base_url_for_resource("https://agena.example.com/mcp"),
        "https://agena.example.com"
    );
    assert_eq!(
        media_base_url_for_resource("https://agena.example.com/team/mcp"),
        "https://agena.example.com/team"
    );
    let url = build_mcp_media_url("https://agena.example.com", "tok123", "shot.jpg");
    assert_eq!(url, "https://agena.example.com/mcp/media/tok123/shot.jpg");

    let appendix = format_mcp_media_appendix(&[PublishedMcpMedia {
        url: url.clone(),
        filename: "shot.jpg".to_owned(),
        mime: "image/jpeg".to_owned(),
        size_bytes: 1234,
        dimensions: Some((800, 600)),
        ttl_secs: 300,
        max_downloads: 5,
    }]);
    assert!(appendix.contains("shot.jpg (image/jpeg, 1234 bytes, 800x600)"));
    assert!(appendix.contains(&url));
    assert!(appendix.contains("curl -sL"));
}
