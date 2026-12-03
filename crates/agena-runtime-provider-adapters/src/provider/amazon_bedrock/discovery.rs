use agena_domain::{CapabilitySupport, Model, ModelCapabilities, ModelId};
use agena_provider::CapabilityFamily;
use reqwest::{Method, Url};
use serde::{Deserialize, de::DeserializeOwned};
use std::{
    collections::{BTreeMap, HashSet},
    sync::Arc,
};

use crate::provider::utils;

use super::{
    ADAPTER_KIND, AmazonBedrockAdapter, PROVIDER_ID, ProviderError,
    bedrock_adapter::{
        aws_endpoint, bedrock_region, is_aws_bedrock_origin, is_chat_path, parse_runtime_url,
        runtime_base_url,
    },
    bedrock_arn_resource,
    errors::malformed_response,
    foundation_model_id,
};

const MAX_INFERENCE_PROFILE_PAGES: usize = 100;

#[derive(Default)]
pub(super) struct BedrockModelInventory {
    foundations: BTreeMap<String, Arc<FoundationModel>>,
    profiles: BTreeMap<String, Arc<InferenceProfile>>,
}

impl BedrockModelInventory {
    fn new(foundations: Vec<FoundationModel>, profiles: Vec<InferenceProfile>) -> Self {
        Self {
            foundations: by_id_and_arn(foundations, |model| {
                (model.model_id.as_ref(), &model.model_arn)
            }),
            profiles: by_id_and_arn(profiles, |profile| {
                (
                    profile.inference_profile_id.as_ref(),
                    &profile.inference_profile_arn,
                )
            }),
        }
    }

    pub(super) fn capabilities(&self, model: &str) -> Option<ModelCapabilities> {
        if let Some(model) = self.foundations.get(model) {
            return Some(model.capabilities());
        }
        let target = self.profile_target(model)?;
        Some(self.foundations.get(target).map_or_else(
            || bedrock_model_capabilities(target),
            |foundation| foundation.capabilities(),
        ))
    }

    pub(super) fn profile_target(&self, model: &str) -> Option<&str> {
        let mut targets = self.profiles.get(model)?.models.iter().map(|target| {
            let ("foundation-model", id) = bedrock_arn_resource(&target.model_arn)? else {
                return None;
            };
            Some(id)
        });
        let first = targets.next()??;
        // Cross-region profiles list a separate ARN for each region.
        targets.all(|target| target == Some(first)).then_some(first)
    }

    pub(super) fn is_application_profile(&self, model: &str) -> bool {
        self.profiles
            .get(model)
            .is_some_and(|profile| profile.kind == "APPLICATION")
    }

    fn models(&self) -> Vec<Model> {
        let foundations = self.foundations.iter().filter_map(|(id, summary)| {
            if id != summary.model_id.as_ref() {
                return None;
            }
            let mut model = Model::new(PROVIDER_ID, id.clone());
            model.display_name.clone_from(&summary.model_name);
            model.capabilities = summary.capabilities();
            model
                .metadata
                .output_modalities
                .clone_from(&summary.output_modalities);
            Some(model)
        });
        let profiles = self.profiles.iter().filter_map(|(id, summary)| {
            if id != summary.inference_profile_id.as_ref() {
                return None;
            }
            let mut model = Model::new(PROVIDER_ID, id.clone());
            model.display_name = Some(summary.inference_profile_name.clone());
            model.metadata.description.clone_from(&summary.description);
            model.catalog_model_id = self.profile_target(id).map(ModelId::new);
            model.capabilities = self
                .capabilities(id)
                .unwrap_or_else(|| bedrock_model_capabilities(id));
            Some(model)
        });
        foundations.chain(profiles).collect()
    }
}

fn by_id_and_arn<T>(
    entries: Vec<T>,
    keys: impl Fn(&T) -> (&str, &str),
) -> BTreeMap<String, Arc<T>> {
    let mut inventory = BTreeMap::new();
    for entry in entries {
        let entry = Arc::new(entry);
        let (id, arn) = keys(&entry);
        inventory.insert(id.to_owned(), Arc::clone(&entry));
        inventory.insert(arn.to_owned(), entry);
    }
    inventory
}

pub(super) fn bedrock_model_capabilities(model: &str) -> ModelCapabilities {
    agena_provider::default_capability_registry().capabilities_for_family(
        CapabilityFamily::Bedrock,
        foundation_model_id(model).unwrap_or(model),
    )
}

impl AmazonBedrockAdapter {
    pub(super) fn discovered_capabilities(&self, model: &ModelId) -> Option<ModelCapabilities> {
        self.inventory.read().ok()?.capabilities(model.as_ref())
    }

    pub(super) fn target_foundation_model(&self, model: &ModelId) -> Option<String> {
        self.inventory
            .read()
            .ok()
            .and_then(|inventory| inventory.profile_target(model.as_ref()).map(str::to_owned))
            .or_else(|| foundation_model_id(model.as_ref()).map(str::to_owned))
    }

    pub(super) fn discovery_endpoint(
        &self,
        endpoint_override: Option<&str>,
    ) -> Result<(Url, bool), ProviderError> {
        Self::resolve_discovery_endpoint(endpoint_override.unwrap_or(&self.base_url), &self.region)
    }

    pub(crate) fn resolve_discovery_endpoint(
        base_url: &str,
        region: &str,
    ) -> Result<(Url, bool), ProviderError> {
        let region = bedrock_region(region);
        let runtime = parse_runtime_url(&runtime_base_url(base_url, region))?;
        if is_aws_bedrock_origin(&runtime) {
            let control = Url::parse(&aws_endpoint("bedrock", region)).map_err(|error| {
                ProviderError::Config(format!("invalid Amazon Bedrock control plane URL: {error}"))
            })?;
            Ok((control, false))
        } else {
            let gateway = is_chat_path(runtime.path());
            Ok((runtime, gateway))
        }
    }

    pub(super) async fn list_models_signed(
        &self,
        endpoint_override: Option<&str>,
    ) -> Result<Vec<Model>, ProviderError> {
        let (_, gateway) = self.discovery_endpoint(endpoint_override)?;
        if gateway || endpoint_override.is_none() && self.models_url.is_some() {
            let list: OpenAiCompatibleModelList = self
                .get_model_list("list_models.chat", |override_url| {
                    if override_url.is_none()
                        && let Some(models_url) = &self.models_url
                    {
                        return parse_runtime_url(models_url);
                    }
                    let (mut endpoint, gateway) = self.discovery_endpoint(override_url)?;
                    if !gateway {
                        return Err(ProviderError::Config(
                            "Bedrock model discovery endpoint switched protocol".into(),
                        ));
                    }
                    if let Some(path) = endpoint
                        .path()
                        .trim_end_matches('/')
                        .strip_suffix("/chat/completions")
                    {
                        let path = path.to_owned();
                        endpoint.set_path(&path);
                    }
                    utils::append_url_path_segments(&mut endpoint, "models")?;
                    Ok(endpoint)
                })
                .await?;
            return Ok(list.into_models());
        }
        let foundations: FoundationModels = self
            .get_model_list("list_foundation_models", |override_url| {
                self.native_discovery_route(override_url, "foundation-models", None)
            })
            .await?;
        let profiles = self.list_inference_profiles().await?;
        let inventory = BedrockModelInventory::new(foundations.model_summaries, profiles);
        let models = inventory.models();
        *self
            .inventory
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = inventory;
        Ok(models)
    }

    fn native_discovery_route(
        &self,
        endpoint_override: Option<&str>,
        action: &str,
        page: Option<&str>,
    ) -> Result<Url, ProviderError> {
        let (mut endpoint, gateway) = self.discovery_endpoint(endpoint_override)?;
        if gateway {
            return Err(ProviderError::Config(
                "Bedrock model discovery endpoint switched protocol".into(),
            ));
        }
        utils::append_url_path_segments(&mut endpoint, action)?;
        if let Some(token) = page {
            endpoint.query_pairs_mut().append_pair("nextToken", token);
        }
        Ok(endpoint)
    }

    async fn get_model_list<T: DeserializeOwned + Send + 'static>(
        &self,
        operation: &str,
        endpoint: impl FnMut(Option<&str>) -> Result<Url, ProviderError>,
    ) -> Result<T, ProviderError> {
        let response = self
            .send_request(operation, Method::GET, None, Vec::new(), endpoint)
            .await?;
        utils::parse_json_response_logged(PROVIDER_ID, ADAPTER_KIND, operation, response).await
    }

    async fn list_inference_profiles(&self) -> Result<Vec<InferenceProfile>, ProviderError> {
        let mut next = None;
        let mut seen = HashSet::new();
        let mut profiles = Vec::new();
        for _ in 0..MAX_INFERENCE_PROFILE_PAGES {
            let page: InferenceProfiles = self
                .get_model_list("list_inference_profiles", |override_url| {
                    self.native_discovery_route(override_url, "inference-profiles", next.as_deref())
                })
                .await?;
            profiles.extend(page.inference_profile_summaries);
            let Some(token) = page.next_token.filter(|token| !token.is_empty()) else {
                return Ok(profiles);
            };
            if token.len() > 2048 || !seen.insert(token.clone()) {
                return Err(malformed_response(
                    "Amazon Bedrock inference profile pagination returned an invalid or repeated nextToken",
                ));
            }
            next = Some(token);
        }
        Err(malformed_response(
            "Amazon Bedrock inference profile pagination exceeded its page limit",
        ))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FoundationModels {
    model_summaries: Vec<FoundationModel>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FoundationModel {
    model_id: ModelId,
    model_arn: String,
    model_name: Option<String>,
    response_streaming_supported: Option<bool>,
    #[serde(default)]
    input_modalities: Vec<String>,
    #[serde(default)]
    output_modalities: Vec<String>,
}

impl FoundationModel {
    fn capabilities(&self) -> ModelCapabilities {
        let mut capabilities = bedrock_model_capabilities(self.model_id.as_ref());
        if let Some(streaming) = self.response_streaming_supported {
            capabilities.streaming = if streaming {
                CapabilitySupport::Supported
            } else {
                CapabilitySupport::Unsupported
            };
        }
        for modality in &self.input_modalities {
            let support = match modality.as_str() {
                "TEXT" => &mut capabilities.text_input,
                "IMAGE" => &mut capabilities.image_input,
                "VIDEO" => &mut capabilities.video_input,
                "DOCUMENT" => &mut capabilities.document_input,
                "AUDIO" | "SPEECH" => &mut capabilities.audio_input,
                _ => continue,
            };
            *support = CapabilitySupport::Supported;
        }
        capabilities
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct InferenceProfiles {
    inference_profile_summaries: Vec<InferenceProfile>,
    next_token: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct InferenceProfile {
    inference_profile_id: ModelId,
    inference_profile_arn: String,
    inference_profile_name: String,
    description: Option<String>,
    models: Vec<InferenceProfileTarget>,
    #[serde(rename = "type")]
    kind: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct InferenceProfileTarget {
    model_arn: String,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum OpenAiCompatibleModelList {
    Object { data: Vec<OpenAiCompatibleModel> },
    Array(Vec<OpenAiCompatibleModel>),
}

impl OpenAiCompatibleModelList {
    fn into_models(self) -> Vec<Model> {
        let models = match self {
            Self::Object { data } | Self::Array(data) => data,
        };
        models
            .into_iter()
            .map(|entry| {
                let mut model = Model::new(PROVIDER_ID, entry.id);
                model.display_name = entry.display_name.or(entry.name);
                model.capabilities = bedrock_model_capabilities(model.id.as_ref());
                model
            })
            .collect()
    }
}

#[derive(Deserialize)]
struct OpenAiCompatibleModel {
    id: ModelId,
    display_name: Option<String>,
    name: Option<String>,
}
