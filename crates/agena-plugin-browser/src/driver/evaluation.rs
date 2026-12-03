use super::*;
use serde::{Deserialize, Deserializer, de::Error};
use serde_json::value::RawValue;

const MAX_EVAL_JSON: usize = 64_000;

impl BrowserDriver {
    pub async fn evaluate_script(
        &self,
        expression: &str,
        frame_id: Option<&str>,
        timeout: Duration,
    ) -> SdkResult<Value> {
        let (session, params) = self
            .evaluation_request(expression, frame_id, timeout)
            .await?;
        self.command_in_session(
            Some(&session),
            "Runtime.evaluate",
            params,
            timeout + Duration::from_millis(250),
        )
        .await
    }

    pub(crate) async fn evaluate_bounded_script(
        &self,
        expression: &str,
        frame_id: Option<&str>,
        timeout: Duration,
    ) -> SdkResult<Value> {
        let (session, params) = self
            .evaluation_request(expression, frame_id, timeout)
            .await?;
        let result: ScriptResult = self
            .call(
                timeout + Duration::from_millis(250),
                self.0
                    .client
                    .send_command_typed_raw("Runtime.evaluate", &params, Some(&session)),
            )
            .await?;
        Ok(result.0)
    }

    async fn evaluation_request(
        &self,
        expression: &str,
        frame_id: Option<&str>,
        timeout: Duration,
    ) -> SdkResult<(String, Value)> {
        let page = self.page()?;
        let context = if frame_id.is_some() {
            self.frame_context(frame_id).await?
        } else {
            page.events
                .frame_contexts
                .read()
                .await
                .get(&page.target)
                .cloned()
        };
        let mut params = json!({
            "expression": expression, "returnByValue": true, "awaitPromise": true,
            "timeout": timeout.as_millis() as u64,
            "allowUnsafeEvalBlockedByCSP": false,
        });
        if let Some(context) = &context {
            params["uniqueContextId"] = json!(context.unique_id);
        }
        let session = context.map_or_else(|| page.session.clone(), |context| context.session);
        Ok((session, params))
    }
}

struct ScriptResult(Value);

impl<'de> Deserialize<'de> for ScriptResult {
    fn deserialize<D: Deserializer<'de>>(input: D) -> Result<Self, D::Error> {
        // The CDP transport bounds the raw message. Borrow the JSON first so
        // a large returned array/object never becomes a serde_json Value.
        let raw = <&RawValue>::deserialize(input)?;
        if raw.get().len() <= MAX_EVAL_JSON + 1024 {
            return serde_json::from_str(raw.get())
                .map(Self)
                .map_err(D::Error::custom);
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Metadata<'a> {
            #[serde(borrow)]
            result: Option<RemoteResult<'a>>,
            #[serde(borrow)]
            exception_details: Option<&'a RawValue>,
        }
        #[derive(Deserialize)]
        struct RemoteResult<'a> {
            #[serde(rename = "type")]
            kind: &'a str,
            #[serde(borrow)]
            value: Option<&'a RawValue>,
        }
        let metadata: Metadata<'_> = serde_json::from_str(raw.get()).map_err(D::Error::custom)?;
        if metadata.exception_details.is_some() {
            return Ok(Self(json!({
                "exceptionDetails": {"text":"JavaScript exception details exceed the capture limit"}
            })));
        }
        let result = metadata
            .result
            .ok_or_else(|| D::Error::custom("Chrome returned no script result"))?;
        let bytes = result
            .value
            .map_or(raw.get().len(), |value| value.get().len());
        Ok(Self(
            json!({"result": {"type": result.kind, "oversizedBytes": bytes}}),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oversized_cdp_results_are_marked_before_materializing_json() {
        let input = format!(
            r#"{{"result":{{"type":"string","value":"{}"}}}}"#,
            "z".repeat(100_000)
        );
        let result: ScriptResult = serde_json::from_str(&input).unwrap();
        assert_eq!(result.0["result"]["type"], "string");
        assert_eq!(result.0["result"]["oversizedBytes"], 100_002);
        assert!(result.0["result"].get("value").is_none());
    }
}
