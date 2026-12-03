use super::*;
use crate::driver::{CAPTURE_SLOTS, capture_dimensions, valid_pixels};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use image::{ImageDecoder, codecs::png::PngDecoder};
use serde_json::{Value, json};

const MAX_ENCODED_BYTES: usize = 16 * 1024 * 1024;

impl BrowserPlugin {
    pub(super) async fn capture_browser_screenshot(
        &self,
        context: &ToolInvokeContext<'_>,
        input: &BrowserScreenshotInput,
    ) -> SdkResult<ToolInvokeOutput> {
        let deadline = Deadline::new(Duration::from_secs(30));
        let access = self
            .browser_access_until(context, &input.session_id, false, &deadline)
            .await?;
        let page = &access.page;
        let path = match input.path.as_deref() {
            Some(path) if Path::new(path).is_absolute() => PathBuf::from(path),
            Some(_) if context.is_global() => {
                return Err(PluginError::invalid_params(
                    "Global sessions require an absolute screenshot path",
                ));
            }
            Some(path) => self.workspace_root()?.join(path),
            None => browser_artifacts_root(
                context,
                if context.is_global() {
                    Path::new("")
                } else {
                    self.workspace_root()?
                },
            )
            .join("browser")
            .join(format!("{}.png", uuid::Uuid::new_v4())),
        };
        let (documents, slot, capture_guard, params) = deadline
            .run(async {
                if input.path.is_some() {
                    self.state()?
                        .host
                        .require_path_permission(host_api::PathPermissionQuery::write(
                            path.to_string_lossy(),
                        ))
                        .await?;
                }
                let documents = page.driver.documents().await?;
                if page.shared() || page.preview.is_some() {
                    for document in &documents {
                        self.require_document_access(page, document).await?;
                    }
                }
                let slot = CAPTURE_SLOTS
                    .acquire()
                    .await
                    .map_err(|error| PluginError::internal_error(&error))?;
                let capture_guard = page.driver.lock_capture().await?;
                if page.driver.documents().await? != documents {
                    return Err(sessions::document_changed());
                }
                let metrics = page
                    .driver
                    .command("Page.getLayoutMetrics", json!({}))
                    .await?;
                let (width, height) = capture_dimensions(&metrics, input.full_page)?;
                let mut params = json!({"format":"png","captureBeyondViewport":input.full_page});
                if input.full_page {
                    params["clip"] = json!({"x":0,"y":0,"width":width,"height":height,"scale":1});
                }
                Ok::<_, PluginError>((documents, slot, capture_guard, params))
            })
            .await
            .map_err(|_| sessions::action_timeout())??;
        let remaining = deadline.remaining();
        let callback = host_api::current_host_callback_context().unwrap_or_default();
        // When a caller goes away, Chrome may still be restoring the viewport.
        // Keep both admissions until the outstanding capture command settles.
        let (access, encoded, slot) = tokio::spawn(
            host_api::run_in_isolated_host_callback_context(callback, async move {
                let _capture = capture_guard;
                let mut result = access
                    .page
                    .driver
                    .command_with_timeout("Page.captureScreenshot", params, remaining)
                    .await?;
                let Value::String(encoded) = result["data"].take() else {
                    return Err(PluginError::internal("Chrome returned no screenshot data"));
                };
                if encoded.len() > MAX_ENCODED_BYTES {
                    return Err(PluginError::invalid_params(
                        "Encoded screenshot exceeds the capture size limit",
                    ));
                }
                Ok::<_, PluginError>((access, encoded, slot))
            }),
        )
        .await
        .map_err(|error| PluginError::internal_error(&error))??;
        let (bytes, slot, dimensions) = tokio::task::spawn_blocking(move || {
            let bytes = STANDARD
                .decode(encoded)
                .map_err(|error| PluginError::internal_error(&error))?;
            let dimensions = PngDecoder::new(std::io::Cursor::new(&bytes))
                .map_err(|error| PluginError::internal_error(&error))?
                .dimensions();
            if !valid_pixels(f64::from(dimensions.0), f64::from(dimensions.1)) {
                return Err(PluginError::invalid_params(
                    "Captured screenshot exceeds the pixel budget",
                ));
            }
            Ok::<_, PluginError>((bytes, slot, dimensions))
        })
        .await
        .map_err(|error| PluginError::internal_error(&error))??;
        deadline
            .run(async {
                if access.page.driver.documents().await? != documents {
                    return Err(sessions::document_changed());
                }
                access.page.verify_preview_lease().await
            })
            .await
            .map_err(|_| sessions::action_timeout())??;
        let size_bytes = bytes.len() as u64;
        agena_plugin_support::artifact_file::persist_replace_or_create(
            path.clone(),
            bytes,
            "browser screenshot",
        )
        .await?;
        drop(slot);
        let attachment = AttachmentItem {
            kind: AttachmentKind::Image,
            mime: "image/png".into(),
            source: AttachmentSource::LocalPath {
                path: path.to_string_lossy().into_owned(),
            },
            filename: path
                .file_name()
                .and_then(|value| value.to_str())
                .map(str::to_owned),
            title: Some("Browser screenshot".into()),
            size_bytes: Some(size_bytes),
            sha256: None,
            width: Some(dimensions.0),
            height: Some(dimensions.1),
            duration_ms: None,
            page_count: None,
        };
        Ok(ToolInvokeOutput::from_parts(
            "Browser screenshot",
            format!("PNG image · {size_bytes} bytes"),
            format!(
                "Captured browser screenshot ({} × {} pixels).",
                dimensions.0, dimensions.1
            ),
            Some(json!({"session_id": input.session_id, "path": path, "size_bytes": size_bytes})),
            BTreeMap::from([("agena.effect".into(), "file_changes".into())]),
            vec![attachment],
        ))
    }
}
