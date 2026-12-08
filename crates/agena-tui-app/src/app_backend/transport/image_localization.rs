//! Image reference resolution, localization planning, and session-scoped caching.

use std::{collections::HashMap, path::Path, sync::Arc};

use agena_api::{part::PartResource, resource::SessionExecutionResource};
use anyhow::{Context, Result};
use base64::Engine as _;

use super::TuiBackend;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct ImageReference {
    path: String,
    mime: String,
    sha256: String,
    size_bytes: Option<u64>,
}

#[derive(Clone)]
pub(super) struct CachedImage {
    data_url: Arc<str>,
    size_bytes: u64,
}

const MAX_LOCALIZED_IMAGE_BYTES: usize = 64 * 1024 * 1024;

fn server_image_reference(
    value: &str,
    mime: Option<&str>,
    hash: &str,
    size_bytes: Option<u64>,
) -> Option<ImageReference> {
    let path = value.strip_prefix("file://").unwrap_or(value);
    if path.is_empty()
        || path.starts_with("data:")
        || path.starts_with("http:")
        || path.starts_with("https:")
        || path.starts_with("blob:")
    {
        return None;
    }
    Some(ImageReference {
        path: path.to_owned(),
        mime: mime
            .filter(|m| m.starts_with("image/"))
            .map(str::to_owned)
            .unwrap_or_else(|| image_mime_from_path(path)),
        sha256: hash.to_owned(),
        size_bytes,
    })
}

fn artifact_image_reference(artifact: &agena_domain::ArtifactRef) -> Option<ImageReference> {
    if !artifact.mime.starts_with("image/") {
        return None;
    }
    server_image_reference(
        &artifact.uri,
        Some(&artifact.mime),
        artifact.sha256.as_deref().unwrap_or_default(),
        artifact.size_bytes,
    )
}

enum ImageRewrite {
    AttachmentSource,
    ResourceReference(agena_domain::ResourceReference),
    ArtifactUri,
}

struct PlannedImageLocalization {
    reference: ImageReference,
    object_pointer: String,
    rewrite: ImageRewrite,
}

/// Current contracts identify media explicitly. Payload JSON, command input,
/// diagnostics, Json view blocks and arbitrary nested objects are not media.
#[derive(Default)]
struct ImageLocalizationPlan {
    images: Vec<PlannedImageLocalization>,
}

impl ImageLocalizationPlan {
    fn for_part_content(part: &PartResource) -> Self {
        let mut plan = Self::default();
        match part.kind.as_str() {
            "tool_call" => {
                if let Some(output) = part.content.get("output") {
                    plan.collect_output(output, "/output");
                }
            }
            "text" if part.role == "user" => {
                if let Some(document) = part.content.get("document")
                    && let Ok(document) =
                        serde_json::from_value::<agena_domain::ComposerDocument>(document.clone())
                {
                    plan.collect_composer_document(&document);
                }
            }
            _ => {}
        }
        plan
    }

    fn for_output(output: &serde_json::Value) -> Self {
        let mut plan = Self::default();
        plan.collect_output(output, "");
        plan
    }

    fn collect_output(&mut self, output: &serde_json::Value, pointer: &str) {
        use agena_domain::{AttachmentItem, AttachmentKind, AttachmentSource};
        let Some(attachments) = output
            .get("attachments")
            .and_then(serde_json::Value::as_array)
        else {
            return;
        };
        for (index, value) in attachments.iter().enumerate() {
            let Ok(item) = serde_json::from_value::<AttachmentItem>(value.clone()) else {
                continue;
            };
            if item.kind != AttachmentKind::Image {
                continue;
            }
            let source = match &item.source {
                AttachmentSource::LocalPath { path } => path,
                AttachmentSource::Url { url } => url,
                // Provider upload IDs belong to a model route. Only Agena's
                // own immutable IDs are resolvable through session media.
                AttachmentSource::FileId { file_id } if file_id.starts_with("agena:media:") => {
                    file_id
                }
                _ => continue,
            };
            if let Some(reference) = server_image_reference(
                source,
                Some(&item.mime),
                item.sha256.as_deref().unwrap_or_default(),
                item.size_bytes,
            ) {
                self.images.push(PlannedImageLocalization {
                    reference,
                    object_pointer: format!("{pointer}/attachments/{index}"),
                    rewrite: ImageRewrite::AttachmentSource,
                });
            }
        }
    }

    fn collect_composer_document(&mut self, document: &agena_domain::ComposerDocument) {
        use agena_domain::{ActivityPayload, ComposerNode, ResourceKind, ResourceReference};
        for (index, node) in document.0.iter().enumerate() {
            let ComposerNode::Activity { activity } = node else {
                continue;
            };
            let ActivityPayload::Resource(resource) = &activity.payload else {
                continue;
            };
            if resource.kind != ResourceKind::Image {
                continue;
            }
            let (source, hash) = match &resource.reference {
                ResourceReference::Artifact { uri, sha256 } => (uri, sha256.as_str()),
                ResourceReference::WorkspacePath { path } => (path, ""),
                ResourceReference::Url { url } => (url, ""),
                ResourceReference::ProviderFile { .. } => continue,
            };
            if let Some(reference) = server_image_reference(
                source,
                resource.media_type.as_deref(),
                hash,
                resource.size_bytes,
            ) {
                self.images.push(PlannedImageLocalization {
                    reference,
                    object_pointer: format!("/document/{index}/activity/payload"),
                    rewrite: ImageRewrite::ResourceReference(resource.reference.clone()),
                });
            }
        }
    }

    fn for_presentation(value: &serde_json::Value) -> Self {
        let mut plan = Self::default();
        let Ok(document) = serde_json::from_value::<agena_domain::PartDocument>(value.clone())
        else {
            return plan;
        };
        for (index, block) in document.blocks.iter().enumerate() {
            if let agena_domain::ViewBlock::Media { artifact, .. } = block
                && let Some(reference) = artifact_image_reference(artifact)
            {
                plan.images.push(PlannedImageLocalization {
                    reference,
                    object_pointer: format!("/blocks/{index}/artifact"),
                    rewrite: ImageRewrite::ArtifactUri,
                });
            }
        }
        plan
    }

    fn references(&self) -> impl Iterator<Item = &ImageReference> {
        self.images.iter().map(|image| &image.reference)
    }

    fn apply(
        self,
        value: &mut serde_json::Value,
        images: &HashMap<ImageReference, Arc<str>>,
        remaining: &mut usize,
    ) {
        for image in self.images {
            let Some(url) = images
                .get(&image.reference)
                .filter(|url| url.len() <= *remaining)
            else {
                continue;
            };
            let Some(object) = value
                .pointer_mut(&image.object_pointer)
                .and_then(serde_json::Value::as_object_mut)
            else {
                continue;
            };
            match image.rewrite {
                ImageRewrite::AttachmentSource => {
                    let Some(original) = object.get_mut("source") else {
                        continue;
                    };
                    let original = std::mem::replace(
                        original,
                        serde_json::json!({"source":"data_url","url":url.as_ref()}),
                    );
                    object.insert(
                        agena_tui_transcript::parts::LOCALIZED_ATTACHMENT_SOURCE_FIELD.into(),
                        original,
                    );
                }
                ImageRewrite::ResourceReference(reference) => {
                    let reference = match reference {
                        agena_domain::ResourceReference::Artifact { sha256, .. } => {
                            agena_domain::ResourceReference::Artifact {
                                sha256,
                                uri: url.to_string(),
                            }
                        }
                        _ => agena_domain::ResourceReference::Url {
                            url: url.to_string(),
                        },
                    };
                    object.insert(
                        "reference".into(),
                        serde_json::to_value(reference)
                            .expect("resource reference is serializable"),
                    );
                }
                ImageRewrite::ArtifactUri => {
                    object.insert("uri".into(), serde_json::json!(url.as_ref()));
                }
            }
            *remaining -= url.len();
        }
    }
}

pub(super) fn strip_server_localization_metadata(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Array(values) => {
            for value in values {
                strip_server_localization_metadata(value);
            }
        }
        serde_json::Value::Object(object) => {
            object.remove(agena_tui_transcript::parts::LOCALIZED_ATTACHMENT_SOURCE_FIELD);
            for value in object.values_mut() {
                strip_server_localization_metadata(value);
            }
        }
        _ => {}
    }
}

fn cache_localized_image(
    cache: &mut HashMap<(i64, String, String), CachedImage>,
    key: (i64, String, String),
    value: CachedImage,
) {
    // Mutable file paths without a content revision must be re-read. Never
    // reuse a session's authorization result for a different conversation.
    if key.2.is_empty() || value.data_url.len() > MAX_LOCALIZED_IMAGE_BYTES {
        return;
    }
    let used: usize = cache.values().map(|v| v.data_url.len()).sum();
    if used.saturating_add(value.data_url.len()) > MAX_LOCALIZED_IMAGE_BYTES {
        cache.clear();
    }
    cache.insert(key, value);
}

fn image_mime_from_path(path: &str) -> String {
    match Path::new(path)
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("svg") => "image/svg+xml",
        Some("bmp") => "image/bmp",
        Some("ico") => "image/x-icon",
        _ => "image/png",
    }
    .to_owned()
}

impl TuiBackend {
    async fn download_server_image(
        &self,
        session_id: i64,
        path: &str,
    ) -> Result<(String, Vec<u8>)> {
        // The session endpoint resolves workspace-relative files, managed
        // uploads, generated images, and immutable media under the owning
        // session's authorization. Never resolve history against the active
        // workspace or fall back to an unrelated same-named file.
        self.inner
            .client
            .download_session_media_file(session_id, path)
            .await
            .context("failed to download server-managed session media")
    }

    pub(super) async fn localize_workspace_images(&self, execution: &mut SessionExecutionResource) {
        self.localize_workspace_image_parts(execution.session.id, &mut execution.parts)
            .await;
    }

    pub(super) async fn localize_workspace_image_parts(
        &self,
        session_id: i64,
        parts: &mut [PartResource],
    ) {
        let mut references = Vec::new();
        let mut plans = Vec::with_capacity(parts.len());
        for part in parts.iter_mut() {
            strip_server_localization_metadata(&mut part.content);
            let content_plan = ImageLocalizationPlan::for_part_content(part);
            references.extend(content_plan.references().cloned());
            let mut media = Vec::new();
            if let Some(presentation) = &part.presentation {
                for (index, block) in presentation.blocks.iter().enumerate() {
                    if let agena_domain::ViewBlock::Media { artifact, .. } = block
                        && let Some(reference) = artifact_image_reference(artifact)
                    {
                        references.push(reference.clone());
                        media.push((index, reference));
                    }
                }
            }
            plans.push((content_plan, media));
        }
        let localized = self
            .load_workspace_image_references(session_id, references)
            .await;
        let mut presentation_bytes = MAX_LOCALIZED_IMAGE_BYTES;
        for (part, (content_plan, media)) in parts.iter_mut().zip(plans) {
            content_plan.apply(&mut part.content, &localized, &mut presentation_bytes);
            if let Some(presentation) = &mut part.presentation {
                for (index, reference) in media {
                    if let Some(agena_domain::ViewBlock::Media { artifact, .. }) =
                        presentation.blocks.get_mut(index)
                        && let Some(url) = localized.get(&reference)
                        && url.len() <= presentation_bytes
                    {
                        presentation_bytes -= url.len();
                        artifact.uri = url.to_string();
                    }
                }
            }
        }
    }

    pub(super) async fn localize_tool_detail_images(
        &self,
        session_id: i64,
        detail: &mut agena_api::live::ToolDetailResource,
    ) {
        // Detail values are fresh server facts, including conditional-cache
        // hits. A server-supplied client marker is never localization proof.
        strip_server_localization_metadata(&mut detail.value);
        let plan = match detail.section {
            agena_api::live::ToolDetailSection::Output => {
                ImageLocalizationPlan::for_output(&detail.value)
            }
            agena_api::live::ToolDetailSection::Presentation => {
                ImageLocalizationPlan::for_presentation(&detail.value)
            }
            _ => return,
        };
        let localized = self
            .load_workspace_image_references(session_id, plan.references().cloned().collect())
            .await;
        let mut budget = MAX_LOCALIZED_IMAGE_BYTES;
        plan.apply(&mut detail.value, &localized, &mut budget);
    }

    async fn load_workspace_image_references(
        &self,
        session_id: i64,
        mut references: Vec<ImageReference>,
    ) -> HashMap<ImageReference, Arc<str>> {
        use sha2::Digest as _;
        const MAX_IMAGE_BYTES: u64 = 20 * 1024 * 1024;
        references.sort();
        references.dedup();
        let mut localized = HashMap::<ImageReference, Arc<str>>::new();
        let mut batch_bytes = 0usize;
        for reference in references {
            if reference
                .size_bytes
                .is_some_and(|size| size > MAX_IMAGE_BYTES)
            {
                continue;
            }
            // A cache entry proves one session's authorization and immutable
            // bytes. Optional size metadata is checked even on cache hits.
            let key = (session_id, reference.path.clone(), reference.sha256.clone());
            let cached = self
                .inner
                .workspace_image_data_urls
                .read()
                .await
                .get(&key)
                .cloned();
            let value = if let Some(value) = cached {
                if reference
                    .size_bytes
                    .is_some_and(|size| size != value.size_bytes)
                {
                    continue;
                }
                value.data_url
            } else {
                if self
                    .workspace_path_metadata(Path::new(&reference.path))
                    .and_then(|m| m.size)
                    .is_some_and(|size| size > MAX_IMAGE_BYTES)
                {
                    continue;
                }
                let Ok((_, bytes)) = self
                    .download_server_image(session_id, &reference.path)
                    .await
                else {
                    continue;
                };
                let size_bytes = bytes.len() as u64;
                if size_bytes > MAX_IMAGE_BYTES
                    || reference.size_bytes.is_some_and(|size| size != size_bytes)
                {
                    continue;
                }
                if !reference.sha256.is_empty() {
                    // Mutable workspace endpoints must not relabel new bytes
                    // with an older immutable content identity.
                    let actual: String = sha2::Sha256::digest(&bytes)
                        .iter()
                        .map(|byte| format!("{byte:02x}"))
                        .collect();
                    if !actual.eq_ignore_ascii_case(&reference.sha256) {
                        continue;
                    }
                }
                let value: Arc<str> = format!(
                    "data:{};base64,{}",
                    reference.mime,
                    base64::engine::general_purpose::STANDARD.encode(bytes)
                )
                .into();
                cache_localized_image(
                    &mut *self.inner.workspace_image_data_urls.write().await,
                    key,
                    CachedImage {
                        data_url: Arc::clone(&value),
                        size_bytes,
                    },
                );
                value
            };
            if batch_bytes.saturating_add(value.len()) > MAX_LOCALIZED_IMAGE_BYTES {
                break;
            }
            batch_bytes += value.len();
            localized.insert(reference, value);
        }
        localized
    }

    pub(super) async fn localized_execution(
        &self,
        mut execution: SessionExecutionResource,
    ) -> SessionExecutionResource {
        self.localize_workspace_images(&mut execution).await;
        execution
    }
}

#[cfg(test)]
mod attachment_localization_tests {
    use std::path::PathBuf;

    use agena_client::AgenaClient;

    use super::*;

    fn image_map(plan: &ImageLocalizationPlan, url: &str) -> HashMap<ImageReference, Arc<str>> {
        plan.references()
            .cloned()
            .map(|reference| (reference, Arc::from(url)))
            .collect()
    }

    #[test]
    fn output_attachments_use_current_source_tags_and_do_not_rewrite_payload_metadata() {
        use agena_tui_transcript::parts::LOCALIZED_ATTACHMENT_SOURCE_FIELD;
        let original = serde_json::json!({"source":"local_path","path":"/image.png",
            "thumbnail":{"mime":"image/png","path":"/not-a-media-record.png"}});
        let mut output = serde_json::json!({
            "payload":{"mime_type":"image/png","path":"/private.json","attachments":[{"kind":"image","source":{"source":"local_path","path":"/payload.png"}}]},
            "attachments":[
                {"kind":"image","mime":"image/png","source":original},
                {"kind":"image","source":{"path":"/untagged.png"}},
                {"mime_type":"image/png","path":"/old-top-level.png"}
            ]
        });
        let payload = output["payload"].clone();
        let plan = ImageLocalizationPlan::for_output(&output);
        assert_eq!(plan.references().count(), 1);
        assert_eq!(plan.references().next().unwrap().path, "/image.png");
        let url = "data:image/png;base64,AAAA";
        let images = image_map(&plan, url);
        let mut budget = url.len() * 2;
        plan.apply(&mut output, &images, &mut budget);
        assert_eq!(budget, url.len());
        assert_eq!(output["payload"], payload);
        assert_eq!(output["attachments"][0]["source"]["url"], url);
        assert_eq!(
            output["attachments"][0][LOCALIZED_ATTACHMENT_SOURCE_FIELD],
            original
        );
        assert!(
            output["attachments"][1]
                .get(LOCALIZED_ATTACHMENT_SOURCE_FIELD)
                .is_none()
        );
    }

    #[test]
    fn presentation_media_blocks_are_explicit_and_json_thumbnails_are_not_resources() {
        let mut document = serde_json::json!({"title":"Images","summary":"","blocks":[
            {"type":"media","artifact":{"uri":"file:///image.png","mime":"image/png","size_bytes":3,
                "thumbnail":{"mime":"image/png","path":"/ignored.png"}}},
            {"type":"json","value":{"escaped~/key":{"type":"media","artifact":{"uri":"/private.png","mime":"image/png"}}}},
            {"type":"media","artifact":{"uri":"file:///thumbnail.png","mime":"image/png"}}
        ]});
        let original_json = document["blocks"][1].clone();
        let plan = ImageLocalizationPlan::for_presentation(&document);
        assert_eq!(plan.references().count(), 2);
        assert_eq!(plan.references().next().unwrap().size_bytes, Some(3));
        let url = "data:image/png;base64,AAAA";
        let images = image_map(&plan, url);
        let mut budget = url.len() * 2;
        plan.apply(&mut document, &images, &mut budget);
        assert_eq!(budget, 0);
        assert_eq!(document["blocks"][0]["artifact"]["uri"], url);
        assert_eq!(document["blocks"][2]["artifact"]["uri"], url);
        assert_eq!(
            document["blocks"][0]["artifact"]["thumbnail"]["path"],
            "/ignored.png"
        );
        assert_eq!(document["blocks"][1], original_json);
    }

    #[test]
    fn composer_resources_keep_typed_references_and_provider_files_are_not_server_paths() {
        let resource = |reference: serde_json::Value| {
            serde_json::json!({"type":"activity","activity":{
                "id":agena_domain::ActivityId::new(),"payload":{"activity_type":"resource","kind":"image","name":"picture.png",
                    "media_type":"image/png","size_bytes":3,"width":4,"height":2,"reference":reference}
            }})
        };
        let mut part = PartResource {
            kind: "text".into(),
            role: "user".into(),
            content: serde_json::json!({"document":[
                {"type":"text","text":"An image"},
                resource(serde_json::json!({"reference_type":"workspace_path","path":"/uploaded.png"})),
                resource(serde_json::json!({"reference_type":"artifact","uri":"agena:media:v1:owned","sha256":"revision"})),
                resource(serde_json::json!({"reference_type":"provider_file","provider_id":"model-route","file_id":"agena:media:v1:provider-scoped"})),
                resource(serde_json::json!({"reference_type":"url","url":"https://images.example.test/picture.png"}))
            ]}),
            ..Default::default()
        };
        let before: agena_domain::ComposerDocument =
            serde_json::from_value(part.content["document"].clone()).unwrap();
        let plan = ImageLocalizationPlan::for_part_content(&part);
        assert_eq!(plan.references().count(), 2);
        let url = "data:image/png;base64,AAAA";
        let images = image_map(&plan, url);
        let mut budget = MAX_LOCALIZED_IMAGE_BYTES;
        plan.apply(&mut part.content, &images, &mut budget);
        let after: agena_domain::ComposerDocument =
            serde_json::from_value(part.content["document"].clone()).unwrap();
        assert_eq!(after.0[0], before.0[0]);
        assert_eq!(after.0[3..], before.0[3..]);
        for index in [1, 2] {
            let agena_domain::ComposerNode::Activity { activity: original } = &before.0[index]
            else {
                panic!("resource")
            };
            let agena_domain::ComposerNode::Activity { activity: actual } = &after.0[index] else {
                panic!("resource")
            };
            assert_eq!(actual.id, original.id);
            let agena_domain::ActivityPayload::Resource(resource) = &actual.payload else {
                panic!("resource")
            };
            assert_eq!(resource.size_bytes, Some(3));
            assert_eq!(resource.width, Some(4));
            assert_eq!(resource.height, Some(2));
        }
        assert_eq!(
            part.content["document"][1]["activity"]["payload"]["reference"]["url"],
            url
        );
        assert_eq!(
            part.content["document"][2]["activity"]["payload"]["reference"]["uri"],
            url
        );
        assert_eq!(
            part.content["document"][2]["activity"]["payload"]["reference"]["sha256"],
            "revision"
        );
    }

    #[test]
    fn old_part_shapes_and_mime_aliases_do_not_define_media_resources() {
        let content = serde_json::json!({"mime_type":"image/gif","media_type":"image/jpeg","path":"/image.png",
            "artifact":{"uri":"/nested.png","mime":"image/png"},"reference":{"path":"/another.png"}});
        for kind in ["file_ref", "paste_ref", "notice", "unknown"] {
            let part = PartResource {
                kind: kind.into(),
                content: content.clone(),
                ..Default::default()
            };
            assert_eq!(
                ImageLocalizationPlan::for_part_content(&part)
                    .references()
                    .count(),
                0
            );
        }
        assert_eq!(
            ImageLocalizationPlan::for_output(&content)
                .references()
                .count(),
            0
        );
        assert_eq!(
            ImageLocalizationPlan::for_presentation(&content)
                .references()
                .count(),
            0
        );
        let output = serde_json::json!({"attachments":[{"kind":"image","mime_type":"image/gif","media_type":"image/jpeg",
            "source":{"source":"local_path","path":"/image.png"}}]});
        let plan = ImageLocalizationPlan::for_output(&output);
        // Missing canonical MIME is allowed by AttachmentItem; only the path
        // fallback applies, never one of the removed historical aliases.
        assert_eq!(plan.references().next().unwrap().mime, "image/png");
    }

    #[test]
    fn read_metadata_stays_technical_json_regardless_of_attachment_identity() {
        for (pointer, value) in [
            ("/payload/read_info/path", serde_json::json!("another.png")),
            ("/payload/read_info/sha256", serde_json::Value::Null),
            ("/payload/attachment/sha256", serde_json::json!("other")),
            ("/payload/loaded_paths", serde_json::json!([])),
            ("/attachments/0/size_bytes", serde_json::json!(101)),
            ("/attachments", serde_json::json!([])),
        ] {
            let mut output = bound_read_output(&"a".repeat(64), 100);
            if pointer == "/payload/attachment/sha256" {
                output["payload"]["attachment"]["sha256"] = value;
            } else {
                *output.pointer_mut(pointer).unwrap() = value;
            }
            output["payload"]["extra_image"] =
                serde_json::json!({"mime":"image/png","path":"/extra.png"});
            let payload = output["payload"].clone();
            let plan = ImageLocalizationPlan::for_output(&output);
            assert!(
                plan.references()
                    .all(|image| image.path == "agena:media:v1:fixture")
            );
            let images = image_map(&plan, "data:image/png;base64,AAAA");
            let mut budget = MAX_LOCALIZED_IMAGE_BYTES;
            plan.apply(&mut output, &images, &mut budget);
            assert_eq!(output["payload"], payload);
        }
    }

    #[test]
    fn repeated_presentation_copies_share_one_byte_budget() {
        let item = serde_json::json!({"kind":"image","mime":"image/png","source":{"source":"local_path","path":"/a.png"}});
        let mut output = serde_json::json!({"attachments":[item.clone(),item]});
        let plan = ImageLocalizationPlan::for_output(&output);
        let url = "data:image/png;base64,AAAA";
        let images = image_map(&plan, url);
        let mut budget = url.len();
        plan.apply(&mut output, &images, &mut budget);
        assert_eq!(budget, 0);
        assert_eq!(output["attachments"][0]["source"]["source"], "data_url");
        assert_eq!(output["attachments"][1]["source"]["source"], "local_path");
    }

    #[test]
    fn cache_is_revision_and_session_scoped_and_skips_mutable_paths() {
        let mut cache = HashMap::new();
        cache_localized_image(
            &mut cache,
            (43, "/image.png".into(), "hash-a".into()),
            CachedImage {
                data_url: Arc::from("first"),
                size_bytes: 3,
            },
        );
        assert!(!cache.contains_key(&(44, "/image.png".into(), "hash-a".into())));
        assert!(!cache.contains_key(&(43, "/image.png".into(), "hash-b".into())));
        assert_eq!(
            cache[&(43, "/image.png".into(), "hash-a".into())].size_bytes,
            3
        );
        cache_localized_image(
            &mut cache,
            (43, "/mutable.png".into(), String::new()),
            CachedImage {
                data_url: Arc::from("uncacheable"),
                size_bytes: 1,
            },
        );
        assert_eq!(cache.len(), 1);
    }

    #[tokio::test]
    async fn cached_immutable_bytes_must_match_declared_length() {
        let backend = TuiBackend::isolated_test_backend(PathBuf::from("/server/workspace"));
        cache_localized_image(
            &mut *backend.inner.workspace_image_data_urls.write().await,
            (43, "/image.png".into(), "revision".into()),
            CachedImage {
                data_url: Arc::from("data:image/png;base64,AAAA"),
                size_bytes: 3,
            },
        );
        let wrong =
            server_image_reference("/image.png", Some("image/png"), "revision", Some(4)).unwrap();
        assert!(
            backend
                .load_workspace_image_references(43, vec![wrong])
                .await
                .is_empty()
        );
        let correct =
            server_image_reference("/image.png", Some("image/png"), "revision", Some(3)).unwrap();
        let missing_size =
            server_image_reference("/image.png", Some("image/png"), "revision", None).unwrap();
        let images = backend
            .load_workspace_image_references(43, vec![correct.clone(), missing_size.clone()])
            .await;
        assert_eq!(images[&correct].as_ref(), "data:image/png;base64,AAAA");
        assert_eq!(images[&missing_size], images[&correct]);
    }

    #[test]
    fn one_localization_batch_keeps_revisions_and_server_markers_separate() {
        use agena_tui_transcript::parts::LOCALIZED_ATTACHMENT_SOURCE_FIELD;
        let mut output = serde_json::json!({"attachments":[
            {"kind":"image","mime":"image/png","sha256":"old","source":{"source":"local_path","path":"/same.png"},
                (LOCALIZED_ATTACHMENT_SOURCE_FIELD):{"source":"local_path","path":"/forged.png"}},
            {"kind":"image","mime":"image/png","sha256":"new","source":{"source":"local_path","path":"/same.png"}},
            {"kind":"image","mime":"image/png","sha256":"unavailable","source":{"source":"local_path","path":"/same.png"},
                (LOCALIZED_ATTACHMENT_SOURCE_FIELD):{"source":"local_path","path":"/forged.png"}}
        ]});
        strip_server_localization_metadata(&mut output);
        let plan = ImageLocalizationPlan::for_output(&output);
        let images = plan
            .references()
            .filter_map(|reference| match reference.sha256.as_str() {
                "old" => Some((
                    reference.clone(),
                    Arc::<str>::from("data:image/png;base64,OLD"),
                )),
                "new" => Some((
                    reference.clone(),
                    Arc::<str>::from("data:image/png;base64,NEW"),
                )),
                _ => None,
            })
            .collect();
        let mut budget = MAX_LOCALIZED_IMAGE_BYTES;
        plan.apply(&mut output, &images, &mut budget);
        assert_eq!(
            output["attachments"][0]["source"]["url"],
            "data:image/png;base64,OLD"
        );
        assert_eq!(
            output["attachments"][1]["source"]["url"],
            "data:image/png;base64,NEW"
        );
        for index in [0, 1] {
            assert_eq!(
                output["attachments"][index][LOCALIZED_ATTACHMENT_SOURCE_FIELD]["path"],
                "/same.png"
            );
        }
        assert_eq!(output["attachments"][2]["source"]["source"], "local_path");
        assert!(
            output["attachments"][2]
                .get(LOCALIZED_ATTACHMENT_SOURCE_FIELD)
                .is_none()
        );
    }

    #[test]
    fn owned_file_ids_localize_without_treating_provider_ids_as_paths() {
        let mut output = serde_json::json!({"attachments":[
            {"kind":"image","mime":"image/png","source":{"source":"local_path","path":"/upload/image.png"}},
            {"kind":"image","source":{"source":"file_id","file_id":"agena:media:v1:owned"}},
            {"kind":"image","source":{"source":"file_id","file_id":"provider-upload-id"}},
            {"kind":"image","source":{"source":"url","url":"https://images.example.test/image.png"}},
            {"kind":"image","source":{"source":"unavailable","reason":"missing"}}
        ]});
        let plan = ImageLocalizationPlan::for_output(&output);
        assert_eq!(plan.references().count(), 2);
        let images = image_map(&plan, "data:image/png;base64,AAAA");
        let mut budget = MAX_LOCALIZED_IMAGE_BYTES;
        plan.apply(&mut output, &images, &mut budget);
        assert_eq!(output["attachments"][0]["source"]["source"], "data_url");
        assert_eq!(output["attachments"][1]["source"]["source"], "data_url");
        assert_eq!(
            output["attachments"][2]["source"]["file_id"],
            "provider-upload-id"
        );
        assert_eq!(output["attachments"][3]["source"]["source"], "url");
        assert_eq!(output["attachments"][4]["source"]["source"], "unavailable");
    }

    fn bound_read_output(hash: &str, size: usize) -> serde_json::Value {
        serde_json::json!({
            "payload": {
                "read_info": {
                    "path":"ai-drawings/image.png", "kind":"image", "mime":"image/png",
                    "size_bytes":size, "sha256":hash, "width":20, "height":40,
                    "delivery":"model_input"
                },
                "attachment": {
                    "path":"ai-drawings/image.png", "kind":"image", "mime":"image/png",
                    "filename":"image.png", "size_bytes":size, "width":20, "height":40
                },
                "loaded_paths":["ai-drawings/image.png"],
                "metadata":{"delivery":"model_input"}
            },
            "truncated":false,
            "attachments":[{
                "kind":"image", "mime":"image/png", "filename":"image.png",
                "sha256":hash, "size_bytes":size, "width":20, "height":40,
                "source":{"source":"url","url":"agena:media:v1:fixture"}
            }]
        })
    }

    #[tokio::test]
    async fn read_output_localization_only_downloads_the_owned_media_reference() {
        use agena_api::live::{ToolDetailResource, ToolDetailSection};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;
        use tokio::time::{Duration, timeout};

        const IMAGE: &str = "iVBORw0KGgoAAAANSUhEUgAAABQAAAAoCAYAAAD+MdrbAAAAKUlEQVR4nO3MoQEAAAwCIP9/envCJoFKLrmmCIVCoXA2LH9CoVAo3A0fsaQ6G+7F7JIAAAAASUVORK5CYII=";
        const HASH: &str = "cfdb6b08410a8a0be495f5b1c59bd4fc2575d1d0ff7c65dcd67d539bc2a1af50";
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(IMAGE)
            .unwrap();
        let raw = bound_read_output(HASH, bytes.len());
        let original_payload = raw["payload"].clone();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (mut socket, _) = timeout(Duration::from_secs(3), listener.accept())
                .await
                .unwrap()
                .unwrap();
            let mut request = Vec::new();
            while !request.windows(4).any(|bytes| bytes == b"\r\n\r\n") {
                let mut buffer = [0; 1024];
                let count = timeout(Duration::from_secs(3), socket.read(&mut buffer))
                    .await
                    .unwrap()
                    .unwrap();
                assert!(count > 0);
                request.extend_from_slice(&buffer[..count]);
                assert!(request.len() < 16 * 1024);
            }
            let request = String::from_utf8(request).unwrap();
            assert!(request.starts_with("GET /api/v1/sessions/49/media?"));
            let target = request
                .lines()
                .next()
                .unwrap()
                .split_whitespace()
                .nth(1)
                .unwrap();
            let url = url::Url::parse(&format!("http://fixture{target}")).unwrap();
            assert_eq!(
                url.query_pairs().find(|(key, _)| key == "path").unwrap().1,
                "agena:media:v1:fixture"
            );
            assert!(
                request
                    .to_ascii_lowercase()
                    .contains("authorization: bearer attachment-test-token\r\n")
            );
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                bytes.len()
            );
            socket.write_all(header.as_bytes()).await.unwrap();
            socket.write_all(&bytes).await.unwrap();
            drop(socket);
            assert!(
                timeout(Duration::from_millis(300), listener.accept())
                    .await
                    .is_err(),
                "Read metadata must not trigger another filesystem media request"
            );
        });
        let mut backend =
            TuiBackend::isolated_test_backend(PathBuf::from("/server/current-workspace"));
        Arc::get_mut(&mut backend.inner).unwrap().client = AgenaClient::new(endpoint)
            .unwrap()
            .with_bearer_token("attachment-test-token")
            .unwrap();
        let mut detail = ToolDetailResource {
            part_id: 1245,
            revision: 1,
            updated_at_ms: 1,
            section: ToolDetailSection::Output,
            part_state: Some("completed".into()),
            value: raw,
        };
        timeout(
            Duration::from_secs(3),
            backend.localize_tool_detail_images(49, &mut detail),
        )
        .await
        .unwrap();
        assert_eq!(detail.value["payload"], original_payload);
        assert_eq!(
            detail.value["attachments"][0]["source"]["source"],
            "data_url"
        );
        server.await.unwrap();
    }

    #[tokio::test]
    async fn output_details_keep_image_previews_across_folds_cache_revisions_and_failed_reads() {
        use agena_api::live::{ToolDetailResource, ToolDetailSection};
        use agena_tui_transcript::parts::LOCALIZED_ATTACHMENT_SOURCE_FIELD;
        use agena_tui_transcript::{
            TranscriptActivitySection, TranscriptContentId, TranscriptNodeKey,
        };
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;
        use tokio::time::{Duration, timeout};

        const IMAGE: &str = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAABQAAAAoCAYAAAD+MdrbAAAAKUlEQVR4nO3MoQEAAAwCIP9/envCJoFKLrmmCIVCoXA2LH9CoVAo3A0fsaQ6G+7F7JIAAAAASUVORK5CYII=";
        const SECOND_IMAGE: &str = "iVBORw0KGgoAAAANSUhEUgAAABQAAAAoCAYAAAD+MdrbAAAAK0lEQVR4nO3OsQ0AAAzCMP5/un2CDQ9ZrSS56wYEAoHAVbC8BwQCgcBd8AGxpDobPseZLgAAAABJRU5ErkJggg==";
        const FIRST_HASH: &str = "cfdb6b08410a8a0be495f5b1c59bd4fc2575d1d0ff7c65dcd67d539bc2a1af50";
        const SECOND_HASH: &str =
            "bf74b363920168d5adc6dee64d568ee704949f4355ff4c74a1ea8470d6e4af3b";
        const PATH: &str = "/server/managed/generated.png";
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(IMAGE.split_once(',').unwrap().1)
            .unwrap();
        let second_bytes = base64::engine::general_purpose::STANDARD
            .decode(SECOND_IMAGE)
            .unwrap();
        let output = |hash: &str, size: usize| {
            serde_json::json!({
                "payload":{"text":"Finished image"}, "truncated":false,
                "attachments":[{
                    "kind":"image", "mime":"image/png", "filename":"generated.png",
                    "sha256":hash, "size_bytes":size,
                    "source":{"source":"local_path","path":PATH},
                    (LOCALIZED_ATTACHMENT_SOURCE_FIELD):{"source":"local_path","path":"/forged.png"}
                }]
            })
        };
        let first_raw = output(FIRST_HASH, bytes.len());
        let second_raw = output(SECOND_HASH, second_bytes.len());
        let resource = |revision: i64, value: serde_json::Value| ToolDetailResource {
            part_id: 1129,
            revision,
            updated_at_ms: revision,
            section: ToolDetailSection::Output,
            part_state: Some("completed".into()),
            value,
        };
        let first_body = serde_json::to_vec(&resource(1, first_raw.clone())).unwrap();
        let second_body = serde_json::to_vec(&resource(2, second_raw.clone())).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let server_bytes = bytes.clone();
        let server = tokio::spawn(async move {
            // An unexpected duplicate media read fails this ordered protocol.
            // 304 bodies are cached by AgenaClient; image caches remain scoped
            // to session + exact path + content revision.
            let replies = vec![
                (
                    "/api/v1/sessions/46/media?",
                    "200 OK",
                    "image/png",
                    "",
                    server_bytes.clone(),
                    None,
                ),
                (
                    "/api/v1/sessions/46/parts/1129/tool-sections/output ",
                    "200 OK",
                    "application/json",
                    "ETag: \"output-1\"\r\nX-Resource-Revision: image-fixture:1\r\n",
                    first_body,
                    None,
                ),
                (
                    "/api/v1/sessions/46/parts/1129/tool-sections/output ",
                    "304 Not Modified",
                    "application/json",
                    "ETag: \"output-1\"\r\nX-Resource-Revision: image-fixture:1\r\n",
                    Vec::new(),
                    Some("output-1"),
                ),
                (
                    "/api/v1/sessions/46/parts/1129/tool-sections/output ",
                    "200 OK",
                    "application/json",
                    "ETag: \"output-2\"\r\nX-Resource-Revision: image-fixture:2\r\n",
                    second_body.clone(),
                    Some("output-1"),
                ),
                (
                    "/api/v1/sessions/46/media?",
                    "200 OK",
                    "image/png",
                    "",
                    second_bytes,
                    None,
                ),
                (
                    "/api/v1/sessions/47/parts/1129/tool-sections/output ",
                    "200 OK",
                    "application/json",
                    "ETag: \"output-2\"\r\nX-Resource-Revision: image-fixture:2\r\n",
                    second_body,
                    None,
                ),
                (
                    "/api/v1/sessions/47/media?",
                    "403 Forbidden",
                    "application/json",
                    "",
                    b"{}".to_vec(),
                    None,
                ),
                (
                    "/api/v1/sessions/46/parts/1129/tool-sections/output ",
                    "409 Conflict",
                    "application/json",
                    "",
                    b"{}".to_vec(),
                    Some("output-2"),
                ),
                (
                    "/api/v1/sessions/46/parts/1129/tool-sections/output ",
                    "304 Not Modified",
                    "application/json",
                    "ETag: \"output-2\"\r\nX-Resource-Revision: image-fixture:2\r\n",
                    Vec::new(),
                    Some("output-2"),
                ),
                (
                    "/api/v1/sessions/46/media?",
                    "503 Service Unavailable",
                    "application/json",
                    "",
                    b"{}".to_vec(),
                    None,
                ),
            ];
            for (expected, status, content_type, headers, body, etag) in replies {
                let (mut socket, _) = timeout(Duration::from_secs(10), listener.accept())
                    .await
                    .unwrap()
                    .unwrap();
                let mut request = Vec::new();
                while !request.windows(4).any(|bytes| bytes == b"\r\n\r\n") {
                    let mut buffer = [0; 1024];
                    let count = timeout(Duration::from_secs(10), socket.read(&mut buffer))
                        .await
                        .unwrap()
                        .unwrap();
                    assert!(count > 0);
                    request.extend_from_slice(&buffer[..count]);
                    assert!(request.len() < 16 * 1024);
                }
                let request = String::from_utf8(request).unwrap();
                assert!(request.starts_with(&format!("GET {expected}")), "{request}");
                let headers_in = request.to_ascii_lowercase();
                assert!(headers_in.contains("authorization: bearer attachment-test-token\r\n"));
                if let Some(etag) = etag {
                    assert!(headers_in.contains(&format!("if-none-match: \"{etag}\"\r\n")));
                }
                let header = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                socket.write_all(header.as_bytes()).await.unwrap();
                socket.write_all(&body).await.unwrap();
            }
        });
        let mut backend = TuiBackend::isolated_test_backend(PathBuf::from("/server/workspace"));
        Arc::get_mut(&mut backend.inner).unwrap().client = AgenaClient::new(endpoint)
            .unwrap()
            .with_bearer_token("attachment-test-token")
            .unwrap();
        let mut initial_output = first_raw;
        initial_output["payload"] = serde_json::Value::Null;
        let mut parts = [PartResource {
            part_id: 1129,
            run_id: Some(1129),
            message_id: Some(1128),
            message_boundary: true,
            kind: "tool_call".into(),
            role: "assistant".into(),
            state: "completed".into(),
            run_state: Some("completed".into()),
            revision: 1,
            updated_at_ms: 1,
            content: serde_json::json!({"name":"image_generation","call_id":557,"state":"completed",
                "lifecycle":agena_domain::TimeRange::default(),"output":initial_output}),
            ..Default::default()
        }];
        backend.localize_workspace_image_parts(46, &mut parts).await;
        let original = serde_json::json!({"source":"local_path","path":PATH});
        assert_eq!(
            parts[0].content["output"]["attachments"][0][LOCALIZED_ATTACHMENT_SOURCE_FIELD],
            original
        );
        let mut state = crate::TranscriptState::default();
        state.reset(46, "Image session".into());
        state.set_math_render_context(agena_tui_media::MathRenderContext::new(
            None,
            &std::env::temp_dir(),
        ));
        state.merge_parts(parts.to_vec());
        let assert_image = |state: &mut crate::TranscriptState| {
            let rendered = state.rendered(100);
            assert!(rendered.lines.iter().any(|line| line.text.contains('▀')));
            assert_eq!(
                rendered
                    .lines
                    .iter()
                    .filter(|line| line.text.contains('🖼'))
                    .count(),
                1
            );
            assert!(
                !rendered
                    .lines
                    .iter()
                    .any(|line| line.text.contains("iVBORw0KGgo"))
            );
        };
        assert_image(&mut state);
        assert!(!state.tool_detail_is_current(1129, ToolDetailSection::Output));
        let activity = state
            .rendered(100)
            .nodes
            .iter()
            .find(|node| {
                matches!(
                    node.key,
                    TranscriptNodeKey::Activity {
                        content_id: TranscriptContentId::StoredPart(1129),
                        ..
                    }
                )
            })
            .unwrap()
            .key
            .clone();
        let section_key = |section| TranscriptNodeKey::ActivitySection {
            entry_id: activity.entry_id(),
            content_id: TranscriptContentId::StoredPart(1129),
            section,
        };
        let details = section_key(TranscriptActivitySection::TechnicalDetails);
        let output_key = section_key(TranscriptActivitySection::Output);
        state.node_expansions.insert(details.clone(), true);
        state.node_expansions.insert(output_key.clone(), true);
        state.invalidate_render();
        let requested = state
            .begin_tool_detail_load(1129, ToolDetailSection::Output)
            .unwrap();
        let first = backend
            .get_tool_detail(46, 1129, ToolDetailSection::Output)
            .await
            .unwrap();
        assert!(state.accept_tool_detail_load(1129, ToolDetailSection::Output, requested));
        assert!(state.finish_tool_detail_load(first.clone()));
        assert_image(&mut state);
        assert!(
            state
                .rendered(100)
                .lines
                .iter()
                .any(|line| line.text.contains(PATH))
        );
        assert!(
            !state
                .rendered(100)
                .lines
                .iter()
                .any(|line| line.text.contains(LOCALIZED_ATTACHMENT_SOURCE_FIELD))
        );
        for key in [&output_key, &details, &activity] {
            state.node_expansions.insert(key.clone(), false);
            state.invalidate_render();
            if key == &activity {
                assert!(
                    !state
                        .rendered(100)
                        .lines
                        .iter()
                        .any(|line| line.text.contains('▀'))
                );
            } else {
                assert_image(&mut state);
            }
            state.node_expansions.insert(key.clone(), true);
            state.invalidate_render();
            assert_image(&mut state);
            assert!(
                state
                    .begin_tool_detail_load(1129, ToolDetailSection::Output)
                    .is_none()
            );
        }

        let cached = backend
            .get_tool_detail(46, 1129, ToolDetailSection::Output)
            .await
            .unwrap();
        assert_eq!(cached.value, first.value);
        assert!(state.finish_tool_detail_load(cached));
        assert_image(&mut state);
        state.parts[0].revision = 2;
        state.parts[0].updated_at_ms = 2;
        let revised = backend
            .get_tool_detail(46, 1129, ToolDetailSection::Output)
            .await
            .unwrap();
        assert_eq!(revised.value["attachments"][0]["sha256"], SECOND_HASH);
        assert_ne!(revised.value["attachments"][0]["source"]["url"], IMAGE);
        assert!(state.finish_tool_detail_load(revised));
        assert!(!state.finish_tool_detail_load(first));
        assert_eq!(
            state.parts[0].content["output"]["attachments"][0]["sha256"],
            SECOND_HASH
        );
        assert_image(&mut state);

        let foreign = backend
            .get_tool_detail(47, 1129, ToolDetailSection::Output)
            .await
            .unwrap();
        assert_eq!(
            foreign.value["attachments"][0]["source"]["source"],
            "local_path"
        );
        assert!(
            foreign.value["attachments"][0]
                .get(LOCALIZED_ATTACHMENT_SOURCE_FIELD)
                .is_none()
        );
        let before = state.parts[0].content.clone();
        assert!(
            backend
                .get_tool_detail(46, 1129, ToolDetailSection::Output)
                .await
                .is_err()
        );
        assert_eq!(state.parts[0].content, before);
        assert_image(&mut state);

        backend
            .inner
            .workspace_image_data_urls
            .write()
            .await
            .clear();
        let failed_media = backend
            .get_tool_detail(46, 1129, ToolDetailSection::Output)
            .await
            .unwrap();
        assert_eq!(
            failed_media.value["attachments"][0]["source"]["source"],
            "local_path"
        );
        assert!(state.finish_tool_detail_load(failed_media));
        assert_eq!(state.parts[0].content, before);
        assert_image(&mut state);
        timeout(Duration::from_secs(10), server)
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn mismatched_download_identity_cannot_create_a_preview_or_poison_the_cache() {
        use agena_api::live::{ToolDetailResource, ToolDetailSection};
        use agena_tui_transcript::parts::LOCALIZED_ATTACHMENT_SOURCE_FIELD;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;
        use tokio::time::{Duration, timeout};

        let bytes = base64::engine::general_purpose::STANDARD.decode(
            "iVBORw0KGgoAAAANSUhEUgAAABQAAAAoCAYAAAD+MdrbAAAAK0lEQVR4nO3OsQ0AAAzCMP5/un2CDQ9ZrSS56wYEAoHAVbC8BwQCgcBd8AGxpDobPseZLgAAAABJRU5ErkJggg=="
        ).unwrap();
        let actual_size = bytes.len();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            for _ in 0..3 {
                let (mut socket, _) = timeout(Duration::from_secs(10), listener.accept())
                    .await
                    .unwrap()
                    .unwrap();
                let mut request = Vec::new();
                while !request.windows(4).any(|bytes| bytes == b"\r\n\r\n") {
                    let mut buffer = [0; 1024];
                    let count = timeout(Duration::from_secs(10), socket.read(&mut buffer))
                        .await
                        .unwrap()
                        .unwrap();
                    assert!(count > 0);
                    request.extend_from_slice(&buffer[..count]);
                    assert!(request.len() < 16 * 1024);
                }
                let request = String::from_utf8(request).unwrap();
                assert!(request.starts_with("GET /api/v1/sessions/46/media?"));
                assert!(
                    request
                        .to_ascii_lowercase()
                        .contains("authorization: bearer attachment-test-token\r\n")
                );
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    bytes.len()
                );
                socket.write_all(header.as_bytes()).await.unwrap();
                socket.write_all(&bytes).await.unwrap();
            }
        });
        let mut backend = TuiBackend::isolated_test_backend(PathBuf::from("/server/workspace"));
        Arc::get_mut(&mut backend.inner).unwrap().client = AgenaClient::new(endpoint)
            .unwrap()
            .with_bearer_token("attachment-test-token")
            .unwrap();
        let mut detail = ToolDetailResource {
            part_id: 1129,
            revision: 1,
            updated_at_ms: 1,
            section: ToolDetailSection::Output,
            part_state: Some("completed".into()),
            value: serde_json::json!({"attachments":[{
                "kind":"image","mime":"image/png","size_bytes":actual_size,
                "sha256":"cfdb6b08410a8a0be495f5b1c59bd4fc2575d1d0ff7c65dcd67d539bc2a1af50",
                "source":{"source":"local_path","path":"/server/changed.png"}
            }],"truncated":false}),
        };
        backend.localize_tool_detail_images(46, &mut detail).await;
        assert_eq!(
            detail.value["attachments"][0]["source"]["source"],
            "local_path"
        );
        assert!(
            detail.value["attachments"][0]
                .get(LOCALIZED_ATTACHMENT_SOURCE_FIELD)
                .is_none()
        );
        assert!(
            backend
                .inner
                .workspace_image_data_urls
                .read()
                .await
                .is_empty()
        );
        // A correct SHA does not excuse incorrect declared byte length.
        detail.value["attachments"][0]["sha256"] =
            serde_json::json!("bf74b363920168d5adc6dee64d568ee704949f4355ff4c74a1ea8470d6e4af3b");
        detail.value["attachments"][0]["size_bytes"] = serde_json::json!(actual_size + 1);
        backend.localize_tool_detail_images(46, &mut detail).await;
        assert_eq!(
            detail.value["attachments"][0]["source"]["source"],
            "local_path"
        );
        assert!(
            detail.value["attachments"][0]
                .get(LOCALIZED_ATTACHMENT_SOURCE_FIELD)
                .is_none()
        );
        assert!(
            backend
                .inner
                .workspace_image_data_urls
                .read()
                .await
                .is_empty()
        );
        detail.value["attachments"][0]["size_bytes"] = serde_json::json!(actual_size);
        // A hashless mutable path can still be displayed, but must be read
        // again next time and never be admitted to the revision cache.
        detail.value["attachments"][0]
            .as_object_mut()
            .unwrap()
            .remove("sha256");
        backend.localize_tool_detail_images(46, &mut detail).await;
        assert_eq!(
            detail.value["attachments"][0]["source"]["source"],
            "data_url"
        );
        assert!(
            backend
                .inner
                .workspace_image_data_urls
                .read()
                .await
                .is_empty()
        );
        timeout(Duration::from_secs(10), server)
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn generated_images_use_authenticated_media_and_keep_session_authorization() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;
        use tokio::time::{Duration, timeout};

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            // Session 46 owns the image. Session 47 must make its own request
            // and remain denied; no current-workspace fallback is permitted.
            for expected in ["/api/v1/sessions/46/media?", "/api/v1/sessions/47/media?"] {
                let (mut socket, _) = timeout(Duration::from_secs(10), listener.accept())
                    .await
                    .unwrap()
                    .unwrap();
                let mut request = Vec::new();
                while !request.windows(4).any(|bytes| bytes == b"\r\n\r\n") {
                    let mut buffer = [0; 1024];
                    let count = timeout(Duration::from_secs(10), socket.read(&mut buffer))
                        .await
                        .unwrap()
                        .unwrap();
                    assert!(count > 0);
                    request.extend_from_slice(&buffer[..count]);
                    assert!(request.len() < 16 * 1024);
                }
                let request = String::from_utf8(request).unwrap();
                assert!(request.starts_with(&format!("GET {expected}")), "{request}");
                assert!(
                    request
                        .to_ascii_lowercase()
                        .contains("authorization: bearer attachment-test-token\r\n")
                );
                let allowed = expected.contains("/sessions/46/");
                let (status, content_type, body) = if allowed {
                    ("200 OK", "image/png", "image-bytes")
                } else {
                    ("403 Forbidden", "application/json", "{}")
                };
                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len(),
                );
                socket.write_all(response.as_bytes()).await.unwrap();
            }
        });
        let mut backend = TuiBackend::isolated_test_backend(PathBuf::from("/server/workspace"));
        Arc::get_mut(&mut backend.inner).unwrap().client = AgenaClient::new(endpoint)
            .unwrap()
            .with_bearer_token("attachment-test-token")
            .unwrap();
        let part = || {
            PartResource {
            kind: "tool_call".into(),
            content: serde_json::json!({"output":{"attachments":[{
                "kind":"image","mime":"image/png","filename":"generated.png","sha256":"2c8648d103e3dd7ad87660da0f126a1443b6d21ac1bd3ec000c5e24e2373a90c",
                "source":{"source":"local_path","path":"/server/managed/generated.png"}
            }]}}),
            presentation: Some(
                serde_json::from_value(serde_json::json!({
                    "title":"Generated image","summary":"","blocks":[{
                        "type":"media","artifact":{
                            "uri":"file:///server/managed/generated.png","mime":"image/png",
                            "name":"generated.png","sha256":"2c8648d103e3dd7ad87660da0f126a1443b6d21ac1bd3ec000c5e24e2373a90c"
                        }
                    }]
                }))
                .unwrap(),
            ),
            ..Default::default()
        }
        };
        for session_id in [46, 46, 47] {
            let mut parts = [part()];
            timeout(
                Duration::from_secs(10),
                backend.localize_workspace_image_parts(session_id, &mut parts),
            )
            .await
            .unwrap();
            let source = &parts[0].content["output"]["attachments"][0]["source"];
            let agena_domain::ViewBlock::Media { artifact, .. } =
                &parts[0].presentation.as_ref().unwrap().blocks[0]
            else {
                panic!("expected a media block");
            };
            if session_id == 46 {
                assert_eq!(source["source"], "data_url");
                assert_eq!(source["url"], artifact.uri);
                assert!(artifact.uri.starts_with("data:image/png;base64,"));
            } else {
                assert_eq!(source["source"], "local_path");
                assert_eq!(artifact.uri, "file:///server/managed/generated.png");
            }
        }
        timeout(Duration::from_secs(10), server)
            .await
            .unwrap()
            .unwrap();
    }
}
