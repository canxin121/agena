use agena_provider::{AuthMethodDescriptor, CredentialSummary};

use crate::{I18n, ProviderStudioOverlay, join_inline_segments};

pub(crate) fn provider_studio_auth_method(
    dialog: &ProviderStudioOverlay,
) -> Option<&AuthMethodDescriptor> {
    dialog
        .auth_methods
        .iter()
        .find(|method| method.id == dialog.draft.auth.method)
}

pub(crate) fn auth_method_label(method: &AuthMethodDescriptor) -> String {
    match &method.owner_plugin {
        Some(owner) => format!("{} [{owner}]", method.display_name),
        None => method.display_name.clone(),
    }
}

pub(crate) fn credential_label(summary: &CredentialSummary) -> String {
    join_inline_segments(
        std::iter::once(summary.kind_label.clone())
            .chain(
                summary
                    .account_label
                    .as_ref()
                    .or(summary.account_id.as_ref())
                    .cloned(),
            )
            .chain(summary.enterprise_host.clone()),
    )
}

pub(crate) fn provider_studio_credential_display(
    i18n: &I18n,
    dialog: &ProviderStudioOverlay,
) -> String {
    let draft_auth = &dialog.draft.auth;
    if let Some(id) = &draft_auth.credential_id {
        return dialog
            .auth_credentials
            .iter()
            .find(|credential| &credential.credential_id == id)
            .map(|credential| credential_label(&credential.summary))
            .or_else(|| draft_auth.credential_summary.as_ref().map(credential_label))
            .unwrap_or_else(|| id.to_string());
    }
    i18n.text(
        if provider_studio_auth_method(dialog).is_some_and(|method| method.requires_credential) {
            "overlay-provider-studio-credential-required"
        } else {
            "value-unset"
        },
    )
}
