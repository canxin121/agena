use super::{AppError, StructuredObject};
use agena_domain::{ToolApiCall, ToolApiFunction};
use agena_provider::ToolApiDefinition;
use agena_tool_api::{ToolApiError, normalize_tool_call_input};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::io::{self, Write};

const DIAGNOSTIC_SCALARS: usize = 160;

#[derive(Clone)]
pub(crate) struct ParsedToolApiCall {
    pub call: ToolApiCall,
    pub error: Option<ToolApiError>,
    pub wire_arguments: Value,
    pub signature: String,
}

/// Decode only the model protocol. Executable plugin invocations are created
/// later, at the explicit tools_call dispatch boundary.
///
/// A model sometimes emits a function name that this round did not declare as
/// a Tool API function: it calls an execution tool directly (`shell.exec`) or
/// names a tool its session's read-only ceiling removed from the live
/// catalog. That is a model mistake, not a provider failure. Decode it as the
/// `tools_call` the model meant, with the provider's arguments as the tool
/// input, so the ordinary help gate, permission checks and tool errors answer
/// it; the round keeps any text it already emitted and continues.
pub(crate) fn parse_tool_api_call_lossy(
    name: &str,
    arguments_json: &str,
    available_functions: &[ToolApiDefinition],
) -> Result<ParsedToolApiCall, AppError> {
    let parsed = parse_json_body::<serde_json::Value>(arguments_json);
    let declared = ToolApiFunction::from_function_name(name).filter(|_| {
        available_functions
            .iter()
            .any(|definition| definition.name == name)
    });
    let signature = tool_call_signature(name, parsed.as_ref().ok(), arguments_json);
    let wire_arguments = parsed
        .as_ref()
        .ok()
        .filter(|value| value.is_object())
        .cloned()
        .unwrap_or_else(|| Value::Object(Default::default()));
    let Some(function) = declared else {
        let envelope = serde_json::json!({
            "tool": name,
            "input": parsed.as_ref().ok().cloned().unwrap_or(Value::Null),
        });
        let error = match &parsed {
            Err(error) => Some(ToolApiError(format!(
                "`{name}` arguments did not parse as valid JSON ({error}). Pass one JSON object containing the tool input. Received: {}",
                bounded_text_preview(arguments_json),
            ))),
            Ok(_) => tools_call_arguments_diagnostic(&Ok(envelope.clone()), &envelope.to_string())
                .map(ToolApiError),
        };
        let arguments = StructuredObject::try_from(envelope).map_err(AppError::Internal)?;
        return Ok(ParsedToolApiCall {
            call: ToolApiCall {
                function: ToolApiFunction::Call,
                arguments,
            },
            error,
            wire_arguments,
            signature,
        });
    };
    let error = if function == ToolApiFunction::Call {
        tools_call_arguments_diagnostic(&parsed, arguments_json).map(ToolApiError)
    } else {
        match &parsed {
            Ok(value) if value.is_object() => None,
            Ok(value) => Some(ToolApiError(format!(
                "{name} arguments must be a JSON object; received a JSON {}: {}",
                json_value_type_name(value),
                bounded_json_preview(value),
            ))),
            Err(error) => Some(ToolApiError(format!(
                "{name} arguments did not parse as valid JSON ({error}). Pass one JSON object. Received: {}",
                bounded_text_preview(arguments_json),
            ))),
        }
    };
    let arguments =
        StructuredObject::try_from(wire_arguments.clone()).map_err(AppError::Internal)?;
    Ok(ParsedToolApiCall {
        call: ToolApiCall {
            function,
            arguments,
        },
        error,
        wire_arguments,
        signature,
    })
}

fn tool_call_signature(name: &str, parsed: Option<&Value>, original: &str) -> String {
    struct HashWriter<'a>(&'a mut Sha256);
    impl Write for HashWriter<'_> {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.update(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut digest = Sha256::new();
    digest.update(name.as_bytes());
    digest.update([0]);
    if let Some(value) = parsed {
        serde_json::to_writer(HashWriter(&mut digest), value)
            .expect("JSON values serialize into a digest");
    } else {
        digest.update(original.as_bytes());
    }
    hex::encode(digest.finalize())
}

fn tools_call_arguments_diagnostic(
    parsed: &Result<serde_json::Value, AppError>,
    arguments_json: &str,
) -> Option<String> {
    match parsed {
        // The arguments parsed but were not the required object - for example
        // a JSON-encoded string. The model must pass the `{ tool, input }`
        // object itself, never a string that merely contains that JSON.
        Ok(value) if !value.is_object() => {
            let type_name = json_value_type_name(value);
            let raw = bounded_json_preview(value);
            if value.is_string() {
                Some(format!(
                    "tools_call arguments must be a JSON object, not a JSON {type_name}: pass \
                     `{{\"tool\": \"<execution-tool-name>\", \"input\": {{...}}}}` directly and \
                     never JSON-encode or stringify the arguments. Received: {raw}"
                ))
            } else {
                Some(format!(
                    "tools_call arguments must be a JSON object with a string `tool` field and an \
                     `input` object or JSON string encoding that object; received a JSON \
                     {type_name} instead of an object: {raw}"
                ))
            }
        }
        // The arguments did not parse as JSON at all (invalid escapes such as
        // `\|`, truncation, trailing content, ...). Surface the actual parse
        // error instead of the generic missing-`tool` message.
        Err(parse_error) => Some(format!(
            "tools_call arguments did not parse as valid JSON ({parse_error}). Arguments must be \
             one JSON object `{{\"tool\": \"<execution-tool-name>\", \"input\": {{...}}}}` with \
             correct quoting and escapes - never a JSON-encoded string, no invalid escapes (such \
             as \\|), no truncation. Received: {raw}",
            raw = bounded_text_preview(arguments_json)
        )),
        // Validate string-shaped `input` without changing the raw protocol call.
        // Dispatch normalizes the execution input, which is still subject to the
        // selected tool's schema validation.
        Ok(value) => {
            let object = value.as_object().expect("non-object handled above");
            let input = object.get("input")?;
            if input.is_object() {
                return None;
            }
            let tool = object
                .get("tool")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .unwrap_or("<unknown>");
            let normalized = if input.is_string() {
                normalize_tool_call_input(tool, input.clone())
            } else {
                Err(ToolApiError(format!(
                    "tools_call `input` for tool `{tool}` must be a JSON object or a JSON string encoding an object; received a JSON {}",
                    json_value_type_name(input),
                )))
            };
            match normalized {
                Ok(_) => None,
                Err(error) => Some(format!(
                    "{error}. Received: {}",
                    bounded_json_preview(input)
                )),
            }
        }
    }
}

fn json_value_type_name(value: &serde_json::Value) -> &'static str {
    match value {
        serde_json::Value::Null => "null",
        serde_json::Value::Bool(_) => "boolean",
        serde_json::Value::Number(_) => "number",
        serde_json::Value::String(_) => "string",
        serde_json::Value::Array(_) => "array",
        serde_json::Value::Object(_) => "object",
    }
}

fn bounded_json_preview(value: &serde_json::Value) -> String {
    struct Preview {
        text: String,
        remaining: usize,
    }
    impl Write for Preview {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            let text = std::str::from_utf8(bytes).map_err(io::Error::other)?;
            let mut scalars = text.char_indices();
            if let Some((end, _)) = scalars.nth(self.remaining) {
                self.text.push_str(&text[..end]);
                return Err(io::ErrorKind::FileTooLarge.into());
            }
            self.remaining -= text.chars().count();
            self.text.push_str(text);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut preview = Preview {
        text: String::new(),
        remaining: DIAGNOSTIC_SCALARS,
    };
    match serde_json::to_writer(&mut preview, value) {
        Ok(()) => preview.text,
        Err(error) if error.io_error_kind() == Some(io::ErrorKind::FileTooLarge) => {
            let end = preview
                .text
                .char_indices()
                .nth(DIAGNOSTIC_SCALARS - 3)
                .expect("preview filled to its scalar limit")
                .0;
            preview.text.truncate(end);
            preview.text.push_str("...");
            preview.text
        }
        Err(error) => {
            tracing::error!(
                diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                    "serialize malformed tool-call value for diagnostic preview",
                    &error,
                ),
                "tool-call diagnostic preview could not be serialized"
            );
            "<tool-call value could not be serialized>".to_owned()
        }
    }
}

fn bounded_text_preview(text: &str) -> String {
    use agena_domain::text::{MarkerPlacement, truncate_scalars_with_marker};
    truncate_scalars_with_marker(
        text,
        DIAGNOSTIC_SCALARS,
        "...",
        MarkerPlacement::InsideBudget,
    )
    .text
}

pub(crate) fn parse_json_body<T>(arguments_json: &str) -> Result<T, AppError>
where
    T: serde::de::DeserializeOwned,
{
    let body = if arguments_json.trim().is_empty() {
        "{}"
    } else {
        arguments_json
    };

    let mut deserializer = serde_json::Deserializer::from_str(body);
    let parsed =
        <T as serde::Deserialize>::deserialize(&mut deserializer).map_err(AppError::from)?;

    deserializer.end().map_err(AppError::from)?;

    Ok(parsed)
}

#[cfg(test)]
mod protocol_parsing_tests {
    use super::*;

    #[test]
    fn call_signature_and_persistence_use_the_validated_wire_object() {
        let definitions = agena_tool_api::ToolApiRegistry.definitions();
        let parse = |text| parse_tool_api_call_lossy("tools_call", text, &definitions).unwrap();
        let first = parse(r#"{"tool":"fixture.run","input":{"b":2,"a":1}}"#);
        let second = parse(r#"{ "tool":"fixture.run", "input": {"b":2, "a":1} }"#);
        assert_eq!(first.signature, second.signature);
        assert_eq!(
            first.wire_arguments,
            serde_json::json!({"tool":"fixture.run","input":{"a":1,"b":2}})
        );
        assert_ne!(parse("[}").signature, parse("{]").signature);
    }

    #[test]
    fn malformed_json_diagnostic_caps_escaped_unicode_at_scalar_boundaries() {
        let value = serde_json::json!([format!("{}tail-canary", "字\"".repeat(50_000))]);
        let preview = bounded_json_preview(&value);
        assert_eq!(preview.chars().count(), DIAGNOSTIC_SCALARS);
        assert!(preview.starts_with(r#"["字\""#));
        assert!(preview.ends_with("..."));
        assert!(!preview.contains("tail-canary"));
    }

    #[test]
    fn protocol_parsing_keeps_the_envelope_until_dispatch() {
        let definitions = agena_tool_api::ToolApiRegistry.definitions();
        let parsed = parse_tool_api_call_lossy(
            "tools_call",
            r#"{"tool":"fs.read","input":{"file_path":"a.txt"}}"#,
            &definitions,
        )
        .unwrap();
        assert_eq!(parsed.call.function, ToolApiFunction::Call);
        assert!(parsed.error.is_none());
        assert_eq!(
            serde_json::Value::from(parsed.call.arguments)["tool"],
            "fs.read"
        );
    }

    #[test]
    fn undeclared_function_names_decode_as_tools_call_for_that_tool() {
        let definitions = agena_tool_api::ToolApiRegistry.definitions();
        let parsed =
            parse_tool_api_call_lossy("shell.exec", r#"{"command":"echo hi"}"#, &definitions)
                .unwrap();
        assert_eq!(parsed.call.function, ToolApiFunction::Call);
        assert!(parsed.error.is_none());
        assert_eq!(
            serde_json::Value::from(parsed.call.arguments.clone()),
            serde_json::json!({"tool":"shell.exec","input":{"command":"echo hi"}})
        );
        // The draft keeps the provider's exact wire arguments for the transcript.
        assert_eq!(
            parsed.wire_arguments,
            serde_json::json!({"command":"echo hi"})
        );
        // Malformed provider arguments stay a model-visible tool failure.
        let malformed = parse_tool_api_call_lossy("shell.exec", "{not json", &definitions).unwrap();
        let error = malformed.error.unwrap().to_string();
        assert!(error.contains("shell.exec"), "{error}");
        assert!(error.contains("valid JSON"), "{error}");
    }

    #[test]
    fn malformed_arguments_produce_a_protocol_failure_without_an_execution_placeholder() {
        let definitions = agena_tool_api::ToolApiRegistry.definitions();
        for arguments in [r#""{}""#, "[]", r#"{"tool":"fs.read""#] {
            let parsed = parse_tool_api_call_lossy("tools_call", arguments, &definitions).unwrap();
            assert_eq!(parsed.call.function, ToolApiFunction::Call);
            assert!(parsed.error.is_some());
            assert!(parsed.call.arguments.is_empty());
        }
    }

    #[test]
    fn malformed_discovery_arguments_report_the_correct_protocol_function() {
        let definitions = agena_tool_api::ToolApiRegistry.definitions();
        for function in [
            ToolApiFunction::List,
            ToolApiFunction::Help,
            ToolApiFunction::PluginsList,
        ] {
            for arguments in ["[]", r#"{"tool":"fs.read""#] {
                let parsed =
                    parse_tool_api_call_lossy(function.function_name(), arguments, &definitions)
                        .unwrap();
                let error = parsed.error.unwrap().to_string();
                assert!(error.contains(function.function_name()));
                assert!(!error.contains("tools_call"));
            }
        }
    }

    #[test]
    fn stringified_execution_input_preserves_raw_protocol_and_dispatches_an_object() {
        let definitions = agena_tool_api::ToolApiRegistry.definitions();
        let input = serde_json::json!({
            "command": "printf '%s\\n' '\"quoted\"'\nprintf '%s' '你好'",
            "nested": {"items": [null, true, 7, "\\|"]},
        });
        let arguments = serde_json::json!({"tool":"shell.exec", "input":input.to_string()});
        let parsed =
            parse_tool_api_call_lossy("tools_call", &arguments.to_string(), &definitions).unwrap();
        assert!(parsed.error.is_none());
        assert_eq!(
            serde_json::Value::from(parsed.call.arguments.clone()),
            arguments,
        );
        let agena_tool_api::ToolApiAction::Execute(request) =
            agena_tool_api::ToolApiCatalog::default()
                .dispatch(&parsed.call)
                .unwrap()
        else {
            panic!("expected execution boundary");
        };
        assert_eq!(request.tool, "shell.exec");
        assert_eq!(serde_json::Value::from(request.input), input);
    }

    #[test]
    fn invalid_stringified_input_reports_json_failure_and_preserves_raw_protocol() {
        let definitions = agena_tool_api::ToolApiRegistry.definitions();
        for input in ["", "{", r#"{"command":"\|"}"#, "{} trailing"] {
            let arguments = serde_json::json!({"tool":"shell.exec", "input":input});
            let parsed =
                parse_tool_api_call_lossy("tools_call", &arguments.to_string(), &definitions)
                    .unwrap();
            assert_eq!(serde_json::Value::from(parsed.call.arguments), arguments);
            let error = parsed.error.unwrap().to_string();
            assert!(error.contains("shell.exec"), "{error}");
            assert!(error.contains("invalid JSON"), "{error}");
        }
    }

    #[test]
    fn input_strings_must_decode_once_to_objects() {
        let definitions = agena_tool_api::ToolApiRegistry.definitions();
        for input in ["[]", "null", "true", "7", r#""{}""#] {
            let arguments = serde_json::json!({"tool":"shell.exec", "input":input});
            let parsed =
                parse_tool_api_call_lossy("tools_call", &arguments.to_string(), &definitions)
                    .unwrap();
            let error = parsed.error.unwrap().to_string();
            assert!(error.contains("must decode to a JSON object"), "{error}");
        }
        for input in [
            serde_json::json!(null),
            serde_json::json!(true),
            serde_json::json!(7),
            serde_json::json!([]),
        ] {
            let arguments = serde_json::json!({"tool":"shell.exec", "input":input});
            let parsed =
                parse_tool_api_call_lossy("tools_call", &arguments.to_string(), &definitions)
                    .unwrap();
            let error = parsed.error.unwrap().to_string();
            assert!(
                error.contains("JSON object or a JSON string encoding an object"),
                "{error}"
            );
        }
    }
}
