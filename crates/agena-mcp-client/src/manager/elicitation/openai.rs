use agena_domain::mcp_elicitation::McpElicitation;
use rmcp::ErrorData;
use rmcp::model::{CustomRequest, ErrorCode, ExtensionCapabilities, JsonObject};
use serde::Deserialize;
use serde_json::{Value, json};

const LEGACY_FORM: &str = "openai/form";
const DEVICE_AUTH: &str = "openai/deviceAuth";
const ELICITATION: &str = "openai/elicitation";
const CREATE: &str = "openai/elicitation/create";

pub(super) fn capabilities() -> ExtensionCapabilities {
    [
        (LEGACY_FORM.into(), JsonObject::new()),
        (DEVICE_AUTH.into(), JsonObject::new()),
        (
            ELICITATION.into(),
            JsonObject::from_iter([
                ("form".into(), json!({})),
                ("device_auth".into(), json!({})),
            ]),
        ),
    ]
    .into()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Form {
    #[serde(default)]
    mode: Option<String>,
    message: String,
    requested_schema: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DeviceAuth {
    #[serde(default)]
    message: Option<String>,
    #[serde(alias = "verification_uri", alias = "verificationUrl", alias = "verification_url")]
    verification_uri: String,
    #[serde(alias = "user_code")]
    user_code: String,
    #[serde(
        default,
        alias = "verification_uri_complete",
        alias = "verificationUrlComplete",
        alias = "verification_url_complete"
    )]
    verification_uri_complete: Option<String>,
    #[serde(default, alias = "expires_in")]
    expires_in: Option<u64>,
    #[serde(default)]
    interval: Option<u64>,
    #[serde(default, alias = "elicitation_id")]
    elicitation_id: Option<String>,
}

pub(super) fn decode(request: CustomRequest) -> Result<McpElicitation, ErrorData> {
    if !matches!(request.method.as_str(), CREATE | LEGACY_FORM | DEVICE_AUTH) {
        return Err(ErrorData::new(
            ErrorCode::METHOD_NOT_FOUND,
            "unsupported MCP request",
            None,
        ));
    }
    let mode = request
        .params
        .as_ref()
        .and_then(|params| params.get("mode"))
        .and_then(Value::as_str);
    if request.method == DEVICE_AUTH
        || (request.method == CREATE && matches!(mode, Some("device_auth" | "deviceAuth")))
    {
        let invalid = || {
            ErrorData::invalid_params("invalid or unsupported OpenAI device auth elicitation", None)
        };
        let device = request
            .params_as::<DeviceAuth>()
            .ok()
            .flatten()
            .ok_or_else(invalid)?;
        if device.verification_uri.trim().is_empty() || device.user_code.trim().is_empty() {
            return Err(invalid());
        }
        return Ok(McpElicitation::DeviceAuth {
            message: device
                .message
                .filter(|value| !value.trim().is_empty())
                .unwrap_or_else(|| "Complete device authorization in your browser.".into()),
            verification_uri: device.verification_uri,
            user_code: device.user_code,
            verification_uri_complete: device.verification_uri_complete,
            expires_in: device.expires_in,
            interval: device.interval,
            elicitation_id: device.elicitation_id.unwrap_or_default(),
        });
    }
    let invalid =
        || ErrorData::invalid_params("invalid or unsupported OpenAI form elicitation", None);
    let mut form = request
        .params_as::<Form>()
        .ok()
        .flatten()
        .ok_or_else(invalid)?;
    if request.method == CREATE && form.mode.as_deref() != Some("form") {
        return Err(invalid());
    }
    if form.requested_schema["type"] != "object" {
        return Err(invalid());
    }
    if let Some(properties) = form
        .requested_schema
        .get_mut("properties")
        .and_then(Value::as_object_mut)
    {
        for field in properties
            .values_mut()
            .filter(|value| value["type"] == "openai/imagePicker")
        {
            let items = field["items"]
                .as_array()
                .filter(|items| !items.is_empty())
                .ok_or_else(invalid)?;
            let options = items
                .iter()
                .map(|item| {
                    let id = item["id"].as_str().ok_or_else(invalid)?;
                    let title = item["title"].as_str().unwrap_or(id);
                    Ok(json!({"const":id,"title":title}))
                })
                .collect::<Result<Vec<_>, ErrorData>>()?;
            let mut schema = json!({"type":"string","oneOf":options});
            for key in ["title", "description", "default"] {
                if let Some(value) = field.get(key) {
                    schema[key] = value.clone();
                }
            }
            *field = schema;
        }
    }
    Ok(McpElicitation::Form {
        message: form.message,
        requested_schema: form.requested_schema,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_openai_device_auth_custom_and_elicitation_requests() {
        let direct = CustomRequest::new(
            DEVICE_AUTH,
            Some(json!({
                "message": "Authorize Codex connector",
                "verificationUri": "https://auth.example.com/device",
                "userCode": "ABCD-EFGH",
                "verificationUriComplete": "https://auth.example.com/device?user_code=ABCD-EFGH",
                "expiresIn": 600,
                "interval": 5,
                "elicitationId": "dev-1"
            })),
        );
        match decode(direct).expect("device auth decodes") {
            McpElicitation::DeviceAuth {
                message,
                verification_uri,
                user_code,
                verification_uri_complete,
                expires_in,
                interval,
                elicitation_id,
            } => {
                assert_eq!(message, "Authorize Codex connector");
                assert_eq!(verification_uri, "https://auth.example.com/device");
                assert_eq!(user_code, "ABCD-EFGH");
                assert_eq!(
                    verification_uri_complete.as_deref(),
                    Some("https://auth.example.com/device?user_code=ABCD-EFGH")
                );
                assert_eq!(expires_in, Some(600));
                assert_eq!(interval, Some(5));
                assert_eq!(elicitation_id, "dev-1");
            }
            other => panic!("expected DeviceAuth, got {other:?}"),
        }

        let create = CustomRequest::new(
            CREATE,
            Some(json!({
                "mode": "device_auth",
                "verification_uri": "https://auth.example.com/device",
                "user_code": "WXYZ-1234"
            })),
        );
        assert!(matches!(
            decode(create).expect("create mode=device_auth decodes"),
            McpElicitation::DeviceAuth { user_code, .. } if user_code == "WXYZ-1234"
        ));

        let caps = capabilities();
        assert!(caps.contains_key(DEVICE_AUTH));
        assert!(caps[ELICITATION].contains_key("device_auth"));
    }
}
