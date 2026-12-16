use std::sync::Arc;

use agena_provider::{CompletionRequest, CompletionResponse};
use agena_provider_bedrock_streaming::decode_bedrock_converse_event_stream;
use agena_runtime_provider::provider::core::CompletionEventStream;
use futures_util::{StreamExt, stream};

use crate::provider::{ModelRuntime, utils};

use super::{
    ADAPTER_KIND, AmazonBedrockAdapter, EVENTSTREAM_CONTENT_TYPE, JSON_CONTENT_TYPE, PROVIDER_ID,
    ProviderError,
    bedrock_adapter::open_event_stream,
    errors::{aws_stream_error, requires_nonstreaming},
};

mod request;
mod response;
#[cfg(test)]
pub(super) use request::build_json_for_test as build_converse_request_for_test;
pub(crate) use request::claude_converse_supports_cache;
pub(super) use request::validate_media;
use response::{
    ConverseReasoning, ConverseResponse, ConverseStream, completion_events, reasoning_from_history,
};

impl AmazonBedrockAdapter {
    async fn send_converse(
        &self,
        operation: &str,
        request: Arc<CompletionRequest>,
        stream: bool,
    ) -> Result<reqwest::Response, ProviderError> {
        let action = if stream {
            "converse-stream"
        } else {
            "converse"
        };

        let model = request.model.clone();
        let target_model = self.target_foundation_model(&request.model);
        let (body, headers) = utils::prepare_request_with(move || {
            let mut patch = request.request_override.body_patch.clone();
            let body = request::build(
                &request,
                target_model.as_deref().unwrap_or_default(),
                &mut patch,
                stream,
            )?;
            let body = utils::prepare_request_body_sync(&body, &patch)?;
            let accept = if stream {
                EVENTSTREAM_CONTENT_TYPE
            } else {
                JSON_CONTENT_TYPE
            };
            let mut headers = vec![
                ("content-type".to_owned(), JSON_CONTENT_TYPE.to_owned()),
                ("accept".to_owned(), accept.to_owned()),
            ];
            headers.extend(request.request_override.headers.clone());
            Ok((body, headers))
        })
        .await?;
        self.send_request(
            operation,
            reqwest::Method::POST,
            Some(&body),
            headers,
            |endpoint_override| self.model_endpoint(&model, action, endpoint_override),
        )
        .await
    }

    pub(super) async fn complete_converse(
        &self,
        request: CompletionRequest,
    ) -> Result<CompletionResponse, ProviderError> {
        self.receive_converse(Arc::new(request)).await
    }

    async fn receive_converse(
        &self,
        request: Arc<CompletionRequest>,
    ) -> Result<CompletionResponse, ProviderError> {
        const OPERATION: &str = "complete.converse";
        let model = request.model.clone();
        let response = self.send_converse(OPERATION, request, false).await?;
        let payload: ConverseResponse =
            utils::parse_json_response_logged(PROVIDER_ID, ADAPTER_KIND, OPERATION, response)
                .await?;
        payload.into_completion(model)
    }

    pub(super) async fn complete_stream_converse(
        &self,
        request: CompletionRequest,
    ) -> Result<CompletionEventStream, ProviderError> {
        const OPERATION: &str = "complete_stream.converse";
        let request = Arc::new(request);
        let model = request.model.clone();
        if self.model_capabilities(&model).streaming.is_unsupported() {
            let response = self.receive_converse(request).await?;
            return Ok(Box::pin(stream::iter(completion_events(response).map(Ok))));
        }
        let response = match self
            .send_converse(OPERATION, Arc::clone(&request), true)
            .await
        {
            Err(error) if requires_nonstreaming(&error) => {
                let response = self.receive_converse(request).await?;
                return Ok(Box::pin(stream::iter(completion_events(response).map(Ok))));
            }
            result => result?,
        };
        open_event_stream(OPERATION, &response)?;
        let static_credentials = self.static_aws_credentials;
        let mut receiver = decode_bedrock_converse_event_stream(response);
        let adapter = self.clone();
        let stream = async_stream::try_stream! {
            let mut fallback_request = Some(request);
            let mut reducer = ConverseStream::new(model);
            while let Some(item) = receiver.next().await {
                if item.is_ok() {
                    agena_runtime_provider::record_stream_activity();
                }
                let result = item.map_err(|error| aws_stream_error(error, static_credentials))
                    .and_then(|event| reducer.apply(event, static_credentials));
                match result {
                    Ok(Some(event)) => {
                        fallback_request = None;
                        yield event;
                    }
                    Err(error) if requires_nonstreaming(&error) && fallback_request.is_some() => {
                        let request = fallback_request.take().expect("fallback request is still available");
                        drop(receiver);
                        let response = adapter.receive_converse(request).await?;
                        for event in completion_events(response) {
                            yield event;
                        }
                        return;
                    }
                    other => { other?; }
                }
                // messageStop contains the stop reason. Usage and trace arrive in metadata.
                if reducer.has_metadata() {
                    break;
                }
            }
            yield reducer.finish()?;
        };
        Ok(Box::pin(stream))
    }
}
