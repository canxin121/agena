use super::*;

use agena_api::management::provider::{
    AuthFlowDescriptor, AuthFlowKind, AuthMethodDescriptor, CredentialSummary,
    ProviderAuthCredentialResource, ProviderAuthCredentialsResponse, ProviderAuthMethodsResponse,
    ProviderStudioSaveValidationResponse, ProviderStudioValidationField,
};
use agena_domain::AGENA_USER_AGENT;
use agena_plugin_contracts::SettingsContract;
use agena_provider::draft::{ProviderAdapterDraft, ProviderDraftUserAgentEdit};
use agena_provider::{AuthMethodId, CredentialId, ProviderConfiguredAdapterUserAgent};
use agena_tui::i18n::I18n;
use agena_tui_components::SurfaceMode;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{Terminal, backend::TestBackend};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    time::{Duration, timeout},
};
use uuid::Uuid;

use crate::{
    App, AppMessage, Overlay, ProviderStudioEditor, ProviderStudioField, ProviderStudioFocus,
    ProviderStudioOverlay, Route, provider_studio_detail_fields, provider_studio_visible_fields,
};

const ENTER: KeyEvent = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
const ESC: KeyEvent = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
const SUBMIT: KeyEvent = KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL);
const METHOD: &str = "acme.corp_sso";
const PROVIDER: &str = "gateway";

fn schema(fields: Value) -> SettingsContract {
    serde_json::from_value(json!({
        "version": 1, "root": {
            "id": "root", "path": "", "kind": "object", "title": "Settings", "fields": fields,
        }
    }))
    .unwrap()
}

fn method(id: AuthMethodId, title: &str, protocols: &[&str]) -> AuthMethodDescriptor {
    AuthMethodDescriptor {
        id,
        display_name: title.into(),
        description: "Fixture auth method".into(),
        owner_plugin: None,
        requires_credential: false,
        config_schema: SettingsContract::empty_object("Auth settings", ""),
        login_flows: Vec::new(),
        compatible_protocols: protocols.iter().map(|id| (*id).to_owned()).collect(),
        supports_request_signing: false,
        supports_model_discovery: false,
        supports_refresh: false,
        dialect: None,
        allowed_auth_origins: Vec::new(),
        allowed_endpoint_hosts: Vec::new(),
    }
}

fn plugin_method() -> AuthMethodDescriptor {
    let mut descriptor = method(
        METHOD.parse().unwrap(),
        "Corporate SSO",
        &["openai_responses", "gemini_interactions"],
    );
    descriptor.owner_plugin = Some("acme".into());
    descriptor.requires_credential = true;
    descriptor.supports_refresh = true;
    descriptor.config_schema = schema(json!([
        {"id":"tenant","path":"/tenant","title":"Tenant","kind":"text","required":true},
        {"id":"verify","path":"/verify","title":"Verify identity","kind":"boolean","default":true},
        {"id":"attempts","path":"/attempts","title":"Attempts","kind":"integer"},
        {"id":"weight","path":"/weight","title":"Weight","kind":"number"},
        {"id":"scope","path":"/scope","title":"Scope","kind":"choice","options":[
            {"id":"team","title":"Team","value":"team"},
            {"id":"global","title":"Global","value":2}
        ]},
        {"id":"claims","path":"/claims","title":"Claims","kind":"record","value":{
            "id":"entry","path":"/claims/entry","title":"Claim","kind":"text"
        }},
        {"id":"pin_hint","path":"/pin_hint","title":"Hidden PIN","kind":"text","secret":true,"default":"omit-me"}
    ]));
    descriptor.login_flows = [
        ("form", "Sign in with a form", AuthFlowKind::Form),
        ("browser", "Sign in in browser", AuthFlowKind::OAuthBrowser),
        (
            "device",
            "Sign in with device code",
            AuthFlowKind::OAuthDevice,
        ),
    ]
    .into_iter()
    .map(|(id, label, kind)| AuthFlowDescriptor {
        id: id.into(),
        label: label.into(),
        description: None,
        kind,
        input_schema: None,
    })
    .collect();
    descriptor
}

fn studio(app: &mut App) -> &mut ProviderStudioOverlay {
    let Route::ProviderStudio(dialog) = &mut app.current_route else {
        panic!("expected Provider Studio");
    };
    dialog
}

fn offline_studio(backend: TuiBackend, provider_id: Option<&str>) -> App {
    let mut app = App::new_with_backend(backend, crate::LaunchOptions::default(), I18n::english());
    let providers = app.application.provider_summaries();
    let rows = crate::provider_studio_provider_rows(&app.i18n, &providers);
    let selected = rows
        .iter()
        .position(|row| row.provider_id.as_deref() == provider_id)
        .unwrap();
    let mut dialog = app.build_provider_studio_overlay(selected, rows);
    app.load_provider_studio_draft(&mut dialog, provider_id, None);
    let request_id = Uuid::new_v4();
    dialog.auth_catalog_request = Some(request_id);
    app.current_route = Route::ProviderStudio(Box::new(dialog));
    app.handle_message(AppMessage::ProviderStudioAuthCatalogLoaded {
        request_id,
        methods: Ok(ProviderAuthMethodsResponse {
            methods: vec![
                method(AuthMethodId::core_none(), "No auth", &[]),
                method(
                    AuthMethodId::builtin_cline(),
                    "Cline",
                    &["openai_chat_completions"],
                ),
                plugin_method(),
            ],
        }),
        credentials: Ok(ProviderAuthCredentialsResponse {
            credentials: Vec::new(),
        }),
    });
    app
}

fn commit_field(app: &mut App, field: ProviderStudioField, value: &str) -> crate::UiResult<()> {
    let (host, mut dialog) = app.take_provider_studio_dialog().unwrap();
    let result = app.commit_provider_studio_field(&mut dialog, field, value.to_owned());
    app.restore_provider_studio_dialog(host, dialog);
    result
}

fn focus_field(app: &mut App, field: ProviderStudioField) {
    let dialog = studio(app);
    let index = provider_studio_visible_fields(dialog)
        .iter()
        .position(|candidate| *candidate == field)
        .unwrap();
    dialog.selection.set_focus(ProviderStudioFocus::Fields);
    dialog.selection.set_top_selected(index);
}

fn focus_adapter(app: &mut App, adapter_id: &str) {
    let dialog = studio(app);
    let index = dialog
        .adapter_candidate_ids
        .iter()
        .position(|id| id == adapter_id)
        .unwrap();
    dialog.selection.set_focus(ProviderStudioFocus::Adapters);
    dialog.selection.set_left_selected(index);
}

fn editor(app: &mut App) -> &mut ProviderStudioEditor {
    assert!(app.overlay.is_none());
    studio(app)
        .editor
        .as_mut()
        .expect("expected the Provider Studio editor")
}

fn render_studio(app: &App) -> String {
    let Route::ProviderStudio(dialog) = &app.current_route else {
        panic!("expected Provider Studio");
    };
    let mut terminal = Terminal::new(TestBackend::new(118, 42)).unwrap();
    let frame = terminal
        .draw(|frame| {
            app.render_provider_studio_overlay(frame, frame.area(), dialog, SurfaceMode::Route);
        })
        .unwrap();
    frame
        .buffer
        .content()
        .chunks(118)
        .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn provider_studio_discovers_plugin_fields_and_filters_protocols() {
    let temp = tempfile::tempdir().unwrap();
    let mut app = offline_studio(
        TuiBackend::isolated_test_backend(temp.path().to_path_buf()),
        None,
    );
    let (host, mut dialog) = app.take_provider_studio_dialog().unwrap();
    let choices = app
        .provider_studio_field_choice_items(&dialog, ProviderStudioField::AuthMethod)
        .unwrap();
    assert_eq!(
        choices
            .iter()
            .map(|item| (item.value.as_str(), item.label.as_str()))
            .collect::<Vec<_>>(),
        [
            ("core.none", "No auth"),
            ("builtin.cline", "Cline"),
            (METHOD, "Corporate SSO [acme]")
        ],
    );
    for id in ["openai_responses", "anthropic"] {
        dialog
            .draft
            .adapters
            .entry(id.into())
            .or_default()
            .user_agent_edit = Some(ProviderDraftUserAgentEdit::Custom {
            user_agent: "custom/1.0".into(),
        });
    }
    app.restore_provider_studio_dialog(host, dialog);
    commit_field(&mut app, ProviderStudioField::AuthMethod, METHOD).unwrap();
    assert_eq!(
        studio(&mut app).adapter_candidate_ids,
        ["openai_responses", "gemini_interactions"]
    );
    assert_eq!(
        studio(&mut app).draft.adapters.keys().collect::<Vec<_>>(),
        &["openai_responses"]
    );
    assert_eq!(
        studio(&mut app).draft.auth.config,
        [("verify".into(), json!(true))].into()
    );
    assert!(render_studio(&app).contains("Corporate SSO [acme]"));

    for (index, input) in [
        (0, "engineering"),
        (1, "false"),
        (2, "3"),
        (3, "0.75"),
        (4, "2"),
        (5, "group=ops, zone=internal"),
    ] {
        commit_field(&mut app, ProviderStudioField::AuthConfig(index), input).unwrap();
    }
    assert!(
        commit_field(
            &mut app,
            ProviderStudioField::AuthConfig(5),
            r#"{"access_token":"never-store"}"#
        )
        .is_err()
    );
    assert!(commit_field(&mut app, ProviderStudioField::AuthConfig(6), "never-store").is_err());
    assert_eq!(
        serde_json::to_value(&studio(&mut app).draft.auth.config).unwrap(),
        json!({
            "tenant":"engineering", "verify":false, "attempts":3, "weight":0.75,
            "scope":2, "claims":{"group":"ops","zone":"internal"},
        })
    );
    let (host, dialog) = app.take_provider_studio_dialog().unwrap();
    let choices = app
        .provider_studio_field_choice_items(&dialog, ProviderStudioField::AuthConfig(4))
        .unwrap();
    assert_eq!(choices[1].label, "Global");
    assert_eq!(choices[1].value, "2");
    assert!(!provider_studio_detail_fields(&dialog).contains(&ProviderStudioField::AuthConfig(6)));
    app.restore_provider_studio_dialog(host, dialog);

    for (field, input) in [
        (
            ProviderStudioField::BaseUrl,
            "https://provider.example.test",
        ),
        (ProviderStudioField::OpenAiPath, "/custom/v1"),
        (ProviderStudioField::AnthropicPath, "/messages-api"),
        (ProviderStudioField::GeminiPath, "/gemini-api"),
        (ProviderStudioField::RequestTimeoutSecs, "50"),
        (ProviderStudioField::ConnectTimeoutSecs, "7"),
        (
            ProviderStudioField::Dialect,
            r#"{"request_rules":{"force_stream":true}}"#,
        ),
    ] {
        commit_field(&mut app, field, input).unwrap();
    }
    let draft = &studio(&mut app).draft;
    assert_eq!(
        draft.endpoint.base_url.as_deref(),
        Some("https://provider.example.test")
    );
    assert_eq!(draft.endpoint.protocol_paths.openai, "/custom/v1");
    assert_eq!(draft.endpoint.protocol_paths.anthropic, "/messages-api");
    assert_eq!(draft.endpoint.protocol_paths.gemini, "/gemini-api");
    assert_eq!(draft.network.request_timeout_secs, 50);
    assert_eq!(draft.network.connect_timeout_secs, 7);
    assert_eq!(
        draft.dialect.as_ref().unwrap().request_rules.force_stream,
        Some(true)
    );

    focus_field(&mut app, ProviderStudioField::Settings);
    app.handle_key_event(ENTER);
    let screen = render_studio(&app);
    for value in [
        "Tenant",
        "engineering",
        "Verify identity",
        "Attempts",
        "Weight",
        "Global",
        "/custom/v1",
    ] {
        assert!(screen.contains(value), "missing {value} in {screen}");
    }
    assert!(!screen.contains("Hidden PIN"));
}

#[test]
fn provider_studio_displays_unavailable_reason_in_picker_and_detail() {
    let temp = tempfile::tempdir().unwrap();
    let backend = TuiBackend::isolated_test_backend(temp.path().to_path_buf());
    backend
        .inner
        .providers
        .try_write()
        .unwrap()
        .push(ProviderSummaryResource {
            provider_id: PROVIDER.into(),
            adapters: Vec::new(),
            auth_method: Some(METHOD.parse().unwrap()),
            availability: ProviderAvailabilityStatus::Unavailable {
                reason: "SSO plugin is inactive".into(),
            },
        });
    let mut draft = ProviderConfigDraft::new_empty();
    draft.provider_id = PROVIDER.into();
    draft.source_provider_id = Some(PROVIDER.into());
    draft.auth.method = METHOD.parse().unwrap();
    backend
        .inner
        .provider_drafts
        .try_write()
        .unwrap()
        .insert(PROVIDER.into(), draft);

    let mut app = offline_studio(backend, Some(PROVIDER));
    let picker = app.build_provider_list_overlay("", false);
    let row = picker
        .presentation
        .items
        .iter()
        .find(|item| item.label == PROVIDER)
        .unwrap();
    assert!(row.detail.starts_with("Unavailable"));
    assert!(row.detail.contains("SSO plugin is inactive"));
    let screen = render_studio(&app);
    assert!(screen.contains("Unavailable"));
    assert!(screen.contains("SSO plugin is inactive"));
    focus_field(&mut app, ProviderStudioField::Settings);
    app.handle_key_event(ENTER);
    assert!(render_studio(&app).contains("SSO plugin is inactive"));
}

#[test]
fn provider_studio_edits_and_resets_user_agents_from_the_adapter_row() {
    let temp = tempfile::tempdir().unwrap();
    let adapter_id = "openai_responses";
    let i18n = I18n::english();
    let mut app = offline_studio(
        TuiBackend::isolated_test_backend(temp.path().to_path_buf()),
        None,
    );
    focus_adapter(&mut app, adapter_id);
    let row = |app: &mut App| {
        crate::provider_studio_adapter_user_agent_display(&i18n, studio(app), adapter_id).unwrap()
    };

    for (configured, has_extra_user_agent_header) in [
        (None, false),
        (Some("saved-agent/1.0"), false),
        (Some("saved-agent/1.0\tteam"), true),
    ] {
        studio(&mut app).draft.adapters.insert(
            adapter_id.into(),
            ProviderAdapterDraft {
                configured_user_agent: Some(ProviderConfiguredAdapterUserAgent {
                    user_agent: configured.map(str::to_owned),
                    has_extra_user_agent_header,
                }),
                ..ProviderAdapterDraft::default()
            },
        );
        let fallback = if has_extra_user_agent_header {
            "extra_headers"
        } else {
            AGENA_USER_AGENT
        };
        assert!(row(&mut app).contains(&configured.unwrap_or(fallback).replace('\t', "␉")));

        app.handle_key_event(ENTER);
        let agent_editor = editor(&mut app);
        assert!(agent_editor.prompt.contains(fallback));
        assert_eq!(
            agent_editor.input.text(),
            configured.unwrap_or_default().replace('\t', "␉")
        );
        app.handle_key_event(ENTER);
        assert!(studio(&mut app).editor.is_none());
        assert!(agent_edit(&mut app, adapter_id).is_none());

        app.handle_key_event(ENTER);
        editor(&mut app).input.set_text("bad\nheader".to_owned());
        app.handle_key_event(ENTER);
        assert!(agent_edit(&mut app, adapter_id).is_none());
        let agent_editor = editor(&mut app);
        assert_eq!(agent_editor.input.text(), "bad\nheader");
        agent_editor.input.set_text(" edited-agent/2.0 ".to_owned());
        app.handle_key_event(ENTER);
        assert_eq!(
            agent_edit(&mut app, adapter_id),
            Some(&ProviderDraftUserAgentEdit::Custom {
                user_agent: "edited-agent/2.0".to_owned()
            }),
        );
        assert!(row(&mut app).contains("edited-agent/2.0"));

        app.handle_key_event(ENTER);
        let input = &mut editor(&mut app).input;
        assert_eq!(input.text(), "edited-agent/2.0");
        input.clear();
        app.handle_paste(format!("  {} ", configured.unwrap_or_default()));
        app.handle_key_event(ENTER);
        assert!(agent_edit(&mut app, adapter_id).is_none());

        app.handle_key_event(ENTER);
        editor(&mut app).input.set_text("  ".to_owned());
        app.handle_key_event(ENTER);
        assert_eq!(
            agent_edit(&mut app, adapter_id),
            configured.map(|_| &ProviderDraftUserAgentEdit::Default)
        );
        assert!(row(&mut app).contains(fallback));
        app.handle_key_event(ENTER);
        assert_eq!(editor(&mut app).input.text(), "");
        app.handle_key_event(ESC);
    }
}

fn agent_edit<'a>(app: &'a mut App, adapter_id: &str) -> Option<&'a ProviderDraftUserAgentEdit> {
    studio(app)
        .draft
        .adapters
        .get(adapter_id)?
        .user_agent_edit
        .as_ref()
}

#[test]
fn provider_studio_ignores_model_discovery_started_before_a_user_agent_edit() {
    use agena_api::resource::ProviderAdapterModelsResponse;

    let temp = tempfile::tempdir().unwrap();
    let backend = TuiBackend::isolated_test_backend(temp.path().to_path_buf());
    let mut app = offline_studio(backend, None);
    let adapter_id = "openai_responses";
    let (host, mut dialog) = app.take_provider_studio_dialog().unwrap();
    dialog.selected_adapter_ids.insert(adapter_id.to_owned());
    let request_id = Uuid::new_v4();
    dialog.pending_adapter_models = Some(request_id);
    dialog.listing_adapter_models = true;
    app.open_provider_studio_user_agent_editor(&mut dialog, adapter_id.to_owned());
    app.restore_provider_studio_dialog(host, dialog);

    app.handle_key_event(ENTER);
    assert_eq!(studio(&mut app).pending_adapter_models, Some(request_id));
    assert!(studio(&mut app).listing_adapter_models);

    focus_adapter(&mut app, adapter_id);
    app.handle_key_event(ENTER);
    editor(&mut app).input.set_text("custom/1.0".into());
    app.handle_key_event(ENTER);
    assert_eq!(
        agent_edit(&mut app, adapter_id).unwrap().user_agent(),
        Some("custom/1.0")
    );
    assert!(studio(&mut app).pending_adapter_models.is_none());
    assert!(!studio(&mut app).listing_adapter_models);

    app.handle_provider_studio_adapter_models_loaded(
        request_id,
        Ok(ProviderAdapterModelsResponse {
            provider_id: PROVIDER.to_owned(),
            adapters: vec![ProviderAdapterModelsResource {
                adapter_id: adapter_id.to_owned(),
                enabled: true,
                resolved_base_url: None,
                models: Vec::new(),
                failure: None,
            }],
        }),
    );
    assert!(studio(&mut app).adapter_models.is_empty());
}

#[test]
fn provider_studio_preserves_sibling_user_agent_edits_after_an_adapter_save() {
    let temp = tempfile::tempdir().unwrap();
    let backend = TuiBackend::isolated_test_backend(temp.path().to_path_buf());
    let mut draft = ProviderConfigDraft::new_empty();
    draft.provider_id = PROVIDER.into();
    draft.source_provider_id = Some(PROVIDER.into());
    backend
        .inner
        .providers
        .try_write()
        .unwrap()
        .push(ProviderSummaryResource {
            provider_id: PROVIDER.into(),
            adapters: Vec::new(),
            auth_method: None,
            availability: Default::default(),
        });
    backend
        .inner
        .provider_drafts
        .try_write()
        .unwrap()
        .insert(PROVIDER.into(), draft.clone());
    let mut app = offline_studio(backend.clone(), Some(PROVIDER));
    for (id, value) in [
        ("anthropic", "sibling-agent/2.0"),
        ("openai_responses", "saved-agent/1.0"),
    ] {
        focus_adapter(&mut app, id);
        app.handle_key_event(ENTER);
        assert_eq!(editor(&mut app).input.text(), "");
        editor(&mut app).input.set_text(value.into());
        app.handle_key_event(ENTER);
    }
    let request_id = studio(&mut app).begin_save();
    draft
        .adapters
        .entry("openai_responses".into())
        .or_default()
        .configured_user_agent = Some(ProviderConfiguredAdapterUserAgent {
        user_agent: Some("saved-agent/1.0".into()),
        has_extra_user_agent_header: false,
    });
    backend
        .inner
        .provider_drafts
        .try_write()
        .unwrap()
        .insert(PROVIDER.into(), draft);
    app.route_stack
        .push(std::mem::replace(&mut app.current_route, Route::Main));
    app.handle_provider_studio_saved(
        request_id,
        PROVIDER.into(),
        Ok(ProviderStudioSaveResult::AdapterSaved {
            provider_id: PROVIDER.into(),
            adapter_id: "openai_responses".into(),
        }),
    );
    let Some(Route::ProviderStudio(dialog)) = app.route_stack.pop() else {
        panic!("expected the suspended Provider Studio");
    };
    assert!(dialog.save_request.is_none());
    let adapter = &dialog.draft.adapters["openai_responses"];
    assert!(adapter.user_agent_edit.is_none());
    assert_eq!(
        adapter
            .configured_user_agent
            .as_ref()
            .unwrap()
            .user_agent
            .as_deref(),
        Some("saved-agent/1.0")
    );
    assert_eq!(
        dialog.draft.adapters["anthropic"]
            .user_agent_edit
            .as_ref()
            .unwrap()
            .user_agent(),
        Some("sibling-agent/2.0")
    );
}

#[test]
fn provider_studio_transport_preserves_validation_fields_and_paths() {
    let i18n = I18n::resolve(Some("zh-CN"), None);
    let validation = ProviderStudioValidationProblem {
        field: ProviderStudioValidationField::AuthConfig,
        path: Some("/tenant".into()),
        message: "Enter an organization name.".into(),
    };
    let error =
        ClientError::ProviderStudioValidation(Box::new(ProviderStudioSaveValidationResponse {
            problem: crate::UiFailure::message(&validation.message)
                .failure
                .as_ref()
                .into(),
            validation: validation.clone(),
        }));
    let error = provider_studio_client_error(error);
    assert!(
        matches!(&error, ProviderStudioSaveFailure::Validation(problem) if problem == &validation)
    );
    let message = crate::provider_studio_save_error_message(&i18n, &error);
    assert!(message.contains("/tenant"));
    assert!(message.contains("Enter an organization name."));
}

#[tokio::test]
async fn provider_studio_runs_plugin_forms_browser_and_device_login() {
    let (_temp, peer, mut app) = auth_studio().await;
    focus_adapter(&mut app, "openai_responses");
    app.handle_key_event(ENTER);
    editor(&mut app).input.set_text("custom-agent/1.0".into());
    app.handle_key_event(ENTER);

    choose_credential(&mut app, "flow:form");
    let form = schema(json!([
        {"id":"password","path":"/password","title":"Access phrase","kind":"text","required":true,"secret":true}
    ]));
    reply_start(&peer, "form", json!({
        "kind":"prompt_form", "title":"Verify identity", "description":"Enter the access phrase", "schema":form,
    })).await;
    next_message(&mut app).await;
    assert!(render_studio(&app).contains("Access phrase"));

    app.handle_key_event(ENTER);
    app.handle_paste("fixture-private-phrase".into());
    let screen = render_studio(&app);
    assert!(screen.contains("••••"));
    assert!(!screen.contains("fixture-private-phrase"));
    assert!(!format!("{:?}", studio(&mut app)).contains("fixture-private-phrase"));
    app.handle_key_event(ENTER);
    assert!(!render_studio(&app).contains("fixture-private-phrase"));
    studio(&mut app).dirty = false;
    app.handle_key_event(SUBMIT);
    reply_continue(
        &peer,
        "form",
        json!({"form_values":{"password":"fixture-private-phrase"},"poll":false}),
        completed("cred_form"),
    )
    .await;
    next_message(&mut app).await;
    assert_attached(&mut app, "cred_form");
    assert!(!studio(&mut app).draft.auth.config.contains_key("password"));

    choose_credential(&mut app, "flow:browser");
    const AUTHORIZE_URL: &str = "https://sso.example.test/authorize?state=fixture-state";
    reply_start(
        &peer,
        "browser",
        json!({
            "kind":"open_browser", "authorize_url":AUTHORIZE_URL, "state":"fixture-state",
            "callback_mode":"loopback", "callback_port_hint":1455, "instructions":"Sign in to Acme",
        }),
    )
    .await;
    next_message(&mut app).await;
    assert!(render_studio(&app).contains(AUTHORIZE_URL));
    app.handle_key_event(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE));
    assert!(
        matches!(app.pending_ui_action.take(), Some(crate::UiAction::CopyText { text, .. }) if text == AUTHORIZE_URL)
    );
    app.handle_key_event(ENTER);
    let callback_url = "http://localhost:1455/callback?code=fixture-code&state=fixture-state";
    app.handle_paste(callback_url.into());
    assert!(!render_studio(&app).contains("fixture-code"));
    app.handle_key_event(ENTER);
    reply_continue(
        &peer,
        "browser",
        json!({"form_values":{},"poll":false,"callback_url":callback_url}),
        json!({"kind":"failed","retryable":true,"message":"Please try again"}),
    )
    .await;
    next_message(&mut app).await;
    assert!(render_studio(&app).contains("Please try again"));

    app.handle_key_event(ENTER);
    app.handle_paste("fixture-manual-code".into());
    app.handle_key_event(ENTER);
    studio(&mut app).dirty = false;
    reply_continue(
        &peer,
        "browser",
        json!({
            "form_values":{},"poll":false,"code":"fixture-manual-code","state":"fixture-state"
        }),
        completed("cred_browser"),
    )
    .await;
    next_message(&mut app).await;
    assert_attached(&mut app, "cred_browser");

    choose_credential(&mut app, "flow:device");
    reply_start(
        &peer,
        "device",
        json!({
            "kind":"show_device_code", "verification_uri":"https://sso.example.test/verify",
            "verification_uri_complete":"https://sso.example.test/verify?code=WXYZ-1234",
            "user_code":"WXYZ-1234","interval_secs":2,"expires_in_secs":60,
        }),
    )
    .await;
    let before = std::time::Instant::now();
    next_message(&mut app).await;
    let flow = studio(&mut app).auth_flow.as_ref().unwrap();
    assert_eq!(flow.progress.poll_interval, Some(Duration::from_secs(2)));
    let deadline = flow.next_poll_at.unwrap();
    assert!(deadline >= before + Duration::from_secs(2));
    assert!(render_studio(&app).contains("WXYZ-1234"));
    app.poll_provider_studio_auth_if_due(deadline - Duration::from_millis(1));
    assert!(
        studio(&mut app)
            .auth_flow
            .as_ref()
            .unwrap()
            .pending
            .is_none()
    );

    app.poll_provider_studio_auth_if_due(deadline);
    reply_continue(
        &peer,
        "device",
        json!({"form_values":{},"poll":true}),
        json!({"kind":"pending","interval_secs":3,"message":"Waiting for approval"}),
    )
    .await;
    next_message(&mut app).await;
    let screen = render_studio(&app);
    assert!(screen.contains("WXYZ-1234"));
    assert!(screen.contains("Waiting for approval"));

    let flow = studio(&mut app).auth_flow.as_ref().unwrap();
    assert_eq!(flow.progress.poll_interval, Some(Duration::from_secs(3)));
    let deadline = flow.next_poll_at.unwrap();
    app.poll_provider_studio_auth_if_due(deadline);
    studio(&mut app).dirty = false;
    reply_continue(
        &peer,
        "device",
        json!({"form_values":{},"poll":true}),
        completed("cred_device"),
    )
    .await;
    next_message(&mut app).await;
    assert_attached(&mut app, "cred_device");
    assert_eq!(
        agent_edit(&mut app, "openai_responses")
            .unwrap()
            .user_agent(),
        Some("custom-agent/1.0")
    );
    focus_adapter(&mut app, "openai_responses");
    app.handle_key_event(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE));
    app.handle_key_event(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL));
    let (socket, request, body) = read_request(&peer).await;
    assert_eq!(request, "POST /api/v1/provider-studio/draft/models");
    assert_eq!(body["adapter_ids"], json!(["openai_responses"]));
    assert_eq!(body["draft"]["auth"]["credential_id"], "cred_device");
    assert_eq!(
        body["draft"]["adapters"]["openai_responses"]["user_agent_edit"]["user_agent"],
        "custom-agent/1.0"
    );
    reply(
        socket,
        Some(json!({
            "provider_id":PROVIDER, "adapters":[{
                "adapter_id":"openai_responses", "enabled":true, "models":[],
                "resolved_base_url":"https://sso.example.test/v1"
            }]
        })),
    )
    .await;
    next_message(&mut app).await;
    assert_eq!(
        studio(&mut app).adapter_models[0]
            .resolved_base_url
            .as_deref(),
        Some("https://sso.example.test/v1")
    );
}

#[tokio::test]
async fn provider_studio_cancels_pending_flow_and_manages_matching_credentials() {
    let (_temp, peer, mut app) = auth_studio().await;
    choose_credential(&mut app, "flow:device");
    app.handle_key_event(ESC);
    reply_start(
        &peer,
        "device",
        json!({"kind":"pending","interval_secs":5,"message":null}),
    )
    .await;
    next_message(&mut app).await;
    let (socket, request, body) = read_request(&peer).await;
    assert_eq!(request, "DELETE /api/v1/provider-auth/flows/flow-device");
    assert!(body.is_null());
    reply(socket, None).await;
    next_message(&mut app).await;
    assert!(studio(&mut app).auth_flow.is_none());
    assert!(studio(&mut app).draft.auth.credential_id.is_none());

    assert_eq!(
        credential_menu_values(&mut app),
        [
            "flow:form",
            "flow:browser",
            "flow:device",
            "credential:cred_saved"
        ]
    );
    choose_credential(&mut app, "credential:cred_saved");
    assert_attached(&mut app, "cred_saved");
    assert!(credential_menu_values(&mut app).contains(&"refresh".to_owned()));
    choose_credential(&mut app, "refresh");
    let (socket, request, body) = read_request(&peer).await;
    assert_eq!(
        request,
        "POST /api/v1/provider-auth/credentials/cred_saved/refresh"
    );
    assert!(body.is_null());
    reply(
        socket,
        Some(json!(credential("cred_saved", METHOD, "Refreshed account"))),
    )
    .await;
    next_message(&mut app).await;
    assert_eq!(
        studio(&mut app)
            .draft
            .auth
            .credential_summary
            .as_ref()
            .unwrap()
            .account_label
            .as_deref(),
        Some("Refreshed account")
    );

    choose_credential(&mut app, "disconnect");
    let Some(Overlay::Confirm(dialog)) = app.overlay.take() else {
        panic!("expected credential deletion confirmation");
    };
    app.handle_confirm_action(dialog.action);
    let (socket, request, body) = read_request(&peer).await;
    assert_eq!(
        request,
        "DELETE /api/v1/provider-auth/credentials/cred_saved"
    );
    assert!(body.is_null());
    reply(socket, None).await;
    next_message(&mut app).await;
    let dialog = studio(&mut app);
    assert!(dialog.draft.auth.credential_id.is_none());
    assert!(dialog.draft.auth.credential_summary.is_none());
    assert!(
        dialog
            .auth_credentials
            .iter()
            .all(|credential| credential.credential_id.as_ref() != "cred_saved")
    );
}

async fn auth_studio() -> (tempfile::TempDir, TcpListener, App) {
    let peer = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let temp = tempfile::tempdir().unwrap();
    let endpoint = format!("http://{}", peer.local_addr().unwrap());
    let backend =
        TuiBackend::isolated_test_backend_with_endpoint(temp.path().to_path_buf(), &endpoint);
    let mut app = App::new_with_backend(backend, crate::LaunchOptions::default(), I18n::english());
    app.open_provider_studio(Some(PROVIDER));
    let mut observed = Vec::new();
    for _ in 0..2 {
        let (socket, request, body) = read_request(&peer).await;
        assert!(body.is_null());
        let response = match request.as_str() {
            "GET /api/v1/provider-auth/methods" => json!({"methods":[
                method(AuthMethodId::core_none(), "No auth", &[]),
                plugin_method(),
            ]}),
            "GET /api/v1/provider-auth/credentials" => json!({"credentials":[
                credential("cred_saved", METHOD, "Fixture account"),
                credential("cred_other", "other.auth", "Another account"),
            ]}),
            _ => panic!("unexpected request {request}"),
        };
        reply(socket, Some(response)).await;
        observed.push(request);
    }
    assert_ne!(observed[0], observed[1]);
    next_message(&mut app).await;
    focus_field(&mut app, ProviderStudioField::AuthMethod);
    app.handle_key_event(ENTER);
    choose(&mut app, METHOD);
    commit_field(&mut app, ProviderStudioField::AuthConfig(0), "engineering").unwrap();
    (temp, peer, app)
}

fn credential_menu_values(app: &mut App) -> Vec<String> {
    focus_field(app, ProviderStudioField::Credentials);
    app.handle_key_event(ENTER);
    let Some(Overlay::Choice(dialog)) = app.overlay.take() else {
        panic!("expected credential picker");
    };
    dialog
        .presentation
        .items
        .iter()
        .map(|item| item.value.clone())
        .collect()
}

fn choose_credential(app: &mut App, value: &str) {
    focus_field(app, ProviderStudioField::Credentials);
    app.handle_key_event(ENTER);
    choose(app, value);
}

fn choose(app: &mut App, value: &str) {
    let Some(Overlay::Choice(mut overlay)) = app.overlay.take() else {
        panic!("expected a choice picker");
    };
    assert!(
        overlay
            .presentation
            .items
            .iter()
            .any(|item| item.value == value)
    );
    assert!(app.commit_choice_overlay(
        &mut overlay,
        agena_tui::choice::ChoiceSelection::Item {
            value: value.into()
        },
    ));
}

fn summary(account: &str) -> CredentialSummary {
    CredentialSummary {
        kind_label: "Corporate SSO".into(),
        account_label: Some(account.into()),
        account_id: None,
        enterprise_host: None,
        expires_at_ms: None,
        detail: None,
    }
}

fn credential(id: &str, method: &str, account: &str) -> ProviderAuthCredentialResource {
    ProviderAuthCredentialResource {
        credential_id: id.parse().unwrap(),
        method_id: method.parse().unwrap(),
        owner_plugin: Some("acme".into()),
        state: agena_provider::CredentialLifecycleState::Active,
        summary: summary(account),
        bound_providers: Vec::new(),
        refresh_supported: true,
        created_at_ms: 1,
        updated_at_ms: 1,
    }
}

fn completed(id: &str) -> Value {
    json!({"kind":"completed", "credential_id":id, "summary":summary("Fixture account")})
}

fn assert_attached(app: &mut App, id: &str) {
    let dialog = studio(app);
    assert!(dialog.auth_flow.is_none());
    assert!(dialog.dirty);
    assert_eq!(
        dialog.draft.auth.credential_id,
        Some(id.parse::<CredentialId>().unwrap())
    );
    assert_eq!(
        dialog.draft.auth.credential_summary,
        Some(summary("Fixture account"))
    );
}

async fn next_message(app: &mut App) {
    let message = timeout(Duration::from_secs(5), app.rx.recv())
        .await
        .unwrap()
        .unwrap();
    app.handle_message(message);
}

async fn reply_start(peer: &TcpListener, flow: &str, step: Value) {
    let (socket, request, body) = read_request(peer).await;
    assert_eq!(request, "POST /api/v1/provider-auth/flows/start");
    assert_eq!(
        body,
        json!({
            "method_id":METHOD, "flow_id":flow, "config":{"tenant":"engineering","verify":true},
            "form_values":{}, "target_provider_id":PROVIDER, "staged":true,
        })
    );
    reply(
        socket,
        Some(json!({"flow_id":format!("flow-{flow}"),"method_id":METHOD,"step":step})),
    )
    .await;
}

async fn reply_continue(peer: &TcpListener, flow: &str, expected: Value, step: Value) {
    let (socket, request, body) = read_request(peer).await;
    assert_eq!(
        request,
        format!("POST /api/v1/provider-auth/flows/flow-{flow}/continue")
    );
    assert_eq!(body, expected);
    reply(
        socket,
        Some(json!({"flow_id":format!("flow-{flow}"),"method_id":METHOD,"step":step})),
    )
    .await;
}

async fn read_request(peer: &TcpListener) -> (TcpStream, String, Value) {
    timeout(Duration::from_secs(5), async {
        let (socket, _) = peer.accept().await.unwrap();
        let mut reader = BufReader::new(socket);
        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();
        let request = line
            .trim_end()
            .strip_suffix(" HTTP/1.1")
            .unwrap()
            .to_owned();
        let mut length = 0;
        loop {
            line.clear();
            assert!(reader.read_line(&mut line).await.unwrap() > 0);
            if line == "\r\n" {
                break;
            }
            if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                length = value.trim().parse().unwrap();
            }
        }
        let mut body = vec![0; length];
        reader.read_exact(&mut body).await.unwrap();
        let value = if body.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&body).unwrap()
        };
        (reader.into_inner(), request, value)
    })
    .await
    .unwrap()
}

async fn reply(mut socket: TcpStream, value: Option<Value>) {
    let response = if let Some(value) = value {
        let body = value.to_string();
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    } else {
        "HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n".to_owned()
    };
    socket.write_all(response.as_bytes()).await.unwrap();
}
