use super::super::*;
use super::common::{cleanup_dir, test_manager};
use super::file_context::{Build, build_with, file_contexts, say};
use kraai_execution_types::{CommandInvocationId, ScriptExecutionId};
use kraai_persistence::{
    CacheObservation, ContextEntry, ContextRefresh, ContextStateDocument, ModelLayout, ReplyUsage,
    SavedRefresh,
};
use kraai_types::{ContextStateEvent, ContextStateMutation, OpenFileScope};
use std::sync::atomic::{AtomicUsize, Ordering};

/// Opens a file between loading the context and saving each refresh, as a script finishing on
/// another task can.
struct PinsDuringRefresh {
    inner: Arc<dyn ContextStateStore>,
    path: PathBuf,
    remaining: AtomicUsize,
}

#[async_trait::async_trait]
impl ContextStateStore for PinsDuringRefresh {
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
        revertible: &HashSet<MessageId>,
    ) -> Result<Option<SavedRefresh>> {
        if self
            .remaining
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
                left.checked_sub(1)
            })
            .is_ok()
        {
            self.inner
                .append_runtime(
                    session_id,
                    "test",
                    vec![ContextStateMutation::OpenFile {
                        path: self.path.clone(),
                        scope: OpenFileScope::Host,
                    }],
                )
                .await?;
        }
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

    async fn revert_messages(&self, session_id: &SessionId, messages: &[MessageId]) -> Result<()> {
        self.inner.revert_messages(session_id, messages).await
    }

    async fn delete(&self, session_id: &SessionId) -> Result<()> {
        self.inner.delete(session_id).await
    }
}

async fn opening_manager(opens: usize) -> (AgentManager, PathBuf, PathBuf) {
    let (mut manager, root) = test_manager().await;
    let path = root.join("late.txt");
    tokio::fs::write(&path, "late contents\n").await.unwrap();
    manager.context_state_store = Arc::new(PinsDuringRefresh {
        inner: manager.context_state_store.clone(),
        path: path.clone(),
        remaining: AtomicUsize::new(opens),
    });
    (manager, root, path)
}

#[tokio::test]
async fn a_refresh_that_lost_a_race_reloads_and_shows_the_new_open_file() {
    let (manager, root, path) = opening_manager(1).await;
    let session = manager.create_session().await.unwrap();
    say(&manager, &session, ChatRole::User, "task").await;
    let built = build_with(&manager, &session, Build::default()).await;
    let shown = file_contexts(&built.request);
    assert_eq!(shown.len(), 1);
    assert!(shown[0].contains("1|late contents"));
    let stored = manager.context_state_store.load(&session).await.unwrap();
    assert_eq!(stored.generation, built.saved.generation);
    assert!(stored.open_files().iter().any(|file| file.path == path));
    assert_eq!(stored.entries.len(), 1);
    cleanup_dir(root).await;
}

#[tokio::test]
async fn a_refresh_that_keeps_losing_fails_with_a_conflict_and_saves_nothing() {
    let (manager, root, _) = opening_manager(usize::MAX).await;
    let session = manager.create_session().await.unwrap();
    say(&manager, &session, ChatRole::User, "task").await;
    let tip = manager.get_tip(&session).await.unwrap().unwrap();
    let provider = ProviderId::new("mock");
    let model = ModelId::new("mock-model");
    let history = manager
        .get_model_history(&session, &tip, (&provider, &model), Some("mock"), false)
        .await
        .unwrap();
    let error = manager
        .build_model_context(
            &session,
            history,
            &prompts::TurnSystemPrompt {
                prefix: "instructions".into(),
                instructions: Vec::new(),
                discovery_warnings: Vec::new(),
                workspace_dir: PathBuf::new(),
            },
            None,
            None,
            crate::manager::model_context::ModelTarget {
                selection: &kraai_types::ModelSelection {
                    provider_id: provider.clone(),
                    model_id: model.clone(),
                    options: Default::default(),
                },
                providers: &manager.cloned_provider_manager(),
            },
        )
        .await
        .err()
        .expect("the refresh never saves");
    assert_eq!(
        error.domain().map(kraai_execution_types::DomainError::kind),
        Some(kraai_execution_types::DomainErrorKind::Conflict)
    );
    let stored = manager.context_state_store.load(&session).await.unwrap();
    assert!(stored.entries.is_empty());
    assert!(stored.layouts(&provider, &model).is_none());
    cleanup_dir(root).await;
}
