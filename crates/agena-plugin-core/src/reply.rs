use agena_plugin_host::sdk::{Result, ToolInvokeOutput};
use serde::Serialize;
use serde_json::Value;

pub(crate) fn json_reply(reply: impl Serialize) -> Result<ToolInvokeOutput> {
    Ok(value_reply(serde_json::to_value(reply)?))
}

pub(crate) fn value_reply(payload: Value) -> ToolInvokeOutput {
    let mut output = ToolInvokeOutput::text(payload.to_string());
    output.payload = Some(payload);
    output
}
