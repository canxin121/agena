use std::{future::Future, time::Instant};

use agena_api::management::provider::{
    AuthFlowDescriptor, CredentialId, CredentialLifecycleState, ProviderAuthCredentialResource,
    ProviderAuthCredentialsResponse, ProviderAuthFlowContinueRequest, ProviderAuthFlowResponse,
    ProviderAuthFlowStartRequest, ProviderAuthMethodsResponse, PublicAuthFlowStep,
};
use agena_client::ClientError;
use agena_plugin_contracts::SettingsContract;
use agena_tui::choice::ChoicePresentationStyle;
use agena_tui_provider_studio::{AuthFlowProgress, attach_credential};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use uuid::Uuid;

use super::{
    AuthValues, auth_schema_defaults, auth_schema_fields, auth_setting_choices, auth_setting_input,
    auth_setting_prompt, credential_label, edit_auth_setting, provider_studio_auth_method,
};
use crate::{
    App, AppMessage, ChoiceOverlayAction, ConfirmAction, Editor, JsonValue, Overlay,
    ProviderStudioEditor, ProviderStudioEditorAction, ProviderStudioOverlay, SelectionCursor,
    UiFailure, UiResult, choice_item_with_value,
};

#[derive(Clone)]
pub(crate) struct ProviderStudioAuthFlow {
    login_id: String,
    pub(crate) label: String,
    execution_id: Option<String>,
    start_schema: Option<Box<SettingsContract>>,
    pub(crate) progress: AuthFlowProgress,
    pub(crate) form_values: AuthValues,
    pub(crate) selection: SelectionCursor,
    pub(crate) pending: Option<Uuid>,
    cancelling: bool,
    pub(crate) next_poll_at: Option<Instant>,
    pub(crate) error: Option<String>,
}

impl ProviderStudioAuthFlow {
    fn new(descriptor: &AuthFlowDescriptor) -> Self {
        let start_schema = descriptor
            .input_schema
            .as_ref()
            .filter(|schema| !schema.accepts_only_empty_object());
        Self {
            login_id: descriptor.id.clone(),
            label: descriptor.label.clone(),
            execution_id: None,
            start_schema: start_schema.cloned().map(Box::new),
            progress: AuthFlowProgress::default(),
            form_values: start_schema.map(auth_schema_defaults).unwrap_or_default(),
            selection: SelectionCursor::default(),
            pending: None,
            cancelling: false,
            next_poll_at: None,
            error: None,
        }
    }

    pub(crate) fn form_schema(&self) -> Option<&SettingsContract> {
        match self.progress.step.as_ref() {
            Some(PublicAuthFlowStep::PromptForm { schema, .. }) => Some(schema),
            None => self.start_schema.as_deref(),
            _ => None,
        }
    }

    pub(crate) fn copy_url(&self) -> Option<&str> {
        if let Some(device) = &self.progress.device {
            return Some(
                device
                    .verification_uri_complete
                    .as_deref()
                    .unwrap_or(&device.verification_uri),
            );
        }
        match self.progress.step.as_ref() {
            Some(PublicAuthFlowStep::OpenBrowser { authorize_url, .. }) => Some(authorize_url),
            _ => None,
        }
    }
}

impl App {
    pub(crate) fn request_provider_studio_auth_catalog(&self, dialog: &mut ProviderStudioOverlay) {
        let client = self.application.client().clone();
        let tx = self.tx.clone();
        let request_id = Uuid::new_v4();
        dialog.auth_catalog_request = Some(request_id);
        tokio::spawn(async move {
            let (methods, credentials) = tokio::join!(
                client.list_provider_auth_methods(),
                client.list_provider_auth_credentials(),
            );
            let _ = tx
                .send(AppMessage::ProviderStudioAuthCatalogLoaded {
                    request_id,
                    methods: methods.map_err(auth_client_failure),
                    credentials: credentials.map_err(auth_client_failure),
                })
                .await;
        });
    }

    pub(crate) fn handle_provider_studio_auth_catalog_loaded(
        &mut self,
        request_id: Uuid,
        methods: UiResult<ProviderAuthMethodsResponse>,
        credentials: UiResult<ProviderAuthCredentialsResponse>,
    ) {
        let Some((host, mut dialog)) = self.take_provider_studio_dialog() else {
            return;
        };
        if dialog.auth_catalog_request == Some(request_id) {
            dialog.auth_catalog_request = None;
            match methods {
                Ok(response) => dialog.auth_methods = response.methods,
                Err(error) => self.flash_error(error),
            }
            match credentials {
                Ok(response) => dialog.auth_credentials = response.credentials,
                Err(error) => self.flash_error(error),
            }
            self.sync_provider_studio_shape(&mut dialog);
        }
        self.restore_provider_studio_dialog(host, dialog);
    }

    pub(crate) fn open_provider_studio_credentials(&mut self, dialog: &ProviderStudioOverlay) {
        let method_id = &dialog.draft.auth.method;
        let mut items = Vec::new();
        if let Some(method) = provider_studio_auth_method(dialog) {
            items.extend(method.login_flows.iter().map(|flow| {
                choice_item_with_value(
                    &flow.label,
                    format!("flow:{}", flow.id),
                    flow.description.as_deref().unwrap_or_default(),
                )
            }));
        }
        let current = dialog.draft.auth.credential_id.as_ref();
        items.extend(
            dialog
                .auth_credentials
                .iter()
                .filter(|credential| {
                    &credential.method_id == method_id
                        && credential.state == CredentialLifecycleState::Active
                        && current != Some(&credential.credential_id)
                })
                .map(|credential| {
                    choice_item_with_value(
                        credential_label(&credential.summary),
                        format!("credential:{}", credential.credential_id),
                        self.i18n.text("overlay-provider-studio-use-credential"),
                    )
                }),
        );
        if let Some(id) = current {
            let refresh_supported = dialog
                .auth_credentials
                .iter()
                .find(|credential| &credential.credential_id == id)
                .map_or_else(
                    || {
                        provider_studio_auth_method(dialog)
                            .is_some_and(|method| method.supports_refresh)
                    },
                    |credential| credential.refresh_supported,
                );
            if refresh_supported {
                let label = self.i18n.text("overlay-provider-studio-refresh-credential");
                items.push(choice_item_with_value(label, "refresh", ""));
            }
            let label = self
                .i18n
                .text("overlay-provider-studio-disconnect-credential");
            items.push(choice_item_with_value(label, "disconnect", ""));
        }
        self.open_choice_overlay(self.build_choice_overlay(
            self.i18n.text("provider-field-credentials"),
            self.i18n.text("overlay-provider-studio-credential-picker"),
            None,
            items,
            ChoiceOverlayAction::ProviderStudioCredentials,
            false,
            ChoicePresentationStyle::Searchable,
        ));
    }

    pub(crate) fn choose_provider_studio_credential(
        &mut self,
        dialog: &mut ProviderStudioOverlay,
        value: &str,
    ) -> UiResult<()> {
        if let Some(id) = value.strip_prefix("flow:") {
            let descriptor = provider_studio_auth_method(dialog)
                .and_then(|method| method.login_flows.iter().find(|flow| flow.id == id))
                .ok_or_else(|| {
                    UiFailure::message(self.i18n.text("flash-provider-studio-method-missing"))
                })?;
            let flow = ProviderStudioAuthFlow::new(descriptor);
            let needs_form = flow.form_schema().is_some();
            dialog.auth_flow = Some(flow);
            if !needs_form && let Err(error) = self.start_provider_studio_auth_flow(dialog) {
                dialog.auth_flow = None;
                return Err(error);
            }
        } else if let Some(id) = value.strip_prefix("credential:") {
            let credential = dialog
                .auth_credentials
                .iter()
                .find(|credential| {
                    credential.credential_id.as_ref() == id
                        && credential.method_id == dialog.draft.auth.method
                        && credential.state == CredentialLifecycleState::Active
                })
                .ok_or_else(|| {
                    UiFailure::message(self.i18n.text("flash-provider-studio-credential-missing"))
                })?;
            attach_credential(
                &mut dialog.draft,
                credential.credential_id.clone(),
                credential.summary.clone(),
            );
            dialog.mark_dirty();
        } else if let Some(id) = dialog.draft.auth.credential_id.clone() {
            match value {
                "refresh" => self.request_provider_studio_credential_change(dialog, id, false),
                "disconnect" => {
                    let mut lines =
                        vec![self.i18n.text("overlay-provider-studio-disconnect-confirm")];
                    if let Some(credential) = dialog
                        .auth_credentials
                        .iter()
                        .find(|credential| credential.credential_id == id)
                        && !credential.bound_providers.is_empty()
                    {
                        lines.push(self.i18n.text_args(
                            "overlay-provider-studio-credential-bindings",
                            &agena_tui::fl_args!("providers" => credential.bound_providers.join(", ")),
                        ));
                    }
                    self.overlay = Some(Overlay::Confirm(
                        self.build_confirm_overlay(
                            self.i18n
                                .text("overlay-provider-studio-disconnect-credential"),
                            lines,
                            ConfirmAction::ProviderStudioDisconnectCredential { credential_id: id },
                        ),
                    ));
                }
                _ => {}
            }
        }
        Ok(())
    }

    pub(crate) fn request_provider_studio_credential_change(
        &self,
        dialog: &mut ProviderStudioOverlay,
        credential_id: CredentialId,
        disconnect: bool,
    ) {
        let refresh_providers = dialog.draft.source_provider_id.is_some()
            || dialog.auth_credentials.iter().any(|credential| {
                credential.credential_id == credential_id && !credential.bound_providers.is_empty()
            });
        let request_id = Uuid::new_v4();
        dialog.credential_request = Some(request_id);
        let application = self.application.clone();
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let result = if disconnect {
                let result = application
                    .client()
                    .delete_provider_auth_credential(&credential_id)
                    .await;
                if result.is_ok()
                    && refresh_providers
                    && let Err(error) = application.refresh_provider_runtime_snapshot().await
                {
                    tracing::warn!(%error, "provider availability could not be refreshed after credential deletion");
                }
                result.map(|()| None)
            } else {
                application
                    .client()
                    .refresh_provider_auth_credential(&credential_id)
                    .await
                    .map(Some)
            };
            let _ = tx
                .send(AppMessage::ProviderStudioCredentialChanged {
                    request_id,
                    credential_id,
                    result: result.map_err(auth_client_failure),
                })
                .await;
        });
    }

    pub(crate) fn handle_provider_studio_credential_changed(
        &mut self,
        request_id: Uuid,
        credential_id: CredentialId,
        result: UiResult<Option<ProviderAuthCredentialResource>>,
    ) {
        let Some((host, mut dialog)) = self.take_provider_studio_dialog() else {
            return;
        };
        if dialog.credential_request == Some(request_id) {
            dialog.credential_request = None;
            let attached = dialog.draft.auth.credential_id.as_ref() == Some(&credential_id);
            match result {
                Ok(Some(credential)) if credential.credential_id == credential_id => {
                    if attached && credential.method_id == dialog.draft.auth.method {
                        dialog.draft.auth.credential_summary = Some(credential.summary.clone());
                    }
                    update_credential_cache(&mut dialog, credential);
                    self.flash_success(
                        self.i18n.text("flash-provider-studio-credential-refreshed"),
                    );
                }
                Ok(None) => {
                    dialog
                        .auth_credentials
                        .retain(|credential| credential.credential_id != credential_id);
                    if attached {
                        dialog.draft.auth.credential_id = None;
                        dialog.draft.auth.credential_summary = None;
                        dialog.mark_dirty();
                    }
                    if let Some(provider) =
                        self.application
                            .provider_summaries()
                            .into_iter()
                            .find(|provider| {
                                Some(provider.provider_id.as_str())
                                    == dialog.draft.source_provider_id.as_deref()
                            })
                    {
                        dialog.availability = provider.availability;
                    }
                    self.flash_success(
                        self.i18n
                            .text("flash-provider-studio-credential-disconnected"),
                    );
                }
                Ok(Some(_)) => {
                    self.flash_error(self.i18n.text("flash-provider-studio-credential-missing"))
                }
                Err(error) => self.flash_error(error),
            }
        }
        self.restore_provider_studio_dialog(host, dialog);
    }

    fn start_provider_studio_auth_flow(&self, dialog: &mut ProviderStudioOverlay) -> UiResult<()> {
        let method = provider_studio_auth_method(dialog).ok_or_else(|| {
            UiFailure::message(self.i18n.text("flash-provider-studio-method-missing"))
        })?;
        method
            .config_schema
            .validate_value(&settings_object(&dialog.draft.auth.config))
            .map_err(|error| {
                UiFailure::message(self.i18n.text_args(
                    "flash-provider-studio-field-error",
                    &agena_tui::fl_args!(
                        "field" => self.i18n.text("provider-field-auth-config"),
                        "error" => error.to_string(),
                    ),
                ))
            })?;
        let Some(flow) = dialog.auth_flow.as_mut() else {
            return Ok(());
        };
        let id = dialog.draft.provider_id.trim();
        let request = ProviderAuthFlowStartRequest {
            method_id: dialog.draft.auth.method.clone(),
            flow_id: flow.login_id.clone(),
            config: dialog.draft.auth.config.clone(),
            form_values: flow.form_values.clone(),
            redirect_uri: None,
            target_provider_id: (!id.is_empty()).then(|| id.to_owned()),
            staged: true,
        };
        let client = self.application.client().clone();
        self.send_provider_studio_auth_request(flow, async move {
            client.start_provider_auth_flow(&request).await
        });
        Ok(())
    }

    fn continue_provider_studio_auth_flow(
        &self,
        dialog: &mut ProviderStudioOverlay,
        request: ProviderAuthFlowContinueRequest,
    ) {
        let Some(flow) = dialog.auth_flow.as_mut() else {
            return;
        };
        let Some(id) = flow.execution_id.clone() else {
            return;
        };
        let client = self.application.client().clone();
        self.send_provider_studio_auth_request(flow, async move {
            client.continue_provider_auth_flow(&id, &request).await
        });
    }

    fn send_provider_studio_auth_request(
        &self,
        flow: &mut ProviderStudioAuthFlow,
        request: impl Future<Output = Result<ProviderAuthFlowResponse, ClientError>> + Send + 'static,
    ) {
        if flow.pending.is_some() {
            return;
        }
        let request_id = Uuid::new_v4();
        flow.pending = Some(request_id);
        flow.error = None;
        flow.next_poll_at = None;
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let result = request.await.map(Box::new).map_err(auth_client_failure);
            let _ = tx
                .send(AppMessage::ProviderStudioAuthFlowAdvanced { request_id, result })
                .await;
        });
    }

    pub(crate) fn handle_provider_studio_auth_flow_advanced(
        &mut self,
        request_id: Uuid,
        result: UiResult<Box<ProviderAuthFlowResponse>>,
    ) {
        if let Some((host, mut dialog)) = self.take_provider_studio_dialog() {
            if dialog
                .auth_flow
                .as_ref()
                .is_some_and(|flow| flow.pending == Some(request_id))
            {
                self.advance_provider_studio_auth_flow(&mut dialog, result.map(|result| *result));
                self.restore_provider_studio_dialog(host, dialog);
                return;
            }
            self.restore_provider_studio_dialog(host, dialog);
        }
        if let Ok(response) = result
            && flow_step_is_active(&response.step)
        {
            let client = self.application.client().clone();
            tokio::spawn(async move {
                if let Err(error) = client.cancel_provider_auth_flow(&response.flow_id).await {
                    tracing::debug!(%error, "abandoned provider auth flow could not be cancelled");
                }
            });
        }
    }

    pub(crate) fn advance_provider_studio_auth_flow(
        &mut self,
        dialog: &mut ProviderStudioOverlay,
        result: UiResult<ProviderAuthFlowResponse>,
    ) {
        let Some(flow) = dialog.auth_flow.as_mut() else {
            return;
        };
        flow.pending = None;
        let response = match result {
            Ok(response) => response,
            Err(error) if flow.cancelling => {
                dialog.auth_flow = None;
                self.flash_error(error);
                return;
            }
            Err(error) => {
                flow.error = Some(error.to_string());
                return;
            }
        };
        if response.method_id != dialog.draft.auth.method
            || flow
                .execution_id
                .as_ref()
                .is_some_and(|id| id != &response.flow_id)
        {
            flow.cancelling = false;
            flow.error = Some(self.i18n.text("flash-provider-studio-flow-mismatch"));
            return;
        }
        if flow.cancelling {
            flow.cancelling = false;
            if flow_step_is_active(&response.step) {
                flow.execution_id = Some(response.flow_id);
            }
            self.cancel_provider_studio_auth_flow(dialog);
            return;
        }
        match response.step {
            PublicAuthFlowStep::Completed {
                credential_id,
                summary,
            } => {
                if let Some(credential) = response.credential
                    && credential.credential_id == credential_id
                    && credential.method_id == response.method_id
                {
                    update_credential_cache(dialog, credential);
                }
                attach_credential(&mut dialog.draft, credential_id, summary);
                dialog.mark_dirty();
                dialog.auth_flow = None;
                self.flash_success(self.i18n.text("flash-provider-studio-auth-completed"));
            }
            PublicAuthFlowStep::Failed {
                message,
                retryable: true,
            } => {
                flow.error = Some(message);
            }
            step => {
                flow.execution_id = flow_step_is_active(&step).then_some(response.flow_id);
                flow.start_schema = None;
                flow.form_values = match &step {
                    PublicAuthFlowStep::PromptForm { schema, .. } => auth_schema_defaults(schema),
                    _ => AuthValues::new(),
                };
                flow.selection = SelectionCursor::default();
                flow.progress.advance(step);
                let now = Instant::now();
                flow.next_poll_at = flow
                    .progress
                    .poll_interval
                    .and_then(|interval| now.checked_add(interval));
            }
        }
    }

    fn cancel_provider_studio_auth_flow(&self, dialog: &mut ProviderStudioOverlay) {
        let Some(flow) = dialog.auth_flow.as_mut() else {
            return;
        };
        if flow.cancelling {
            return;
        }
        flow.next_poll_at = None;
        if let Some(id) = flow.execution_id.clone() {
            let request_id = Uuid::new_v4();
            flow.pending = Some(request_id);
            flow.cancelling = true;
            let client = self.application.client().clone();
            let tx = self.tx.clone();
            tokio::spawn(async move {
                let result = match client.cancel_provider_auth_flow(&id).await {
                    Err(error)
                        if error.problem().is_some_and(|problem| {
                            problem.category == agena_failure::FailureCategory::NotFound
                        }) =>
                    {
                        Ok(())
                    }
                    result => result.map_err(auth_client_failure),
                };
                let _ = tx
                    .send(AppMessage::ProviderStudioAuthFlowCancelled { request_id, result })
                    .await;
            });
        } else if flow.pending.is_some() {
            // The start response supplies the opaque execution ID.
            flow.cancelling = true;
        } else {
            dialog.auth_flow = None;
        }
    }

    pub(crate) fn handle_provider_studio_auth_flow_cancelled(
        &mut self,
        request_id: Uuid,
        result: UiResult<()>,
    ) {
        let Some((host, mut dialog)) = self.take_provider_studio_dialog() else {
            return;
        };
        if let Some(flow) = dialog.auth_flow.as_mut()
            && flow.pending == Some(request_id)
        {
            match result {
                Ok(()) => dialog.auth_flow = None,
                Err(error) => {
                    flow.pending = None;
                    flow.cancelling = false;
                    flow.error = Some(error.to_string());
                }
            }
        }
        self.restore_provider_studio_dialog(host, dialog);
    }

    pub(crate) fn poll_provider_studio_auth(&self, dialog: &mut ProviderStudioOverlay) {
        self.continue_provider_studio_auth_flow(
            dialog,
            ProviderAuthFlowContinueRequest {
                poll: true,
                ..empty_continuation()
            },
        );
    }

    pub(crate) fn handle_provider_studio_auth_flow_key(
        &mut self,
        key: KeyEvent,
        dialog: &mut ProviderStudioOverlay,
    ) {
        let Some(flow) = dialog.auth_flow.as_mut() else {
            return;
        };
        match (key.code, key.modifiers) {
            (KeyCode::Esc, KeyModifiers::NONE) => self.cancel_provider_studio_auth_flow(dialog),
            _ if flow.pending.is_some() => {}
            (KeyCode::Char('c'), KeyModifiers::NONE) => {
                if let Some(url) = flow.copy_url() {
                    self.request_clipboard_copy(
                        url.to_owned(),
                        self.i18n.text("flash-provider-studio-auth-url-copied"),
                    );
                }
            }
            (KeyCode::Char('s'), KeyModifiers::CONTROL) if flow.form_schema().is_some() => {
                self.submit_provider_studio_auth_form(dialog);
            }
            (KeyCode::Enter, KeyModifiers::NONE) => {
                if let Some(schema) = flow.form_schema() {
                    if let Some(node) = auth_schema_fields(schema)
                        .get(flow.selection.selected)
                        .cloned()
                    {
                        self.open_provider_studio_auth_form_field(dialog, node);
                    } else {
                        self.submit_provider_studio_auth_form(dialog);
                    }
                } else if matches!(
                    flow.progress.step,
                    Some(PublicAuthFlowStep::OpenBrowser { .. })
                ) {
                    dialog.editor = Some(ProviderStudioEditor::new(
                        self.i18n.text("provider-field-callback-url"),
                        self.i18n
                            .text("overlay-provider-studio-auth-callback-input"),
                        self.i18n.text("overlay-provider-studio-edit-footer"),
                        false,
                        Editor::default(),
                        ProviderStudioEditorAction::AuthCallback,
                    ));
                } else if flow.error.is_some() {
                    if flow.progress.poll_interval.is_some() {
                        self.poll_provider_studio_auth(dialog);
                    } else if flow.progress.step.is_none()
                        && let Err(error) = self.start_provider_studio_auth_flow(dialog)
                    {
                        self.flash_error(error);
                    }
                }
            }
            _ => {
                let field_count = flow
                    .form_schema()
                    .map_or(0, |schema| auth_schema_fields(schema).len());
                flow.selection
                    .handle_structural_navigation_key(key, field_count, 10);
            }
        }
    }

    fn open_provider_studio_auth_form_field(
        &mut self,
        dialog: &mut ProviderStudioOverlay,
        node: agena_plugin_contracts::SettingsNode,
    ) {
        let Some(flow) = dialog.auth_flow.as_ref() else {
            return;
        };
        let index = flow.selection.selected;
        let input = auth_setting_input(&flow.form_values, &node);
        let prompt = auth_setting_prompt(&self.i18n, &node);
        let title = self.i18n.text("overlay-provider-studio-edit-title");
        if let Some(items) = auth_setting_choices(&self.i18n, &node) {
            self.open_choice_overlay(self.build_choice_overlay(
                title,
                prompt,
                (!input.is_empty()).then_some(input),
                items,
                ChoiceOverlayAction::ProviderStudioAuthFormField(index),
                !node.required,
                ChoicePresentationStyle::SelectOnly,
            ));
        } else {
            dialog.editor = Some(ProviderStudioEditor::new(
                title,
                prompt,
                self.i18n.text("overlay-provider-studio-edit-footer"),
                false,
                Editor::from_text(input),
                ProviderStudioEditorAction::AuthFormField(index),
            ));
        }
    }

    pub(crate) fn commit_provider_studio_auth_form_field(
        &self,
        dialog: &mut ProviderStudioOverlay,
        index: usize,
        input: &str,
    ) -> UiResult<()> {
        let Some(flow) = dialog.auth_flow.as_mut() else {
            return Ok(());
        };
        let Some(node) = flow
            .form_schema()
            .and_then(|schema| auth_schema_fields(schema).get(index))
            .cloned()
        else {
            return Ok(());
        };
        edit_auth_setting(&self.i18n, &mut flow.form_values, &node, input, false)
    }

    fn submit_provider_studio_auth_form(&mut self, dialog: &mut ProviderStudioOverlay) {
        let Some(flow) = dialog.auth_flow.as_mut() else {
            return;
        };
        let Some(schema) = flow.form_schema() else {
            return;
        };
        if let Err(error) = schema.validate_value(&settings_object(&flow.form_values)) {
            flow.error = Some(self.i18n.text_args(
                "flash-provider-studio-invalid-setting",
                &agena_tui::fl_args!("field" => auth_schema_fields(schema).iter()
                    .find(|node| error.path.as_deref() == Some(node.path.as_str()))
                    .map_or(schema.root.title.as_str(), |node| node.title.as_str())),
            ));
            return;
        }
        if flow.execution_id.is_some() {
            let form_values = flow.form_values.clone();
            self.continue_provider_studio_auth_flow(
                dialog,
                ProviderAuthFlowContinueRequest {
                    form_values,
                    ..empty_continuation()
                },
            );
        } else if let Err(error) = self.start_provider_studio_auth_flow(dialog) {
            self.flash_error(error);
        }
    }

    pub(crate) fn submit_provider_studio_auth_callback(
        &self,
        dialog: &mut ProviderStudioOverlay,
        input: &str,
    ) -> UiResult<()> {
        let Some(PublicAuthFlowStep::OpenBrowser { state, .. }) = dialog
            .auth_flow
            .as_ref()
            .and_then(|flow| flow.progress.step.as_ref())
        else {
            return Ok(());
        };
        let input = input.trim();
        if input.is_empty() {
            return Err(UiFailure::message(
                self.i18n
                    .text("overlay-provider-studio-auth-callback-input"),
            ));
        }
        let request = if url::Url::parse(input).is_ok() {
            ProviderAuthFlowContinueRequest {
                callback_url: Some(input.to_owned()),
                ..empty_continuation()
            }
        } else {
            ProviderAuthFlowContinueRequest {
                code: Some(input.to_owned()),
                state: Some(state.clone()),
                ..empty_continuation()
            }
        };
        self.continue_provider_studio_auth_flow(dialog, request);
        Ok(())
    }
}

fn auth_client_failure(error: ClientError) -> UiFailure {
    UiFailure::from_backend(error.into())
}

fn settings_object(values: &AuthValues) -> JsonValue {
    JsonValue::Object(values.clone().into_iter().collect())
}

fn empty_continuation() -> ProviderAuthFlowContinueRequest {
    ProviderAuthFlowContinueRequest {
        form_values: AuthValues::new(),
        callback_url: None,
        code: None,
        state: None,
        poll: false,
    }
}

fn flow_step_is_active(step: &PublicAuthFlowStep) -> bool {
    !matches!(
        step,
        PublicAuthFlowStep::Completed { .. } | PublicAuthFlowStep::Failed { .. }
    )
}

fn update_credential_cache(
    dialog: &mut ProviderStudioOverlay,
    credential: ProviderAuthCredentialResource,
) {
    dialog
        .auth_credentials
        .retain(|previous| previous.credential_id != credential.credential_id);
    dialog.auth_credentials.push(credential);
}
