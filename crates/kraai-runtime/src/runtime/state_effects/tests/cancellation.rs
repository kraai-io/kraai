use super::*;

use color_eyre::Result;
use kraai_persistence::{
    CacheObservation, ContextEntry, ContextRefresh, ContextStateDocument, ModelLayout, ReplyUsage,
    SavedRefresh, SqliteContextStateStore,
};
use kraai_test_support::hang_guard;
use kraai_types::ContextStateEvent;
use kraai_types::{ModelId, ProviderId};

struct PausedContextStore {
    inner: SqliteContextStateStore,
    entered: tokio::sync::Notify,
    release: tokio::sync::Notify,
}

#[async_trait::async_trait]
impl ContextStateStore for PausedContextStore {
    async fn load(&self, session_id: &SessionId) -> Result<ContextStateDocument> {
        self.inner.load(session_id).await
    }

    async fn reread_context(
        &self,
        session_id: &SessionId,
    ) -> Result<kraai_persistence::RereadContext> {
        self.inner.reread_context(session_id).await
    }

    async fn append_command(
        &self,
        session_id: &SessionId,
        execution_id: &ScriptExecutionId,
        sequence: u64,
        invocation_id: &CommandInvocationId,
        command_id: &str,
        mutations: Vec<ContextStateMutation>,
    ) -> Result<Option<ContextStateEvent>> {
        self.entered.notify_one();
        self.release.notified().await;
        self.inner
            .append_command(
                session_id,
                execution_id,
                sequence,
                invocation_id,
                command_id,
                mutations,
            )
            .await
    }

    async fn append_runtime(
        &self,
        session_id: &SessionId,
        component: &str,
        mutations: Vec<ContextStateMutation>,
    ) -> Result<Option<ContextStateEvent>> {
        self.inner
            .append_runtime(session_id, component, mutations)
            .await
    }

    async fn save_refresh(
        &self,
        session_id: &SessionId,
        generation: u64,
        refresh: ContextRefresh,
        revertible: &std::collections::HashSet<kraai_types::MessageId>,
    ) -> Result<Option<SavedRefresh>> {
        self.inner
            .save_refresh(session_id, generation, refresh, revertible)
            .await
    }

    async fn save_compacted(
        &self,
        session_id: &SessionId,
        generation: u64,
        entries: Vec<ContextEntry>,
    ) -> Result<Option<u64>> {
        self.inner
            .save_compacted(session_id, generation, entries)
            .await
    }

    async fn record_sent(
        &self,
        session_id: &SessionId,
        generation: u64,
        layout: ModelLayout,
    ) -> Result<bool> {
        self.inner.record_sent(session_id, generation, layout).await
    }

    async fn cache_observation(
        &self,
        provider_id: &ProviderId,
        model_id: &ModelId,
    ) -> Result<Option<CacheObservation>> {
        self.inner.cache_observation(provider_id, model_id).await
    }

    async fn record_reply(
        &self,
        session_id: &SessionId,
        reply: &ReplyUsage,
    ) -> Result<Option<CacheObservation>> {
        self.inner.record_reply(session_id, reply).await
    }

    async fn revert_messages(
        &self,
        session_id: &SessionId,
        messages: &[kraai_types::MessageId],
    ) -> Result<()> {
        self.inner.revert_messages(session_id, messages).await
    }

    async fn delete(&self, session_id: &SessionId) -> Result<()> {
        self.inner.delete(session_id).await
    }
}

#[tokio::test]
async fn cancelled_unpolled_effect_commit_keeps_session_and_shutdown_ownership() {
    let directory = std::env::temp_dir().join(format!("kraai-state-effects-{}", Ulid::generate()));
    tokio::fs::create_dir_all(&directory).await.unwrap();
    let store = Arc::new(PausedContextStore {
        inner: SqliteContextStateStore::new(&directory),
        entered: tokio::sync::Notify::new(),
        release: tokio::sync::Notify::new(),
    });
    let tasks = super::super::super::stream_tasks::StreamTasks::default();
    let barrier = Arc::new(tokio::sync::RwLock::new(()));
    let session = SessionId::new("session");
    let handler = DurableStateEffects {
        execution_id: ScriptExecutionId::new(Ulid::generate()),
        session_id: session.clone(),
        workspace_root: PathBuf::from("/workspace"),
        effective_capabilities: SandboxCapabilities::new([SandboxCapability::WorkspaceRead]),
        store: store.clone(),
        barrier: barrier.clone(),
        session_task: Arc::new(tasks.session_token(&session)),
    };
    let request = open_request("/workspace/source.rs");
    {
        let mut applying = handler.apply(&request);
        assert!(futures::poll!(&mut applying).is_pending());
    }
    drop(handler);
    let entered = store.entered.notified();
    tokio::pin!(entered);
    assert!(futures::poll!(&mut entered).is_pending());
    let drain = tasks.wait_session(&session);
    tokio::pin!(drain);
    assert!(futures::poll!(&mut drain).is_pending());
    tasks.close();
    let all = tasks.wait();
    tokio::pin!(all);
    assert!(futures::poll!(&mut all).is_pending());
    assert!(barrier.try_write().is_err());
    entered.await;
    assert!(futures::poll!(&mut drain).is_pending());
    assert!(futures::poll!(&mut all).is_pending());
    store.release.notify_one();
    hang_guard(drain).await.unwrap();
    all.await;
    drop(barrier.write().await);
    let reopened = SqliteContextStateStore::new(&directory);
    let events = reopened.list(&SessionId::new("session")).await.unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(
        events.first().unwrap().mutations,
        vec![ContextStateMutation::OpenFile {
            path: PathBuf::from("/workspace/source.rs"),
            scope: OpenFileScope::Workspace {
                root: PathBuf::from("/workspace")
            },
        }]
    );
    tokio::fs::remove_dir_all(directory).await.unwrap();
}
