use kraai_types::SessionId;
use std::sync::Arc;

use super::by_session::BySession;

use tokio::task::JoinHandle;
use tokio_util::task::TaskTracker;
use tokio_util::task::task_tracker::TaskTrackerToken;

#[derive(Clone)]
pub(super) struct SessionTaskToken {
    _all: TaskTrackerToken,
    _session: TaskTrackerToken,
    _auxiliary: Option<TaskTrackerToken>,
    trackers: Arc<Trackers>,
}

#[derive(Default)]
pub(super) struct StreamTasks {
    all: TaskTracker,
    sessions: BySession<Trackers>,
}

#[derive(Default)]
struct Trackers {
    session: TaskTracker,
    auxiliary: TaskTracker,
}

impl StreamTasks {
    pub(super) fn spawn<F>(&self, session_id: &SessionId, future: F) -> JoinHandle<F::Output>
    where
        F: Future + Send + 'static,
        F::Output: Send + 'static,
    {
        let token = self.session_token(session_id);
        tokio::spawn(async move {
            let _token = token;
            future.await
        })
    }

    pub(super) fn session_token(&self, session_id: &SessionId) -> SessionTaskToken {
        let trackers = self.sessions.get_or_create(session_id);
        SessionTaskToken {
            _all: self.all.token(),
            _session: trackers.session.token(),
            _auxiliary: None,
            trackers,
        }
    }

    pub(super) fn auxiliary_token(&self, session_id: &SessionId) -> SessionTaskToken {
        let mut token = self.session_token(session_id);
        token._auxiliary = Some(token.trackers.auxiliary.token());
        token
    }

    pub(super) async fn wait_session(&self, session_id: &SessionId) {
        if let Some(trackers) = self.sessions.get(session_id) {
            trackers.session.close();
            trackers.session.wait().await;
        }
    }

    pub(super) async fn wait_auxiliary_session(&self, session_id: &SessionId) {
        if let Some(trackers) = self.sessions.get(session_id) {
            trackers.auxiliary.close();
            trackers.auxiliary.wait().await;
        }
    }

    pub(super) fn close(&self) {
        self.all.close();
    }

    pub(super) async fn wait(&self) {
        self.all.wait().await;
    }

    #[cfg(test)]
    pub(super) fn is_empty(&self) -> bool {
        self.all.is_empty()
    }
}

#[cfg(test)]
mod tests;
