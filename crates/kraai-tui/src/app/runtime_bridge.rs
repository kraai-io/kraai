use crossbeam_channel::{Receiver, Sender, unbounded};
use kraai_runtime::{CreateSessionRequest, RuntimeError, RuntimeEvent, RuntimeHandle};
use kraai_types::SessionId;
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};
use tokio::sync::broadcast;

use super::auth::map_provider_auth_status;
use super::{RuntimeRequest, RuntimeResponse};

const HISTORY_PAGE: usize = 200;

#[derive(Debug)]
pub(super) enum RuntimeEventBridgeMessage {
    Event(RuntimeEvent),
    Lagged,
    StartupComplete(kraai_runtime::RuntimeResult<kraai_runtime::RuntimeStartupState>),
}

pub(super) fn spawn_event_bridge(runtime: RuntimeHandle) -> Receiver<RuntimeEventBridgeMessage> {
    let runtime_events = runtime.subscribe();
    let (event_tx, event_rx) = unbounded();

    std::thread::spawn(move || {
        let rt = match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(rt) => rt,
            Err(error) => {
                let _ = event_tx.send(RuntimeEventBridgeMessage::StartupComplete(Err(
                    RuntimeError::unavailable(format!("failed to create tokio runtime: {error}")),
                )));
                return;
            }
        };
        rt.block_on(forward_runtime_events(
            runtime_events,
            event_tx,
            async move { runtime.wait_for_startup().await },
        ));
    });

    event_rx
}

async fn forward_runtime_events(
    mut runtime_events: kraai_runtime::RuntimeEventReceiver,
    event_tx: Sender<RuntimeEventBridgeMessage>,
    startup: impl Future<Output = kraai_runtime::RuntimeResult<kraai_runtime::RuntimeStartupState>>,
) {
    let result = {
        tokio::pin!(startup);
        loop {
            tokio::select! {
                result = &mut startup => break result,
                event = runtime_events.recv() => {
                    if !forward_runtime_event(&event_tx, event) {
                        break Err(RuntimeError::unavailable("runtime event channel is closed"));
                    }
                }
            }
        }
    };
    if !drain_startup_events(&mut runtime_events, |event| {
        forward_runtime_event(&event_tx, event)
    }) {
        return;
    }
    if event_tx
        .send(RuntimeEventBridgeMessage::StartupComplete(result))
        .is_err()
    {
        return;
    }
    loop {
        if !forward_runtime_event(&event_tx, runtime_events.recv().await) {
            return;
        }
    }
}

fn drain_startup_events(
    runtime_events: &mut kraai_runtime::RuntimeEventReceiver,
    mut forward: impl FnMut(Result<RuntimeEvent, broadcast::error::RecvError>) -> bool,
) -> bool {
    let mut remaining = runtime_events.len();
    while remaining > 0 {
        let event = match runtime_events.try_recv() {
            Ok(event) => {
                remaining -= 1;
                Ok(event)
            }
            Err(broadcast::error::TryRecvError::Lagged(skipped)) => {
                remaining =
                    remaining.saturating_sub(usize::try_from(skipped).unwrap_or(usize::MAX));
                Err(broadcast::error::RecvError::Lagged(skipped))
            }
            Err(broadcast::error::TryRecvError::Empty | broadcast::error::TryRecvError::Closed) => {
                break;
            }
        };
        if !forward(event) {
            return false;
        }
    }
    true
}

fn forward_runtime_event(
    sender: &Sender<RuntimeEventBridgeMessage>,
    event: Result<RuntimeEvent, broadcast::error::RecvError>,
) -> bool {
    let message = match event {
        Ok(event) => RuntimeEventBridgeMessage::Event(event),
        Err(broadcast::error::RecvError::Lagged(_)) => RuntimeEventBridgeMessage::Lagged,
        Err(broadcast::error::RecvError::Closed) => return false,
    };
    sender.send(message).is_ok()
}

pub(super) fn spawn_runtime_bridge(
    runtime: RuntimeHandle,
) -> (Sender<RuntimeRequest>, Receiver<RuntimeResponse>) {
    let (runtime_tx, req_rx) = unbounded();
    let (res_tx, runtime_rx) = unbounded();
    let clipboard =
        super::clipboard_worker::ClipboardWorker::spawn(runtime.clone(), res_tx.clone());
    let model_save_ids = ModelSaveIds::default();
    let lanes = Lanes {
        queries: spawn_lane(runtime.clone(), res_tx.clone(), Arc::clone(&model_save_ids)),
        model_lists: spawn_lane(runtime.clone(), res_tx.clone(), Arc::clone(&model_save_ids)),
        cancels: spawn_lane(runtime.clone(), res_tx.clone(), Arc::clone(&model_save_ids)),
        commands: spawn_command_lane(runtime, res_tx, model_save_ids),
    };
    std::thread::spawn(move || route_requests(req_rx, &lanes, |id| clipboard.submit(id)));
    (runtime_tx, runtime_rx)
}

type ModelSaveIds = Arc<Mutex<HashMap<SessionId, u64>>>;

pub(super) struct Lanes {
    pub(super) queries: Sender<RuntimeRequest>,
    pub(super) model_lists: Sender<RuntimeRequest>,
    pub(super) cancels: Sender<RuntimeRequest>,
    pub(super) commands: Sender<RuntimeRequest>,
}

fn spawn_lane(
    runtime: RuntimeHandle,
    responses: Sender<RuntimeResponse>,
    model_save_ids: ModelSaveIds,
) -> Sender<RuntimeRequest> {
    let (lane, requests) = unbounded();
    std::thread::spawn(move || {
        let mut bridge = RequestBridge::new(runtime, model_save_ids);
        while let Ok(request) = requests.recv() {
            let _ = responses.send(bridge.dispatch(request));
        }
    });
    lane
}

fn spawn_command_lane(
    runtime: RuntimeHandle,
    responses: Sender<RuntimeResponse>,
    model_save_ids: ModelSaveIds,
) -> Sender<RuntimeRequest> {
    let (lane, requests) = unbounded();
    std::thread::spawn(move || {
        let mut bridge = RequestBridge::new(runtime.clone(), Arc::clone(&model_save_ids));
        let queues = SessionQueues::default();
        while let Ok(request) = requests.recv() {
            let Some(session_id) = ordered_session(&request).cloned() else {
                let _ = responses.send(bridge.dispatch(request));
                continue;
            };
            if let Some(queue) = lock(&queues).get_mut(&session_id) {
                queue.push_back(request);
                continue;
            }
            lock(&queues).insert(session_id.clone(), VecDeque::from([request]));
            let mut bridge = RequestBridge::new(runtime.clone(), Arc::clone(&model_save_ids));
            let queues = Arc::clone(&queues);
            let responses = responses.clone();
            std::thread::spawn(move || {
                while let Some(request) = next_request(&queues, &session_id) {
                    let _ = responses.send(bridge.dispatch(request));
                }
            });
        }
    });
    lane
}

type SessionQueues = Arc<Mutex<HashMap<SessionId, VecDeque<RuntimeRequest>>>>;

fn next_request(queues: &SessionQueues, session_id: &SessionId) -> Option<RuntimeRequest> {
    let mut queues = lock(queues);
    let request = queues.get_mut(session_id)?.pop_front();
    if request.is_none() {
        queues.remove(session_id);
    }
    request
}

fn ordered_session(request: &RuntimeRequest) -> Option<&SessionId> {
    let (RuntimeRequest::SetSessionProfile { session_id, .. }
    | RuntimeRequest::SetSessionModel { session_id, .. }
    | RuntimeRequest::SendMessage { session_id, .. }
    | RuntimeRequest::UndoLastUserMessage { session_id }
    | RuntimeRequest::DeleteSession { session_id }
    | RuntimeRequest::ApproveScript { session_id, .. }
    | RuntimeRequest::DenyScript { session_id, .. }) = request
    else {
        return None;
    };
    Some(session_id)
}

pub(super) fn route_requests(
    requests: Receiver<RuntimeRequest>,
    lanes: &Lanes,
    mut paste_image: impl FnMut(u64),
) {
    while let Ok(request) = requests.recv() {
        let lane = match request {
            RuntimeRequest::PasteImage { request_id } => {
                paste_image(request_id);
                continue;
            }
            RuntimeRequest::RefreshModelLists | RuntimeRequest::RefetchModelList { .. } => {
                &lanes.model_lists
            }
            RuntimeRequest::FinishStartupSync
            | RuntimeRequest::ListModels
            | RuntimeRequest::GetAgentProfileCatalog
            | RuntimeRequest::ListProviderDefinitions
            | RuntimeRequest::GetSettings
            | RuntimeRequest::GetHistoryPage { .. }
            | RuntimeRequest::GetSessionSnapshot { .. }
            | RuntimeRequest::ListSessions
            | RuntimeRequest::ListUserInputHistory { .. } => &lanes.queries,
            RuntimeRequest::GetProviderAuthStatuses
            | RuntimeRequest::GetMcpAuthStatuses
            | RuntimeRequest::StartMcpLogin { .. }
            | RuntimeRequest::CancelMcpLogin { .. }
            | RuntimeRequest::LogoutMcp { .. }
            | RuntimeRequest::StartProviderLogin { .. }
            | RuntimeRequest::CancelProviderLogin { .. }
            | RuntimeRequest::LogoutProvider { .. }
            | RuntimeRequest::CreateSession { .. }
            | RuntimeRequest::SetSessionProfile { .. }
            | RuntimeRequest::SetSessionModel { .. }
            | RuntimeRequest::SendMessage { .. }
            | RuntimeRequest::SaveSettings { .. }
            | RuntimeRequest::UndoLastUserMessage { .. }
            | RuntimeRequest::LoadSession { .. }
            | RuntimeRequest::CloseSession { .. }
            | RuntimeRequest::DeleteSession { .. }
            | RuntimeRequest::ApproveScript { .. }
            | RuntimeRequest::DenyScript { .. } => &lanes.commands,
            RuntimeRequest::CancelStream { .. } => &lanes.cancels,
        };
        if lane.send(request).is_err() {
            return;
        }
    }
}

struct RequestBridge {
    executor: kraai_runtime::RuntimeResult<tokio::runtime::Runtime>,
    runtime: RuntimeHandle,
    model_save_ids: ModelSaveIds,
}

impl RequestBridge {
    fn new(runtime: RuntimeHandle, model_save_ids: ModelSaveIds) -> Self {
        let executor = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|error| {
                RuntimeError::unavailable(format!("failed to create tokio runtime: {error}"))
            });
        Self {
            runtime,
            executor,
            model_save_ids,
        }
    }

    fn execute<'a, T, F>(
        &'a self,
        request: impl FnOnce(&'a RuntimeHandle) -> F,
    ) -> kraai_runtime::RuntimeResult<T>
    where
        F: Future<Output = kraai_runtime::RuntimeResult<T>>,
    {
        match &self.executor {
            Ok(executor) => executor.block_on(request(&self.runtime)),
            Err(error) => Err(error.clone()),
        }
    }

    fn dispatch(&mut self, req: RuntimeRequest) -> RuntimeResponse {
        match req {
            RuntimeRequest::FinishStartupSync => RuntimeResponse::StartupSyncComplete,
            RuntimeRequest::ListModels => {
                let result = self.execute(|runtime| runtime.list_models());
                RuntimeResponse::Models(result)
            }
            RuntimeRequest::RefreshModelLists => {
                let _ = self.execute(|runtime| runtime.refresh_model_lists());
                RuntimeResponse::ModelListsRefresh
            }
            RuntimeRequest::RefetchModelList { provider_id } => RuntimeResponse::ModelListRefetch(
                self.execute(|runtime| runtime.refetch_model_list(provider_id)),
            ),
            RuntimeRequest::GetAgentProfileCatalog => {
                let result = self.execute(|runtime| runtime.get_agent_profile_catalog(None));
                RuntimeResponse::AgentProfileCatalog(result)
            }
            RuntimeRequest::ListProviderDefinitions => {
                let result = self.execute(|runtime| runtime.list_provider_definitions());
                RuntimeResponse::ProviderDefinitions(result)
            }
            RuntimeRequest::GetSettings => {
                let result = self.execute(|runtime| runtime.get_settings());
                RuntimeResponse::Settings(result)
            }
            RuntimeRequest::GetProviderAuthStatuses => {
                let result = self
                    .execute(|runtime| runtime.get_provider_auth_statuses())
                    .map(|statuses| statuses.into_iter().map(map_provider_auth_status).collect());
                RuntimeResponse::ProviderAuthStatuses(result)
            }
            RuntimeRequest::GetMcpAuthStatuses => RuntimeResponse::McpAuthStatuses(
                self.execute(|runtime| runtime.get_mcp_auth_statuses()),
            ),
            RuntimeRequest::StartMcpLogin { server, request_id } => {
                let result = self.execute(|runtime| runtime.start_mcp_login(server.clone()));
                RuntimeResponse::StartMcpLogin {
                    server,
                    request_id,
                    result,
                }
            }
            RuntimeRequest::CancelMcpLogin { server } => RuntimeResponse::McpAuthStatus(
                self.execute(|runtime| runtime.cancel_mcp_login(server)),
            ),
            RuntimeRequest::LogoutMcp { server } => {
                RuntimeResponse::McpAuthStatus(self.execute(|runtime| runtime.logout_mcp(server)))
            }
            RuntimeRequest::StartProviderLogin {
                provider_type,
                method,
            } => RuntimeResponse::ProviderAuthStatus(
                self.execute(|runtime| runtime.start_provider_login(provider_type, method))
                    .map(map_provider_auth_status),
            ),
            RuntimeRequest::CancelProviderLogin { provider_type } => {
                RuntimeResponse::ProviderAuthStatus(
                    self.execute(|runtime| runtime.cancel_provider_login(provider_type))
                        .map(map_provider_auth_status),
                )
            }
            RuntimeRequest::LogoutProvider { provider_type } => {
                RuntimeResponse::ProviderAuthStatus(
                    self.execute(|runtime| runtime.logout_provider(provider_type))
                        .map(map_provider_auth_status),
                )
            }
            RuntimeRequest::SetSessionProfile {
                session_id,
                profile_id,
            } => {
                let result = self.execute(|runtime| {
                    runtime.set_session_profile(session_id.clone(), profile_id.clone())
                });
                RuntimeResponse::SetSessionProfile {
                    session_id,
                    profile_id,
                    result,
                }
            }
            RuntimeRequest::SetSessionModel {
                session_id,
                save_id,
                selection,
            } => {
                let result = self
                    .execute(|runtime| runtime.set_session_model(session_id.clone(), selection));
                if result.is_ok() {
                    lock(&self.model_save_ids).insert(session_id.clone(), save_id);
                }
                RuntimeResponse::SetSessionModel {
                    session_id,
                    save_id,
                    result,
                }
            }
            RuntimeRequest::CreateSession {
                creation_id,
                profile_id,
            } => {
                let result = self.execute(|runtime| {
                    runtime.create_session_with(CreateSessionRequest {
                        workspace_dir: None,
                        profile_id,
                    })
                });
                RuntimeResponse::CreateSession {
                    creation_id,
                    result,
                }
            }
            RuntimeRequest::SendMessage {
                session_id,
                message,
                model_id,
                provider_id,
                options,
                cancel,
            } => {
                let result = self.execute(|runtime| {
                    runtime.send_content_cancellable(
                        session_id.clone(),
                        message,
                        model_id,
                        provider_id,
                        options,
                        cancel,
                    )
                });
                RuntimeResponse::SendMessage { session_id, result }
            }
            RuntimeRequest::PasteImage { request_id } => {
                let result = Err(RuntimeError::unavailable(
                    "Clipboard request was not routed to its worker",
                ));
                RuntimeResponse::PasteImage { request_id, result }
            }
            RuntimeRequest::SaveSettings { settings } => {
                let result = self.execute(|runtime| runtime.save_settings(settings));
                RuntimeResponse::SaveSettings(result)
            }
            RuntimeRequest::GetHistoryPage { session_id, from } => {
                let result = self.execute(|runtime| {
                    runtime.get_history_page(session_id.clone(), Some(from.clone()), HISTORY_PAGE)
                });
                RuntimeResponse::HistoryPage { session_id, result }
            }
            RuntimeRequest::GetSessionSnapshot { session_id } => {
                let model_save_id = lock(&self.model_save_ids)
                    .get(&session_id)
                    .copied()
                    .unwrap_or(0);
                let result =
                    self.execute(|runtime| runtime.get_session_snapshot(session_id.clone()));
                RuntimeResponse::SessionSnapshot {
                    model_save_id,
                    session_id,
                    result: Box::new(result),
                }
            }
            RuntimeRequest::UndoLastUserMessage { session_id } => {
                let result =
                    self.execute(|runtime| runtime.undo_last_user_message(session_id.clone()));
                RuntimeResponse::UndoLastUserMessage { session_id, result }
            }
            RuntimeRequest::LoadSession {
                load_id,
                session_id,
            } => {
                let result = self.execute(|runtime| runtime.load_session(session_id.clone()));
                RuntimeResponse::LoadSession {
                    load_id,
                    session_id,
                    result,
                }
            }
            RuntimeRequest::CloseSession { session_id } => {
                let result = self.execute(|runtime| runtime.close_session(session_id));
                RuntimeResponse::CloseSession(result)
            }
            RuntimeRequest::ListSessions => {
                let result = self.execute(|runtime| runtime.list_sessions());
                RuntimeResponse::Sessions(result)
            }
            RuntimeRequest::ListUserInputHistory { limit } => {
                let result = self.execute(|runtime| runtime.list_user_input_history(limit));
                RuntimeResponse::UserInputHistory(result)
            }
            RuntimeRequest::DeleteSession { session_id } => {
                let result = self.execute(|runtime| runtime.delete_session(session_id.clone()));
                RuntimeResponse::DeleteSession { session_id, result }
            }
            RuntimeRequest::ApproveScript {
                session_id,
                execution_id,
            } => {
                let result = self.execute(|runtime| {
                    runtime.approve_script(session_id.clone(), execution_id.clone())
                });
                RuntimeResponse::ApproveScript {
                    session_id,
                    execution_id,
                    result,
                }
            }
            RuntimeRequest::DenyScript {
                session_id,
                execution_id,
            } => {
                let result = self.execute(|runtime| {
                    runtime.deny_script(session_id.clone(), execution_id.clone())
                });
                RuntimeResponse::DenyScript {
                    session_id,
                    execution_id,
                    result,
                }
            }
            RuntimeRequest::CancelStream { session_id } => {
                let result = self.execute(|runtime| runtime.cancel_stream(session_id));
                RuntimeResponse::CancelStream(result)
            }
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(test)]
mod tests;
