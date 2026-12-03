//! Provider Studio and authentication operation dispatch.

use agena_api::management::{AuthCommand, AuthQuery, ProviderCommand, ProviderQuery};
use serde_json::Value;

use super::wire;
use crate::{Application, ApplicationError};

impl Application {
    pub(super) async fn query_provider_management(
        &self,
        query: ProviderQuery,
    ) -> Result<Value, ApplicationError> {
        match query {
            ProviderQuery::ConfiguredAdapterModels { provider_id } => {
                wire(self.list_configured_provider_adapter_models(&provider_id))
            }
            ProviderQuery::AwsProfiles => wire(self.list_aws_profile_names().await?),
            ProviderQuery::Draft { provider_id } => wire(
                self.run_blocking(move |app| app.get_provider_studio_draft(provider_id.as_deref()))
                    .await??,
            ),
            ProviderQuery::DraftModels(request) => {
                wire(self.list_provider_studio_draft_models(request).await?)
            }
            ProviderQuery::ModelDraft(request) => {
                wire(self.get_provider_studio_model_draft(request).await?)
            }
            ProviderQuery::CatalogTemplate(request) => {
                wire(self.apply_provider_studio_catalog_template(request)?)
            }
        }
    }

    pub(super) async fn command_provider_management(
        &self,
        command: ProviderCommand,
    ) -> Result<Value, ApplicationError> {
        let result = match command {
            ProviderCommand::SaveDraft(request) => self.save_provider_studio_draft(request).await,
            ProviderCommand::SaveAdapter(request) => {
                self.save_provider_studio_adapter(request).await
            }
            ProviderCommand::SaveModel(request) => self.save_provider_studio_model(request).await,
            ProviderCommand::DeleteProvider(request) => {
                self.delete_provider_studio_provider(request).await
            }
            ProviderCommand::DeleteAdapter(request) => {
                self.delete_provider_studio_adapter(request).await
            }
            ProviderCommand::DeleteModel(request) => {
                self.delete_provider_studio_model(request).await
            }
        }?;
        wire(result)
    }

    pub(super) async fn query_auth_management(
        &self,
        query: AuthQuery,
    ) -> Result<Value, ApplicationError> {
        match query {
            AuthQuery::Methods => wire(self.list_provider_auth_methods()),
            AuthQuery::ListCredentials => wire(self.list_provider_auth_credentials().await?),
            AuthQuery::GetCredential { credential_id } => {
                wire(self.get_provider_auth_credential(&credential_id).await?)
            }
        }
    }

    pub(super) async fn command_auth_management(
        &self,
        command: AuthCommand,
    ) -> Result<Value, ApplicationError> {
        match command {
            AuthCommand::DeleteCredential { credential_id } => {
                wire(self.delete_provider_auth_credential(&credential_id).await?)
            }
            AuthCommand::RefreshCredential { credential_id } => wire(
                self.refresh_provider_auth_credential(&credential_id)
                    .await?,
            ),
            AuthCommand::StartFlow(request) => wire(self.start_provider_auth_flow(request).await?),
            AuthCommand::ContinueFlow { flow_id, request } => {
                wire(self.continue_provider_auth_flow(&flow_id, request).await?)
            }
            AuthCommand::CancelFlow { flow_id } => {
                wire(self.cancel_provider_auth_flow(&flow_id).await?)
            }
        }
    }
}
