use color_eyre::eyre::{Result, eyre};
use kraai_types::{ScriptCall, ToolCallId};
use serde::{Deserialize, Serialize};

const TRUNCATED_CALL: &str = "the response reached the output token limit before these arguments were complete, so the script did not run. Keep each call smaller, for example by splitting a large file edit into several edits";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptToolDefinition {
    pub name: String,
    pub description: String,
}

impl ScriptToolDefinition {
    pub const NAME: &str = "kraai_nushell";

    pub fn nushell() -> Self {
        Self {
            name: Self::NAME.to_string(),
            description: "Execute a complete Nushell script.".to_string(),
        }
    }

    /// The JSON schema for APIs whose tools take JSON arguments instead of raw text.
    pub fn input_schema() -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": { "input": { "type": "string", "description": "Complete Nushell script." } },
            "required": ["input"],
            "additionalProperties": false,
        })
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScriptArguments {
    pub input: String,
}

/// Builds the call for JSON `arguments`. A call that can't run keeps the raw arguments as its
/// input and says why in `arguments_error`.
pub fn script_call(
    call_id: String,
    name: String,
    arguments: String,
    tool_name: Option<&str>,
    truncated: bool,
) -> Result<ScriptCall> {
    let tool_name =
        tool_name.ok_or_else(|| eyre!("Provider called a tool when tools were disabled"))?;
    let call_id = ToolCallId::try_new(call_id).map_err(|error| eyre!(error))?;
    let arguments_error = if truncated {
        String::from(TRUNCATED_CALL)
    } else if name == tool_name {
        match serde_json::from_str::<ScriptArguments>(&arguments) {
            Ok(arguments) => {
                return Ok(ScriptCall {
                    call_id,
                    name,
                    input: arguments.input,
                    arguments_error: None,
                    rewrite: None,
                });
            }
            Err(error) => {
                format!("arguments must be a JSON object with one string field \"input\": {error}")
            }
        }
    } else {
        format!("unknown tool '{name}'; the only tool is '{tool_name}'")
    };
    Ok(ScriptCall {
        call_id,
        name,
        input: arguments,
        arguments_error: Some(arguments_error),
        rewrite: None,
    })
}
