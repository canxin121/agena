//! Provider adapter contract: client construction, auth, completion, and streaming.

pub mod auth;
pub mod credential;

mod catalog_decoration;
mod cataloged_models;
pub mod chat_wire;
pub mod core;
pub mod media_input;
mod multi_adapter;
pub(crate) mod registry;
mod tool_mode;
pub mod utils;
pub mod wire_message;

pub use crate::provider_sse as sse;
pub use agena_provider::CompletionResponse;
pub use agena_provider::{
    self as copilot_models, self as prompt_cache, self as protocol_ids, self as tool_stream,
};
pub use utils::{ProviderRequestHeaderHook, with_request_cancellation, with_request_header_hook};

pub use agena_domain::{Model, ModelId, ModelSpeedMode, ModelThinkingMode};
pub use catalog_decoration::catalog_decoration_source;
pub use cataloged_models::CatalogedModelsProvider;
pub use core::ModelRuntime;
pub use credential::{
    ManagedCredential, ResolvedAuthMaterial, parse_sap_ai_core_service_key, should_retry_credential,
};
pub use multi_adapter::MultiAdapterProvider;
pub use multi_adapter::ProviderModelRoute;
pub use registry::{ProviderRegistry, record_stream_activity};
pub use wire_message::project_classifier_input_run_text;
