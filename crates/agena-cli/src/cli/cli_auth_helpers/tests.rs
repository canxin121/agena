use agena_api::resource::ProviderAuthCredentialsResponse;
use agena_plugin_contracts::SettingsContract;
use clap::Parser;
use serde_json::json;

use super::*;
use crate::cli::{AgenaCli, AgenaCommand, AuthCommand, AuthSubcommand};

fn login_args(arguments: &[&str]) -> LoginArgs {
    let cli = AgenaCli::try_parse_from(
        ["agena", "login"]
            .into_iter()
            .chain(arguments.iter().copied()),
    )
    .unwrap();
    let Some(AgenaCommand::Login(args)) = cli.command else {
        panic!("expected login command");
    };
    args
}

fn method(id: &str, flows: Vec<AuthFlowDescriptor>) -> AuthMethodDescriptor {
    AuthMethodDescriptor {
        id: id.parse().unwrap(),
        display_name: "Example sign-in".to_owned(),
        description: String::new(),
        owner_plugin: Some("example.auth".to_owned()),
        requires_credential: true,
        config_schema: SettingsContract::empty_object("Auth config", ""),
        login_flows: flows,
        compatible_protocols: vec![],
        supports_request_signing: false,
        supports_model_discovery: false,
        supports_refresh: false,
        dialect: None,
        allowed_auth_origins: vec![],
        allowed_endpoint_hosts: vec![],
    }
}

fn flow(
    id: &str,
    kind: AuthFlowKind,
    input_schema: Option<SettingsContract>,
) -> AuthFlowDescriptor {
    AuthFlowDescriptor {
        id: id.to_owned(),
        label: id.to_owned(),
        description: None,
        kind,
        input_schema,
    }
}

fn schema(fields: serde_json::Value) -> SettingsContract {
    serde_json::from_value(json!({
        "version": 1,
        "root": {
            "id": "root", "path": "", "title": "Example form", "required": true,
            "kind": "object", "fields": fields
        }
    }))
    .unwrap()
}

#[test]
fn auth_args_support_methods_list_and_refresh_json() {
    for subcommand in ["methods", "list", "refresh"] {
        let mut arguments = vec!["agena", "auth", subcommand, "--json"];
        if subcommand == "refresh" {
            arguments.push("example-provider");
        }
        let cli = AgenaCli::try_parse_from(arguments).unwrap();
        let Some(AgenaCommand::Auth(AuthCommand {
            command: Some(command),
        })) = cli.command
        else {
            panic!("expected auth {subcommand}");
        };
        match (subcommand, command) {
            ("methods", AuthSubcommand::Methods(args)) => assert!(args.json),
            ("list", AuthSubcommand::List(args)) => assert!(args.json),
            ("refresh", AuthSubcommand::Refresh(args)) => {
                assert!(args.json);
                assert_eq!(args.credential_or_provider, "example-provider");
            }
            _ => panic!("unexpected auth subcommand"),
        }
    }
}

#[test]
fn login_args_accept_a_method_flow_and_repeatable_config() {
    let args = login_args(&[
        "example-provider",
        "--method",
        "example.auth",
        "--flow",
        "token_form",
        "--config",
        "tenant=west",
        "--config",
        "endpoint=https://example.test/?a=b",
        "--instance-url",
        "https://git.example.test",
        "--enterprise-domain",
        "github.example.test",
        "--api-key",
        "example-key",
        "--timeout-secs",
        "17",
        "--json",
    ]);
    assert_eq!(args.provider_or_method, "example-provider");
    assert_eq!(args.method.as_ref().unwrap().as_ref(), "example.auth");
    assert_eq!(args.flow.as_deref(), Some("token_form"));
    assert_eq!(
        args.config,
        [
            ("tenant".to_owned(), "west".to_owned()),
            (
                "endpoint".to_owned(),
                "https://example.test/?a=b".to_owned()
            ),
        ]
    );
    assert_eq!(
        args.instance_url.as_deref(),
        Some("https://git.example.test")
    );
    assert_eq!(
        args.enterprise_domain.as_deref(),
        Some("github.example.test")
    );
    assert_eq!(args.api_key.as_deref(), Some("example-key"));
    assert_eq!(args.timeout_secs, 17);
    assert!(args.json);
    for config in ["missing-equals", "=missing-key"] {
        assert!(
            AgenaCli::try_parse_from(["agena", "login", "example.auth", "--config", config])
                .is_err()
        );
    }
    assert!(
        AgenaCli::try_parse_from(["agena", "login", "example.auth", "--browser", "--device"])
            .is_err()
    );
}

#[test]
fn login_method_follows_override_provider_registered_method_and_aliases() {
    let methods = [
        method("example.auth", vec![]),
        method("builtin.openai_chatgpt", vec![]),
        method("builtin.github_copilot", vec![]),
        method("builtin.gitlab_duo", vec![]),
        method("builtin.aws_sigv4", vec![]),
        method("builtin.cline", vec![]),
        method("core.api_key", vec![]),
    ];
    let providers = [
        serde_json::from_value(json!({"provider_id": "openai", "auth_method": "core.api_key"}))
            .unwrap(),
        serde_json::from_value(json!({"provider_id": "my-relay", "auth_method": "example.auth"}))
            .unwrap(),
    ];
    for (target, expected_method, expected_provider) in [
        ("openai", "core.api_key", Some("openai")),
        ("my-relay", "example.auth", Some("my-relay")),
        ("example.auth", "example.auth", None),
        ("codex", "builtin.openai_chatgpt", Some("codex")),
        (
            "github-copilot",
            "builtin.github_copilot",
            Some("github-copilot"),
        ),
        ("copilot", "builtin.github_copilot", Some("copilot")),
        ("gitlab", "builtin.gitlab_duo", Some("gitlab")),
        ("bedrock", "builtin.aws_sigv4", Some("bedrock")),
        ("cline", "builtin.cline", Some("cline")),
        ("custom", "core.api_key", Some("custom")),
    ] {
        let args = login_args(&[target]);
        let (method, provider) = select_login_method(&args, &methods, &providers).unwrap();
        assert_eq!(method.id.as_ref(), expected_method);
        assert_eq!(provider.as_deref(), expected_provider);
    }
    let args = login_args(&["openai", "--method", "example.auth"]);
    let (method, provider) = select_login_method(&args, &methods, &providers).unwrap();
    assert_eq!(method.id.as_ref(), "example.auth");
    assert_eq!(provider.as_deref(), Some("openai"));

    let args = login_args(&["openai", "--method", "missing.auth"]);
    let error = select_login_method(&args, &methods, &providers).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("authentication method missing.auth is unavailable")
    );
}

#[test]
fn login_selects_flow_using_the_plugin_descriptor() {
    let method = method(
        "example.auth",
        vec![
            flow("check_environment", AuthFlowKind::ExternalProbe, None),
            flow("sso", AuthFlowKind::OAuthBrowser, None),
            flow("terminal_code", AuthFlowKind::OAuthDevice, None),
            flow("access_token", AuthFlowKind::Form, None),
        ],
    );
    for (flags, expected) in [
        (&[][..], "check_environment"),
        (&["--browser"][..], "sso"),
        (&["--device"][..], "terminal_code"),
        (&["--api-key", "key"][..], "access_token"),
        (&["--flow", "sso"][..], "sso"),
        (
            &["--flow", "access_token", "--api-key", "key"][..],
            "access_token",
        ),
    ] {
        let mut arguments = vec!["example.auth"];
        arguments.extend_from_slice(flags);
        assert_eq!(
            select_login_flow(&login_args(&arguments), &method)
                .unwrap()
                .id,
            expected
        );
    }
    let args = login_args(&["example.auth", "--flow", "sso", "--api-key", "key"]);
    assert!(
        select_login_flow(&args, &method)
            .unwrap_err()
            .to_string()
            .contains("--api-key requires a form")
    );
}

#[tokio::test]
async fn browser_start_forwards_instance_url_to_gitlab_config_and_form() {
    let instance = json!({
        "id": "instance_url", "path": "/instance_url", "title": "Instance URL", "kind": "url"
    });
    let mut method = method(
        "builtin.gitlab_duo",
        vec![flow(
            "browser",
            AuthFlowKind::OAuthBrowser,
            Some(schema(json!([instance]))),
        )],
    );
    method.config_schema = schema(json!([instance, {
        "id": "max_attempts", "path": "/max_attempts", "title": "Attempts", "kind": "integer"
    }]));
    let args = login_args(&[
        "gitlab",
        "--browser",
        "--instance-url",
        "https://git.example.test",
        "--config",
        "max_attempts=3",
    ]);
    let inputs = LoginInputs::new(&args);
    let request = build_start_request(
        &args,
        &inputs,
        &method,
        select_login_flow(&args, &method).unwrap(),
        Some("gitlab".to_owned()),
    )
    .await
    .unwrap();

    assert_eq!(
        serde_json::to_value(request).unwrap(),
        json!({
            "method_id": "builtin.gitlab_duo", "flow_id": "browser",
            "config": {"instance_url": "https://git.example.test", "max_attempts": 3},
            "form_values": {"instance_url": "https://git.example.test"},
            "redirect_uri": "http://localhost:1455/auth/callback",
            "target_provider_id": "gitlab", "staged": false,
        })
    );
}

#[tokio::test]
async fn enterprise_domain_is_forwarded_when_a_flow_declares_it() {
    let input = schema(json!([{
        "id": "enterprise_domain", "path": "/enterprise_domain", "title": "Domain", "kind": "text"
    }]));
    let args = login_args(&["copilot", "--enterprise-domain", "github.example.test"]);
    let mut method = method(
        "builtin.github_copilot",
        vec![flow(
            "device",
            AuthFlowKind::OAuthDevice,
            Some(input.clone()),
        )],
    );
    let inputs = LoginInputs::new(&args);
    let flow = &method.login_flows[0];
    let request = build_start_request(&args, &inputs, &method, flow, None)
        .await
        .unwrap();
    assert!(request.config.is_empty());
    assert_eq!(
        request.form_values["enterprise_domain"],
        json!("github.example.test")
    );
    assert_eq!(request.redirect_uri, None);

    method.config_schema = input;
    let request = build_start_request(&args, &inputs, &method, &method.login_flows[0], None)
        .await
        .unwrap();
    assert_eq!(
        request.config["enterprise_domain"],
        json!("github.example.test")
    );
    assert_eq!(
        request.form_values["enterprise_domain"],
        json!("github.example.test")
    );
}

#[tokio::test]
async fn prompt_form_resolves_plugin_fields_with_flags_and_no_stdin() {
    let form = schema(json!([
        {"id": "tenant", "path": "/tenant", "title": "Tenant", "kind": "text", "required": true},
        {"id": "pinned", "path": "/pinned", "title": "Pinned", "kind": "boolean", "default": true},
        {"id": "account", "path": "/account", "title": "Account", "kind": "text"},
        {"id": "access", "path": "/access", "title": "Access token", "kind": "text", "sensitive": true, "required": true}
    ]));
    let args = login_args(&[
        "example.auth",
        "--api-key",
        "example-key",
        "--config",
        "tenant=123",
    ]);
    let mut progress = FlowProgress::new(&args);
    let request = progress
        .next_request(
            PublicAuthFlowStep::PromptForm {
                title: "Plugin token form".to_owned(),
                description: Some("Provide the token issued by the service.".to_owned()),
                schema: form.clone(),
            },
            &LoginInputs::new(&args),
        )
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_value(request).unwrap(),
        json!({
            "form_values": {"tenant": "123", "pinned": true, "access": "example-key"}, "poll": false
        })
    );

    let args = login_args(&[
        "example.auth",
        "--config",
        "tenant=west",
        "--config",
        "access=do-not-leak",
    ]);
    let error = LoginInputs::new(&args)
        .prompt_form(&form)
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("enter access at the login prompt"));
    assert!(!error.contains("do-not-leak"));
}

#[tokio::test]
async fn device_steps_use_the_advertised_interval_and_timeout() {
    let args = login_args(&["example.auth", "--timeout-secs", "0"]);
    let mut progress = FlowProgress::new(&args);
    let error = progress
        .next_request(
            PublicAuthFlowStep::ShowDeviceCode {
                verification_uri: "https://login.example.test/device".to_owned(),
                verification_uri_complete: Some(
                    "https://login.example.test/device?code=CODE".to_owned(),
                ),
                user_code: "CODE".to_owned(),
                interval_secs: 3,
                expires_in_secs: 80,
            },
            &LoginInputs::new(&args),
        )
        .await
        .unwrap_err();
    assert!(matches!(error, AppError::Provider(message) if message == "login timed out"));
    assert!(progress.device_code_shown);
    assert_eq!(progress.poll_interval, 3);

    let args = login_args(&["example.auth", "--timeout-secs", "20"]);
    let mut progress = FlowProgress::new(&args);
    let request = progress
        .next_request(
            PublicAuthFlowStep::Pending {
                interval_secs: Some(1),
                message: Some("Waiting for device authorization.".to_owned()),
            },
            &LoginInputs::new(&args),
        )
        .await
        .unwrap();
    assert_eq!(
        request,
        ProviderAuthFlowContinueRequest {
            poll: true,
            ..EMPTY_CONTINUATION
        }
    );
}

#[test]
fn credential_lookup_prioritizes_the_id_then_resolves_all_bindings() {
    let row = |id, bound_providers| {
        json!({
            "credential_id": id, "method_id": "example.auth", "state": {"state": "active"},
            "bound_providers": bound_providers,
            "summary": {"kind_label": "Example OAuth"},
            "refresh_supported": true, "created_at_ms": 1000, "updated_at_ms": 2000
        })
    };
    let response: ProviderAuthCredentialsResponse = serde_json::from_value(json!({
        "credentials": [
            row("cred_first", vec!["relay"]),
            row("cred_second", vec!["relay", "cred_first"]),
            row("cred_third", vec!["other"]),
        ]
    }))
    .unwrap();
    let exact = resolve_auth_credentials(&response.credentials, "cred_first").unwrap();
    assert_eq!(exact, [&response.credentials[0]]);
    let bound = resolve_auth_credentials(&response.credentials, "relay").unwrap();
    assert_eq!(bound, [&response.credentials[0], &response.credentials[1]]);
    assert!(resolve_auth_credentials(&response.credentials, "unknown").is_err());
}
