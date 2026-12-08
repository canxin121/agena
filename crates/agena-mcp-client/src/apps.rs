//! MCP Apps metadata and durable host bindings.

use std::collections::BTreeMap;

use agena_secret_store::{FileSecretStore, SecretStore};
use base64::Engine as _;
use ring::{
    hmac,
    rand::{SecureRandom, SystemRandom},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::OnceCell;
use uuid::Uuid;

use crate::protocol::{ReadResourceResult, ToolDescriptor};
use crate::{HttpAuth, ServerSpec};

pub use agena_domain::mcp_connections::{APP_METADATA_KEY, APP_RESULT_METADATA_KEY};
/// MCP Apps UI extension identifier advertised during client negotiation.
pub const APP_EXTENSION_ID: &str = "io.modelcontextprotocol/ui";
/// Required MIME type for MCP App HTML documents.
pub const APP_MIME_TYPE: &str = "text/html;profile=mcp-app";
/// Maximum allowed byte size for an MCP App HTML document (1 MiB).
pub const APP_DOCUMENT_LIMIT: usize = 1024 * 1024;
/// Maximum allowed byte size for an MCP App guest/host message (1 MiB).
pub const APP_MESSAGE_LIMIT: usize = 1024 * 1024;

/// An absent visibility declaration defaults to both audiences. An explicit
/// declaration must include the requested audience.
pub fn tool_visible_to(tool: &ToolDescriptor, audience: &str) -> bool {
    tool.meta
        .as_ref()
        .and_then(|meta| meta.pointer("/ui/visibility"))
        .is_none_or(|visibility| {
            visibility
                .as_array()
                .is_some_and(|scopes| scopes.iter().any(|scope| scope.as_str() == Some(audience)))
        })
}

/// Extracts the validated `ui://` resource URI declared in a tool's `_meta`
/// block, if present.
pub fn app_resource_uri(tool: &ToolDescriptor) -> Option<&str> {
    let meta = tool.meta.as_ref()?;
    let uri = meta
        .pointer("/ui/resourceUri")
        .or_else(|| meta.get("ui/resourceUri"))?
        .as_str()?;
    is_app_uri(uri).then_some(uri)
}

/// Returns `true` when `uri` is a well-formed `ui://` MCP App resource URI
/// without embedded credentials, whitespace, or control characters.
pub fn is_app_uri(uri: &str) -> bool {
    uri.len() <= 2048
        && uri.starts_with("ui://")
        && !uri.chars().any(|ch| ch.is_whitespace() || ch.is_control())
        && url::Url::parse(uri).is_ok_and(|url| {
            url.has_host() && url.username().is_empty() && url.password().is_none()
        })
}

/// Returns `true` when `mime` is `text/html` with a single `profile=mcp-app`
/// parameter.
pub fn has_app_mime_type(mime: &str) -> bool {
    let mut parts = mime.split(';').map(str::trim);
    if !parts
        .next()
        .is_some_and(|media| media.eq_ignore_ascii_case("text/html"))
    {
        return false;
    }
    let mut profiles = parts.filter_map(|part| {
        let (key, value) = part.split_once('=')?;
        key.trim()
            .eq_ignore_ascii_case("profile")
            .then_some(value.trim())
    });
    matches!(profiles.next(), Some("mcp-app" | "\"mcp-app\"")) && profiles.next().is_none()
}

/// Extracted HTML document and optional `_meta.ui` payload for an MCP App resource.
pub struct McpAppResource {
    pub html: String,
    pub ui: Option<Value>,
}

/// Extracts and validates a single MCP App HTML resource matching `uri` from a
/// `ReadResourceResult`.
pub fn app_resource(uri: &str, result: ReadResourceResult) -> Option<McpAppResource> {
    let mut contents = result
        .contents
        .into_iter()
        .filter(|content| content.uri == uri);
    let content = contents.next()?;
    if contents.next().is_some() || !content.mime_type.as_deref().is_some_and(has_app_mime_type) {
        return None;
    }
    let html = match (content.text, content.blob) {
        (Some(text), None) => text,
        (None, Some(base64)) if base64.len() <= APP_DOCUMENT_LIMIT.div_ceil(3) * 4 => {
            String::from_utf8(
                base64::engine::general_purpose::STANDARD
                    .decode(base64)
                    .ok()?,
            )
            .ok()?
        }
        _ => return None,
    };
    let ui = content
        .meta
        .and_then(|metadata| metadata.get("ui").cloned());
    (!html.trim().is_empty() && html.len() <= APP_DOCUMENT_LIMIT)
        .then_some(McpAppResource { html, ui })
}

/// The signature binds this reference to one original session tool call and
/// the configured transport. The browser never supplies this record.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpAppBinding {
    pub server: String,
    pub tool: String,
    pub uri: String,
    #[serde(default)]
    pub requires_original_peer: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stdio_peer_id: Option<Uuid>,
    signature: String,
}

impl McpAppBinding {
    /// Returns the HMAC signature string acting as this binding's revision token.
    pub fn revision(&self) -> &str {
        &self.signature
    }

    /// Issues an HMAC-signed binding tying an MCP App tool result to a session,
    /// tool call id, server name, and transport specification.
    pub async fn issue(
        session: i64,
        call: i64,
        server: &str,
        tool: &ToolDescriptor,
        spec: &ServerSpec,
        requires_original_peer: bool,
    ) -> Option<Self> {
        Self::issue_with_peer(
            session,
            call,
            server,
            tool,
            spec,
            requires_original_peer,
            None,
        )
        .await
    }

    /// Bind the App to the process connection that rendered this result.
    pub async fn issue_stdio(
        session: i64,
        call: i64,
        server: &str,
        tool: &ToolDescriptor,
        spec: &ServerSpec,
        peer_id: Uuid,
    ) -> Option<Self> {
        if !matches!(spec, ServerSpec::Stdio { .. }) {
            return None;
        }
        Self::issue_with_peer(session, call, server, tool, spec, true, Some(peer_id)).await
    }

    async fn issue_with_peer(
        session: i64,
        call: i64,
        server: &str,
        tool: &ToolDescriptor,
        spec: &ServerSpec,
        requires_original_peer: bool,
        stdio_peer_id: Option<Uuid>,
    ) -> Option<Self> {
        let uri = app_resource_uri(tool)?;
        if session <= 0 || call <= 0 {
            return None;
        }
        let mut binding = Self {
            server: server.to_owned(),
            tool: tool.name.clone(),
            uri: uri.to_owned(),
            requires_original_peer,
            stdio_peer_id,
            signature: String::new(),
        };
        let key = signing_key().await?;
        binding.signature =
            hex::encode(hmac::sign(key, &binding.message(session, call, spec)).as_ref());
        Some(binding)
    }

    /// Verifies that this binding's HMAC signature matches the given session,
    /// tool call id, and server specification.
    pub async fn verifies(&self, session: i64, call: i64, spec: &ServerSpec) -> bool {
        let Some(key) = signing_key().await else {
            return false;
        };
        session > 0
            && call > 0
            && is_app_uri(&self.uri)
            && hex::decode(&self.signature).is_ok_and(|signature| {
                hmac::verify(key, &self.message(session, call, spec), &signature).is_ok()
            })
    }

    fn message(&self, session: i64, call: i64, spec: &ServerSpec) -> Vec<u8> {
        let version = match (self.stdio_peer_id, self.requires_original_peer) {
            (Some(_), true) => 3,
            (Some(_), false) => 4,
            (None, true) => 2,
            (None, false) => 1,
        };
        let mut identity = vec![
            json!(version),
            json!(session),
            json!(call),
            json!(self.server),
            json!(self.tool),
            json!(self.uri),
            spec.app_identity(),
        ];
        if let Some(peer) = self.stdio_peer_id {
            identity.push(json!(peer));
        }
        Value::Array(identity).to_string().into_bytes()
    }
}

async fn signing_key() -> Option<&'static hmac::Key> {
    static KEY: OnceCell<hmac::Key> = OnceCell::const_new();
    KEY.get_or_try_init(|| async {
        tokio::task::spawn_blocking(|| {
            let mut candidate = [0; 32];
            SystemRandom::new().fill(&mut candidate).ok()?;
            let key = FileSecretStore::new("agena.mcp-apps")
                .get_or_insert_secret("binding-signature-v1", &hex::encode(candidate))
                .ok()?;
            let key: [u8; 32] = hex::decode(key).ok()?.try_into().ok()?;
            Some(hmac::Key::new(hmac::HMAC_SHA256, &key))
        })
        .await
        .ok()
        .flatten()
        .ok_or(())
    })
    .await
    .ok()
}

impl ServerSpec {
    // This private identity is input to an HMAC and is never returned or
    // logged. Ordered headers/environment make it stable after reload.
    fn app_identity(&self) -> Value {
        match self {
            Self::Stdio {
                command,
                args,
                env,
                cwd,
                resources,
                ..
            } => json!([
                "stdio",
                command,
                args,
                env.iter().collect::<BTreeMap<_, _>>(),
                cwd,
                resources,
            ]),
            Self::Http {
                url,
                transport,
                headers,
                auth,
                ..
            } => {
                let auth = match auth {
                    None => Value::Null,
                    Some(HttpAuth::Bearer(token)) => json!(["bearer", token]),
                    Some(HttpAuth::BearerFromEnv(name)) => {
                        json!(["environment", name, std::env::var(name).ok()])
                    }
                    Some(HttpAuth::BearerFromStore) => json!(["store"]),
                    Some(HttpAuth::OAuth {
                        scopes,
                        registration,
                    }) => json!([
                        "oauth",
                        crate::oauth_credential_binding(scopes, registration)
                    ]),
                    Some(HttpAuth::Custom(headers)) => {
                        json!(["custom", headers.iter().collect::<BTreeMap<_, _>>()])
                    }
                };
                json!([
                    "http",
                    url.as_str(),
                    format!("{transport:?}"),
                    headers.iter().collect::<BTreeMap<_, _>>(),
                    auth
                ])
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::McpToolPolicy;

    fn descriptor(meta: Value) -> ToolDescriptor {
        serde_json::from_value(json!({"name":"render", "_meta":meta})).unwrap()
    }

    #[test]
    fn app_tool_metadata_keeps_visibility_scopes_independent() {
        let both = descriptor(json!({"ui":{"resourceUri":"ui://mcp/app"}}));
        assert_eq!(app_resource_uri(&both), Some("ui://mcp/app"));
        assert!(tool_visible_to(&both, "model"));

        let app_only =
            descriptor(json!({"ui":{"resourceUri":"ui://mcp/app", "visibility":["app"]}}));
        assert!(app_resource_uri(&app_only).is_some());
        assert!(!tool_visible_to(&app_only, "model"));
        let model_only =
            descriptor(json!({"ui":{"resourceUri":"ui://mcp/app", "visibility":["model"]}}));
        assert_eq!(app_resource_uri(&model_only), Some("ui://mcp/app"));
        assert!(tool_visible_to(&model_only, "model"));
        assert!(!tool_visible_to(&model_only, "app"));

        let legacy = descriptor(json!({"ui/resourceUri":"ui://mcp/app"}));
        assert_eq!(app_resource_uri(&legacy), Some("ui://mcp/app"));
        let invalid = descriptor(json!({"ui":{"resourceUri":"https://other/app"}}));
        assert!(app_resource_uri(&invalid).is_none());
    }

    #[test]
    fn html_requires_the_exact_declared_uri_and_profile() {
        let resource = |uri, mime, text| json!({"uri":uri,"mimeType":mime,"text":text});
        let document = |contents| serde_json::from_value(json!({"contents":contents})).unwrap();
        let uri = "ui://mcp/app";
        let exact = resource(uri, APP_MIME_TYPE, "<p>hello</p>");
        assert_eq!(
            app_resource(uri, document(vec![exact.clone()]))
                .unwrap()
                .html,
            "<p>hello</p>"
        );
        assert!(app_resource(uri, document(vec![exact.clone(), exact])).is_none());
        assert!(app_resource(uri, document(vec![resource(uri, "text/html", "hello")])).is_none());
        assert!(
            app_resource(
                uri,
                document(vec![resource("ui://mcp/other", APP_MIME_TYPE, "hello")])
            )
            .is_none()
        );
    }

    #[test]
    fn signature_covers_the_session_tool_call_and_transport() {
        let key = hmac::Key::new(hmac::HMAC_SHA256, &[1; 32]);
        let endpoint = |url: &str| ServerSpec::Http {
            url: url.parse().unwrap(),
            transport: crate::McpHttpTransport::default(),
            headers: Default::default(),
            auth: None,
            tool_policy: McpToolPolicy::default(),
        };
        let mut binding = McpAppBinding {
            server: "mcp".into(),
            tool: "render".into(),
            uri: "ui://mcp/app".into(),
            requires_original_peer: false,
            stdio_peer_id: None,
            signature: String::new(),
        };
        let server = endpoint("https://mcp.test/server");
        let signed = hmac::sign(&key, &binding.message(92, 3, &server));
        assert!(hmac::verify(&key, &binding.message(92, 3, &server), signed.as_ref()).is_ok());
        assert!(hmac::verify(&key, &binding.message(93, 3, &server), signed.as_ref()).is_err());
        assert!(hmac::verify(&key, &binding.message(92, 4, &server), signed.as_ref()).is_err());
        assert!(
            hmac::verify(
                &key,
                &binding.message(92, 3, &endpoint("https://elsewhere.test/server")),
                signed.as_ref()
            )
            .is_err()
        );
        binding.requires_original_peer = true;
        assert!(hmac::verify(&key, &binding.message(92, 3, &server), signed.as_ref()).is_err());
    }
}
