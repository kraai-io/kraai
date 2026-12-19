use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use kraai_execution_types::{CommandInvocationId, ScriptExecutionId};

use crate::MessageId;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", tag = "kind")]
pub enum OpenFileScope {
    Workspace { root: PathBuf },
    Host,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", tag = "kind")]
pub enum ContextStateMutation {
    OpenFile {
        path: PathBuf,
        scope: OpenFileScope,
    },
    CloseFile {
        path: PathBuf,
        reason: Option<String>,
    },
    EditFile {
        path: PathBuf,
        previous: Option<String>,
        digest: String,
    },
    FailEdit {
        path: PathBuf,
    },
    ShowFile {
        path: PathBuf,
        digest: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", tag = "kind")]
pub enum ContextStateEventSource {
    Command {
        execution_id: ScriptExecutionId,
        sequence: u64,
        invocation_id: CommandInvocationId,
        command_id: String,
    },
    Runtime {
        component: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextStateEvent {
    pub id: String,
    pub source: ContextStateEventSource,
    pub mutations: Vec<ContextStateMutation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_id: Option<MessageId>,
}

#[cfg(test)]
mod tests;
