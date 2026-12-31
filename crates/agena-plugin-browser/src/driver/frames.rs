use super::*;
use futures_util::{StreamExt, stream};
use std::collections::BTreeMap;

const MAX_FRAMES: usize = 128;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Document {
    pub id: String,
    pub url: String,
    pub origin: Option<String>,
    pub(crate) session: Option<String>,
    loader: String,
    parent: Option<String>,
    name: String,
}

impl Document {
    pub(crate) fn from_frame(frame: &Value, parent: Option<&str>) -> SdkResult<Self> {
        let required = |key| {
            frame[key]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or_else(|| PluginError::internal("Chrome did not identify the live document"))
        };
        let url = required("url")?;
        Ok(Self {
            id: required("id")?.to_owned(),
            url: format!("{url}{}", frame["urlFragment"].as_str().unwrap_or_default()),
            origin: frame["securityOrigin"].as_str().map(str::to_owned),
            session: None,
            loader: required("loaderId")?.to_owned(),
            parent: parent
                .or_else(|| frame["parentId"].as_str())
                .map(str::to_owned),
            name: frame["name"].as_str().unwrap_or_default().to_owned(),
        })
    }
}

struct LiveFrames {
    main: String,
    documents: BTreeMap<String, Document>,
    truncated: bool,
    detached: usize,
}

impl BrowserDriver {
    pub(crate) async fn document(&self, frame: Option<&str>) -> SdkResult<Document> {
        if let Some(frame) = frame.filter(|frame| {
            self.0
                .page
                .as_ref()
                .is_none_or(|page| page.target != *frame)
        }) {
            return self
                .live_frames()
                .await?
                .documents
                .remove(frame)
                .ok_or_else(|| PluginError::invalid_params("Frame is no longer available"));
        }
        Document::from_frame(&self.main_frame().await?, None)
    }

    pub(crate) async fn documents(&self) -> SdkResult<Vec<Document>> {
        let mut frames = self.live_frames().await?;
        if frames.truncated || frames.detached != 0 {
            return Err(PluginError::invalid_params(
                "The live frame tree changed or exceeds the browser frame limit",
            ));
        }
        let mut ordered = Vec::with_capacity(frames.documents.len());
        if let Some(main) = frames.documents.remove(&frames.main) {
            ordered.push(main);
        }
        ordered.extend(frames.documents.into_values());
        Ok(ordered)
    }

    pub(crate) async fn evaluate_in_frame_world(
        &self,
        frame: &Document,
        expression: &str,
    ) -> SdkResult<Value> {
        let page = self.page()?;
        let session = if frame.session.is_some() {
            frame.session.clone()
        } else {
            page.events
                .frame_sessions
                .read()
                .await
                .get(&frame.id)
                .cloned()
        };
        let session = session.as_deref().unwrap_or(&page.session);
        let timeout = Duration::from_secs(2);
        let world = self
            .command_in_session(
                Some(session),
                "Page.createIsolatedWorld",
                json!({
                    "frameId": frame.id, "worldName": "agena-browser-handoff",
                }),
                timeout,
            )
            .await?;
        let context = world["executionContextId"].as_i64().ok_or_else(|| {
            PluginError::internal("Chrome did not identify the frame inspection context")
        })?;
        self.command_in_session(Some(session), "Runtime.evaluate", json!({
            "contextId": context, "expression": expression, "returnByValue": true, "timeout": 1500,
        }), timeout).await
    }

    pub async fn frames(&self) -> SdkResult<Value> {
        let frames = self.live_frames().await?;
        let page = self.page()?;
        let contexts = page.events.frame_contexts.read().await;
        let rows: Vec<_> = frames.documents.into_values().map(|doc| json!({
            "frame_id": doc.id, "main": doc.id == frames.main, "parent_frame_id": doc.parent,
            "url": agena_domain::text::truncate_utf8_prefix(&doc.url, 2048).text,
            "name": agena_domain::text::truncate_utf8_prefix(&doc.name, 256).text,
            "context_ready": contexts.contains_key(&doc.id),
        })).collect();
        Ok(
            json!({"frames": rows, "main_frame_id": frames.main, "truncated": frames.truncated, "detached": frames.detached}),
        )
    }

    async fn live_frames(&self) -> SdkResult<LiveFrames> {
        let page = self.page()?;
        let tree = self.command("Page.getFrameTree", json!({})).await?;
        let main = tree
            .pointer("/frameTree/frame/id")
            .and_then(Value::as_str)
            .ok_or_else(|| PluginError::internal("Chrome returned no main frame ID"))?;
        let mut frames = LiveFrames {
            main: main.to_owned(),
            documents: BTreeMap::new(),
            truncated: false,
            detached: 0,
        };
        frames.collect(&tree["frameTree"], None, None)?;
        let sessions = page.events.frame_sessions.read().await.clone();
        frames.truncated |= sessions.len() > MAX_FRAMES;
        let mut children = stream::iter(sessions.into_values().take(MAX_FRAMES))
            .map(|session| async move {
                let result = self
                    .command_in_session(
                        Some(&session),
                        "Page.getFrameTree",
                        json!({}),
                        COMMAND_TIMEOUT,
                    )
                    .await;
                (session, result)
            })
            .buffer_unordered(8);
        while let Some((session, result)) = children.next().await {
            match result {
                Ok(tree) => frames.collect(&tree["frameTree"], None, Some(&session))?,
                Err(error) if is_session_detached_error(error.diagnostic_message()) => {
                    frames.detached += 1
                }
                Err(error) => return Err(error),
            }
        }
        Ok(frames)
    }
}

impl LiveFrames {
    fn collect(
        &mut self,
        tree: &Value,
        parent: Option<&str>,
        session: Option<&str>,
    ) -> SdkResult<()> {
        if self.documents.len() >= MAX_FRAMES {
            self.truncated = true;
            return Ok(());
        }
        let mut doc = Document::from_frame(&tree["frame"], parent)?;
        doc.session = session.map(str::to_owned);
        if let Some(previous) = self.documents.get(&doc.id) {
            if doc.parent.is_none() {
                doc.parent.clone_from(&previous.parent);
            }
            if doc.session.is_none() {
                doc.session.clone_from(&previous.session);
            }
        }
        let id = doc.id.clone();
        self.documents.insert(id.clone(), doc);
        for child in tree["childFrames"].as_array().into_iter().flatten() {
            self.collect(child, Some(&id), session)?;
            if self.truncated {
                break;
            }
        }
        Ok(())
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collect_propagates_oopif_session_to_nested_child_frames() {
        let mut frames = LiveFrames {
            main: "main".to_owned(),
            documents: BTreeMap::new(),
            truncated: false,
            detached: 0,
        };
        let main_tree = json!({
            "frame": {"id": "main", "url": "https://example.test/", "loaderId": "l1"},
            "childFrames": [{
                "frame": {"id": "oopif-root", "parentId": "main", "url": "https://auth.other.test/", "loaderId": "l2"}
            }]
        });
        frames.collect(&main_tree, None, None).unwrap();

        let oopif_tree = json!({
            "frame": {"id": "oopif-root", "url": "https://auth.other.test/", "loaderId": "l2"},
            "childFrames": [{
                "frame": {"id": "oopif-nested", "parentId": "oopif-root", "url": "https://auth.other.test/widget", "loaderId": "l3"}
            }]
        });
        frames
            .collect(&oopif_tree, None, Some("oopif-session-1"))
            .unwrap();

        assert_eq!(frames.documents["main"].session, None);
        assert_eq!(
            frames.documents["oopif-root"].session.as_deref(),
            Some("oopif-session-1")
        );
        assert_eq!(
            frames.documents["oopif-root"].parent.as_deref(),
            Some("main")
        );
        assert_eq!(
            frames.documents["oopif-nested"].session.as_deref(),
            Some("oopif-session-1")
        );
        assert_eq!(
            frames.documents["oopif-nested"].parent.as_deref(),
            Some("oopif-root")
        );
    }
}
