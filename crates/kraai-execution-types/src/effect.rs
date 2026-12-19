use serde::{Deserialize, Serialize};

use crate::CommandInvocationId;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextStateDelta {
    pub namespace: String,
    pub operation: String,
    pub payload: serde_json::Value,
}

impl ContextStateDelta {
    pub fn opened_file_path(&self) -> Option<&str> {
        (self.namespace == OpenedFilesOperation::NAMESPACE)
            .then(|| self.payload.get("path").and_then(serde_json::Value::as_str))
            .flatten()
    }

    pub fn edit_digests(&self) -> Option<(Option<&str>, &str)> {
        let digest = self.payload.get("digest")?.as_str()?;
        let previous = self.payload.get("previous")?;
        let previous = if previous.is_null() {
            None
        } else {
            Some(previous.as_str()?)
        };
        Some((previous, digest))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenedFilesOperation {
    Open,
    Close,
    Edit,
    FailEdit,
}

impl OpenedFilesOperation {
    pub const NAMESPACE: &'static str = "opened_files";

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Close => "close",
            Self::Edit => "edit",
            Self::FailEdit => "fail_edit",
        }
    }

    pub fn parse(operation: &str) -> Option<Self> {
        match operation {
            "open" => Some(Self::Open),
            "close" => Some(Self::Close),
            "edit" => Some(Self::Edit),
            "fail_edit" => Some(Self::FailEdit),
            _ => None,
        }
    }

    pub fn into_delta(self, path: impl Into<String>) -> ContextStateDelta {
        ContextStateDelta {
            namespace: String::from(Self::NAMESPACE),
            operation: String::from(self.as_str()),
            payload: serde_json::Value::Object(serde_json::Map::from_iter([(
                String::from("path"),
                serde_json::Value::String(path.into()),
            )])),
        }
    }

    pub fn edit_delta(
        path: impl Into<String>,
        previous: Option<String>,
        digest: String,
    ) -> ContextStateDelta {
        ContextStateDelta {
            namespace: String::from(Self::NAMESPACE),
            operation: String::from(Self::Edit.as_str()),
            payload: serde_json::json!({"path": path.into(), "previous": previous, "digest": digest}),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StateEffectRequest {
    pub sequence: u64,
    pub invocation_id: CommandInvocationId,
    pub command_id: String,
    pub deltas: Vec<ContextStateDelta>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StateEffectAck {
    pub invocation_id: CommandInvocationId,
    pub error: Option<String>,
}

#[cfg(test)]
mod tests;
