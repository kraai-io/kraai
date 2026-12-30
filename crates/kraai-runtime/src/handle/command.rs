use std::collections::HashMap;

use futures::future::BoxFuture;
use kraai_execution_types::{ImageAttachment, ScriptExecutionId};
use kraai_provider_core::ProviderDefinition;
use kraai_types::{
    MessageContent, MessageId, ModelId, ModelOptionValues, ModelSelection, ProviderId, SessionId,
};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::value::to_raw_value;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use super::RuntimeHandle;
use crate::shared::WireResponse;
use crate::{
    AgentProfileCatalog, AgentProfilesState, CreateSessionRequest, HistoryPage, LoginMethod,
    McpAuthStatus, McpConfig, Model, PendingScriptInfo, ProviderAuthStatus, RuntimeError,
    RuntimeResult, Session, SessionContextUsage, SessionSnapshot, SettingsDocument,
    SubmitMessageOutcome, WorkspaceState,
};

pub(crate) struct Call {
    pub(crate) request: Request,
    pub(crate) complete: Box<dyn FnOnce(WireResponse) + Send>,
    pub(crate) cancel: Option<CancellationToken>,
}

impl Call {
    fn new<T: DeserializeOwned + Send + 'static>(
        request: Request,
        response: oneshot::Sender<RuntimeResult<T>>,
        cancel: Option<CancellationToken>,
    ) -> Self {
        Self {
            request,
            complete: Box::new(move |result| {
                let result = result.and_then(|value| {
                    serde_json::from_str(value.get()).map_err(RuntimeError::internal)
                });
                let _ = response.send(result);
            }),
            cancel,
        }
    }
}

type Reply = BoxFuture<'static, WireResponse>;

fn response_channel<T: Serialize + Send + 'static>() -> (oneshot::Sender<RuntimeResult<T>>, Reply) {
    let (response, result) = oneshot::channel::<RuntimeResult<T>>();
    let reply = Box::pin(async move {
        let value = result
            .await
            .map_err(|_error| RuntimeHandle::response_channel_closed())??;
        to_raw_value(&value).map_err(RuntimeError::internal)
    });
    (response, reply)
}

macro_rules! commands {
    (@option) => { None };
    (@option $value:ident) => { Some($value) };
    ($(
        $variant:ident {
            $(@$session:ident $(,)?)?
            $($field:ident: $ty:ty),* $(,)?
        } $([$cancel:ident])? -> $reply:ty;
    )*) => {
        pub(crate) enum Command {
            $(
                $variant {
                    $($session: SessionId,)?
                    $($field: $ty,)*
                    $($cancel: CancellationToken,)?
                    response: oneshot::Sender<RuntimeResult<$reply>>,
                },
            )*
            LoadConfig,
            Shutdown { response: Option<oneshot::Sender<RuntimeResult<()>>> },
        }

        #[derive(Serialize, Deserialize)]
        pub(crate) enum Request {
            $(
                $variant {
                    $($session: SessionId,)?
                    $($field: $ty,)*
                },
            )*
        }

        impl Command {
            pub(crate) fn into_call(self) -> Option<Call> {
                match self {
                    $(
                        Self::$variant { $($session,)? $($field,)* $($cancel,)? response } => {
                            Some(Call::new(
                                Request::$variant { $($session,)? $($field,)* },
                                response,
                                commands!(@option $($cancel)?),
                            ))
                        }
                    )*
                    Self::LoadConfig | Self::Shutdown { .. } => None,
                }
            }
        }

        impl Request {
            pub(crate) fn into_command(self, cancel: CancellationToken) -> (Command, Reply) {
                match self {
                    $(
                        Self::$variant { $($session,)? $($field,)* } => {
                            let (response, reply) = response_channel();
                            let command = Command::$variant {
                                $($session,)?
                                $($field,)*
                                $($cancel: cancel,)?
                                response,
                            };
                            (command, reply)
                        }
                    )*
                }
            }

            pub(crate) fn session_id(&self) -> Option<&SessionId> {
                match self {
                    $(
                        Self::$variant { $($session,)? .. } => commands!(@option $($session)?),
                    )*
                }
            }
        }
    };
}

commands! {
    GetMcpAuthStatuses {} -> Vec<McpAuthStatus>;
    StartMcpLogin { server: String } -> McpAuthStatus;
    CancelMcpLogin { server: String } -> McpAuthStatus;
    LogoutMcp { server: String } -> McpAuthStatus;
    ListModels {} -> HashMap<String, Vec<Model>>;
    RefreshModelLists {} -> ();
    RefetchModelList { provider_id: ProviderId } -> ();
    LoadModelList { provider_id: ProviderId } -> ();
    ListProviderDefinitions {} -> Vec<ProviderDefinition>;
    GetSettings {} -> SettingsDocument;
    ListAgentProfiles { @session_id } -> AgentProfilesState;
    GetAgentProfileCatalog { workspace_dir: Option<String> } -> AgentProfileCatalog;
    SetSessionProfile { @session_id, profile_id: String } -> ();
    SaveSettings { settings: SettingsDocument } -> ();
    CreateSession { request: CreateSessionRequest } -> SessionId;
    SendMessage {
        @session_id,
        message: MessageContent,
        model_id: ModelId,
        provider_id: ProviderId,
        options: ModelOptionValues,
        queue: bool,
    } [cancel] -> SubmitMessageOutcome;
    ImportImage { bytes: Vec<u8> } -> ImageAttachment;
    ReadImage { image: ImageAttachment } -> Vec<u8>;
    LoadSession { @session_id } -> bool;
    CloseSession { @session_id } -> ();
    ListSessions {} -> Vec<Session>;
    ListUserInputHistory { limit: usize } -> Vec<String>;
    DeleteSession { @session_id } -> ();
    GetWorkspaceState { @session_id } -> Option<WorkspaceState>;
    SetWorkspaceDir { @session_id, workspace_dir: String } -> ();
    GetTip { @session_id } -> Option<String>;
    UndoLastUserMessage { @session_id } -> Option<MessageContent>;
    CompactSession { @session_id, selection: ModelSelection } -> bool;
    ForkSession { @session_id, workspace_dir: String } -> SessionId;
    GetHistoryPage { @session_id, from: Option<MessageId>, limit: usize } -> HistoryPage;
    GetSessionSnapshot { @session_id } -> SessionSnapshot;
    GetSessionContextUsage { @session_id } -> Option<SessionContextUsage>;
    GetSessionModel { @session_id } -> Option<ModelSelection>;
    SetSessionModel { @session_id, selection: ModelSelection } -> ();
    SetSessionMcpServers { @session_id, config: McpConfig } -> ();
    GetPendingScript { @session_id } -> Option<PendingScriptInfo>;
    ApproveScript { @session_id, execution_id: ScriptExecutionId } -> ();
    DenyScript { @session_id, execution_id: ScriptExecutionId } -> ();
    CancelStream { @session_id } -> bool;
    CancelTurn { @session_id } -> bool;
    GetProviderAuthStatuses {} -> Vec<ProviderAuthStatus>;
    StartProviderLogin { provider_type: String, method: LoginMethod } -> ProviderAuthStatus;
    CancelProviderLogin { provider_type: String } -> ProviderAuthStatus;
    LogoutProvider { provider_type: String } -> ProviderAuthStatus;
}

#[cfg(test)]
mod tests;
