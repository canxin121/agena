use super::transfer::{MAX_UPLOAD, UploadInput, UploadSource, reserve};
use super::{ResourceInput, Result, Service, invalid, multipart, official_service};
use agena_plugin_sdk::PluginError;
use serde_json::{Value, json};

pub(crate) struct PreparedUploadRequest {
    pub(crate) client: official_service::AuthorizedProviderHttpClient,
    pub(crate) request: reqwest::Request,
}

/// Start a Gemini Files or File Search upload and authorize the final hop.
/// The resumable session URL stays private and credentials/file bytes are
/// sent only to the configured origin.
pub(crate) async fn prepare_resumable(
    service: &Service<'_>,
    start: url::Url,
    source: UploadSource,
    mime: &str,
    metadata: &impl serde::Serialize,
) -> Result<PreparedUploadRequest> {
    let origin = url::Url::parse(&service.connection.base_url)
        .map_err(|_| invalid("invalid provider URL"))?
        .origin();
    if start.origin() != origin {
        return Err(invalid("invalid resumable upload start origin"));
    }
    let headers = service.headers(&[])?;
    let client = service.client(start.as_str()).await?;
    let request = client
        .post(start)
        .headers(headers.clone())
        .header("X-Goog-Upload-Protocol", "resumable")
        .header("X-Goog-Upload-Command", "start")
        .header("X-Goog-Upload-Header-Content-Length", source.size)
        .header("X-Goog-Upload-Header-Content-Type", mime)
        .json(metadata)
        .build()
        .map_err(|error| PluginError::invalid_params_error(&error))?;
    let begin = client.execute(request).await.map_err(|error| {
        official_service::provider_transport_error(
            service.provider,
            "resumable upload start",
            &error,
            Some(&service.connection),
        )
        .with_remote_effect_unknown()
    })?;
    if !begin.status().is_success() {
        let (status, request_id, value) = official_service::read_json_response_bounded(
            begin,
            service.provider,
            "resumable upload start",
            &service.connection.headers,
        )
        .await
        .map_err(PluginError::with_remote_effect_unknown)?;
        return Err(official_service::provider_http_error(
            service.provider,
            "resumable upload start",
            status,
            request_id.as_deref(),
            &value,
            &service.connection.headers,
        )
        .with_remote_effect_unknown());
    }
    let target = begin
        .headers()
        .get("x-goog-upload-url")
        .and_then(|value| value.to_str().ok())
        .ok_or_else(|| invalid("provider did not return a resumable upload URL"))?;
    let target = url::Url::parse(target).map_err(|_| invalid("invalid resumable upload URL"))?;
    if target.origin() != origin
        || !target.username().is_empty()
        || target.password().is_some()
        || target.fragment().is_some()
    {
        return Err(invalid(
            "resumable upload changed the approved provider origin; file bytes were not sent",
        ));
    }
    let client = service.client(target.as_str()).await?;
    let request = client
        .post(target)
        .headers(headers)
        .header("X-Goog-Upload-Offset", "0")
        .header("X-Goog-Upload-Command", "upload, finalize")
        .header("content-type", mime)
        .header("content-length", source.size)
        .body(source.body())
        .build()
        .map_err(|error| PluginError::invalid_params_error(&error))?;
    Ok(PreparedUploadRequest { client, request })
}

pub(super) async fn file_search(
    service: &Service<'_>,
    input: &ResourceInput,
    metadata_url: &url::Url,
) -> Result<Value> {
    let path = input
        .path
        .as_deref()
        .ok_or_else(|| invalid("knowledge.upload requires one path"))?;
    if !input.paths.is_empty() {
        return Err(invalid("knowledge.upload accepts one file per call"));
    }
    let mut start = metadata_url.clone();
    let base = url::Url::parse(&service.connection.base_url)
        .map_err(|_| invalid("invalid provider URL"))?;
    let prefix = base
        .path()
        .trim_end_matches('/')
        .strip_suffix("/v1beta")
        .ok_or_else(|| invalid("File Search upload requires a v1beta connection"))?;
    let resource = metadata_url
        .path()
        .strip_prefix(base.path().trim_end_matches('/'))
        .ok_or_else(|| invalid("invalid File Search upload path"))?;
    start.set_path(&format!("{prefix}/upload/v1beta{resource}"));
    let source =
        UploadInput::authorize(service, path, input.expected_sha256.as_deref(), MAX_UPLOAD).await?;
    let budget = reserve(source.size()).await?;
    let source = source.snapshot(budget).await?;
    let filename = std::path::Path::new(path)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("input");
    let mime = input
        .parameters
        .get("mimeType")
        .and_then(Value::as_str)
        .unwrap_or(multipart::file_mime(filename));
    let mut metadata = input.parameters.clone();
    metadata
        .entry("displayName".into())
        .or_insert_with(|| json!(filename));
    let prepared = prepare_resumable(service, start, source, mime, &metadata).await?;
    let response = service
        .response(&prepared.client, prepared.request, "File Search upload")
        .await?;
    Ok(json!({"request_id":response.request_id,"response":response.value}))
}
