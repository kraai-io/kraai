use super::*;
use crate::{Persistence, SessionStore};
use kraai_execution_types::DomainErrorKind;

struct Clients {
    _directory: tempfile::TempDir,
    root: PathBuf,
    session: SessionId,
    owner: Persistence,
    observer: Persistence,
}

impl Clients {
    async fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().to_path_buf();
        let owner = client(&root).await;
        let observer = client(&root).await;
        let session = crate::tests::session("session");
        owner.sessions().save(&session).await.unwrap();
        owner.sessions().claim_turn(&session.id).await.unwrap();
        Self {
            _directory: directory,
            root,
            session: session.id,
            owner,
            observer,
        }
    }

    /// Ends the lease without waiting for it to run out.
    fn expire_lease(&self) {
        rusqlite::Connection::open(self.root.join("kraai.sqlite3"))
            .unwrap()
            .execute(
                "UPDATE sessions SET lease_expires_at = 0 WHERE id = ?1",
                [self.session.as_str()],
            )
            .unwrap();
    }

    fn texts(&self) -> Vec<String> {
        rusqlite::Connection::open(self.root.join("kraai.sqlite3"))
            .unwrap()
            .prepare("SELECT text FROM context_texts ORDER BY id")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    async fn revision(&self) -> i64 {
        self.owner
            .sessions()
            .observe(&self.session)
            .await
            .unwrap()
            .unwrap()
            .revision
    }
}

async fn client(root: &Path) -> Persistence {
    Persistence::open_with_turn_lease(root, kraai_test_support::OUTLIVES_ANY_TEST)
        .await
        .unwrap()
}

fn texts(entries: &[ContextEntry]) -> Vec<&str> {
    entries.iter().map(|entry| entry.text.as_str()).collect()
}

fn pending(latest: &str, item: u64) -> ContextRefresh {
    ContextRefresh {
        entries: vec![file_entry(
            Path::new("/a"),
            "e",
            ContextEntryState::Current,
            latest,
        )],
        pending: Some(model_layout("model", latest, item)),
        ..ContextRefresh::default()
    }
}

fn assert_conflict(result: Result<impl std::fmt::Debug>) {
    let error = result.unwrap_err();
    let domain = error
        .downcast_ref::<DomainError>()
        .unwrap_or_else(|| panic!("expected a conflict, got {error:#}"));
    assert_eq!(domain.kind(), DomainErrorKind::Conflict);
}

#[tokio::test]
async fn of_two_saves_from_one_load_only_one_commits() {
    let clients = Clients::new().await;
    let store = clients.owner.context();
    let session = &clients.session;
    let loaded = store.load(session).await.unwrap().generation;
    let none = HashSet::new();
    let (first, second) = tokio::join!(
        store.save_refresh(session, loaded, pending("first", 1), &none),
        store.save_refresh(session, loaded, pending("second", 2), &none),
    );
    let (first, second) = (first.unwrap(), second.unwrap());
    let saved = match (first, second) {
        (Some(saved), None) | (None, Some(saved)) => saved,
        other => panic!("exactly one save should commit: {other:?}"),
    };
    assert_eq!(saved.generation, loaded.saturating_add(1));
    let stored = store.load(session).await.unwrap();
    assert_eq!(stored.entries, saved.entries);
    assert_eq!(clients.texts(), texts(&saved.entries));
    let layouts = stored
        .layouts(&ProviderId::new("provider"), &ModelId::new("model"))
        .unwrap();
    assert_eq!(
        layouts.pending.as_ref().map(|layout| layout.generation),
        Some(saved.generation)
    );
    assert_eq!(
        layouts
            .pending
            .as_ref()
            .map(|layout| layout.latest.as_str()),
        texts(&saved.entries).first().copied()
    );
}

#[tokio::test]
async fn compaction_prepared_before_a_newer_refresh_writes_nothing() {
    let clients = Clients::new().await;
    let store = clients.owner.context();
    let session = &clients.session;
    let none = HashSet::new();
    let prepared = store
        .save_refresh(session, 0, pending("prepared", 1), &none)
        .await
        .unwrap()
        .unwrap();
    let newer = store
        .save_refresh(session, prepared.generation, pending("newer", 2), &none)
        .await
        .unwrap()
        .unwrap();
    assert!(
        !store
            .save_compacted(
                session,
                prepared.generation,
                prepared.entries.clone(),
                model_layout("model", "compacted", 3),
            )
            .await
            .unwrap()
    );
    store
        .mark_submitted(
            session,
            &ProviderId::new("provider"),
            &ModelId::new("model"),
            prepared.generation,
        )
        .await
        .unwrap();
    let stored = store.load(session).await.unwrap();
    assert_eq!(stored.generation, newer.generation);
    assert_eq!(stored.entries, newer.entries);
    assert_eq!(clients.texts(), ["newer"]);
    let layouts = stored
        .layouts(&ProviderId::new("provider"), &ModelId::new("model"))
        .unwrap();
    assert!(layouts.submitted.is_none());
    assert!(
        layouts
            .pending
            .as_ref()
            .is_some_and(|layout| layout.items == [2])
    );

    store
        .append_runtime(session, "test", vec![open_file("/b", OpenFileScope::Host)])
        .await
        .unwrap();
    store
        .mark_submitted(
            session,
            &ProviderId::new("provider"),
            &ModelId::new("model"),
            newer.generation,
        )
        .await
        .unwrap();
    assert!(
        store
            .load(session)
            .await
            .unwrap()
            .layouts(&ProviderId::new("provider"), &ModelId::new("model"))
            .unwrap()
            .submitted
            .is_none()
    );
}

#[tokio::test]
async fn observers_read_an_owned_session_without_writing_to_it() {
    let clients = Clients::new().await;
    let (owner, observer) = (clients.owner.context(), clients.observer.context());
    let session = &clients.session;
    let none = HashSet::new();
    let saved = owner
        .save_refresh(session, 0, pending("v0", 1), &none)
        .await
        .unwrap()
        .unwrap();
    let revision = clients.revision().await;
    let seen = observer.load(session).await.unwrap();
    assert_eq!(seen.generation, saved.generation);
    assert_eq!(seen.entries, saved.entries);
    assert_eq!(clients.revision().await, revision);

    assert_conflict(
        observer
            .save_refresh(session, saved.generation, pending("observer", 9), &none)
            .await,
    );
    assert_conflict(
        observer
            .save_compacted(
                session,
                saved.generation,
                vec![],
                model_layout("model", "observer", 9),
            )
            .await,
    );
    assert_conflict(
        observer
            .mark_submitted(
                session,
                &ProviderId::new("provider"),
                &ModelId::new("model"),
                saved.generation,
            )
            .await,
    );
    assert_conflict(
        observer
            .append_runtime(session, "test", vec![open_file("/b", OpenFileScope::Host)])
            .await,
    );
    assert_conflict(
        observer
            .revert_messages(session, &[MessageId::new("v0")])
            .await,
    );
    assert_eq!(clients.revision().await, revision);
    assert_eq!(owner.load(session).await.unwrap().entries, saved.entries);

    let versions = 20;
    let refreshes = async {
        let mut generation = saved.generation;
        for version in 1..=versions {
            let refresh = ContextRefresh {
                entries: vec![
                    file_entry(
                        Path::new("/a"),
                        "e",
                        ContextEntryState::Current,
                        &format!("a{version}"),
                    ),
                    file_entry(
                        Path::new("/b"),
                        "e",
                        ContextEntryState::Current,
                        &format!("b{version}"),
                    ),
                ],
                ..pending("v", version)
            };
            generation = owner
                .save_refresh(session, generation, refresh, &none)
                .await
                .unwrap()
                .unwrap()
                .generation;
        }
    };
    let reads = async {
        let mut seen = Vec::new();
        for _ in 0..versions {
            let document = observer.load(session).await.unwrap();
            let shown = texts(&document.entries)
                .iter()
                .map(|text| text.trim_start_matches(['a', 'b']).to_string())
                .collect::<Vec<_>>();
            seen.push((document.generation, shown));
            tokio::task::yield_now().await;
        }
        seen
    };
    let ((), seen) = tokio::join!(refreshes, reads);
    for (generation, shown) in seen {
        let version = generation.saturating_sub(saved.generation);
        if version == 0 {
            assert_eq!(shown, ["v0"]);
        } else {
            assert_eq!(shown, [version.to_string(), version.to_string()]);
        }
    }
}

#[tokio::test]
async fn heartbeats_do_not_invalidate_a_loaded_generation() {
    let clients = Clients::new().await;
    let store = clients.owner.context();
    let session = &clients.session;
    let loaded = store.load(session).await.unwrap().generation;
    let revision = clients.revision().await;
    for _ in 0..3 {
        clients.owner.sessions().renew_turn(session).await.unwrap();
    }
    assert_eq!(clients.revision().await, revision);
    assert_eq!(store.load(session).await.unwrap().generation, loaded);
    let saved = store
        .save_refresh(
            session,
            loaded,
            pending("after-heartbeat", 1),
            &HashSet::new(),
        )
        .await
        .unwrap()
        .unwrap();
    clients.owner.sessions().renew_turn(session).await.unwrap();
    store
        .mark_submitted(
            session,
            &ProviderId::new("provider"),
            &ModelId::new("model"),
            saved.generation,
        )
        .await
        .unwrap();
    let layouts = store.load(session).await.unwrap();
    let layouts = layouts
        .layouts(&ProviderId::new("provider"), &ModelId::new("model"))
        .unwrap();
    assert!(layouts.pending.is_none());
    assert!(
        layouts
            .submitted
            .as_ref()
            .is_some_and(|layout| layout.generation == saved.generation)
    );
}

#[tokio::test]
async fn an_expired_owner_cannot_commit_after_another_client_takes_over() {
    let clients = Clients::new().await;
    let (old, new) = (clients.owner.context(), clients.observer.context());
    let session = &clients.session;
    let none = HashSet::new();
    let first = old
        .save_refresh(session, 0, pending("old-owner", 1), &none)
        .await
        .unwrap()
        .unwrap();

    clients.expire_lease();
    clients
        .observer
        .sessions()
        .claim_turn(session)
        .await
        .unwrap();
    let loaded = new.load(session).await.unwrap();
    assert_eq!(loaded.generation, first.generation);
    let taken = new
        .save_refresh(session, loaded.generation, pending("new-owner", 2), &none)
        .await
        .unwrap()
        .unwrap();

    for generation in [first.generation, taken.generation] {
        assert_conflict(
            old.save_refresh(session, generation, pending("stale", 3), &none)
                .await,
        );
        assert_conflict(
            old.save_compacted(
                session,
                generation,
                first.entries.clone(),
                model_layout("model", "stale", 3),
            )
            .await,
        );
        assert_conflict(
            old.mark_submitted(
                session,
                &ProviderId::new("provider"),
                &ModelId::new("model"),
                generation,
            )
            .await,
        );
    }
    assert_conflict(
        old.append_runtime(session, "test", vec![open_file("/b", OpenFileScope::Host)])
            .await,
    );
    assert_conflict(
        old.revert_messages(session, &[MessageId::new("new-owner")])
            .await,
    );
    assert_conflict(clients.owner.sessions().renew_turn(session).await);
    assert!(
        !clients
            .owner
            .sessions()
            .release_turn(session)
            .await
            .unwrap()
    );
    assert_eq!(clients.texts(), ["new-owner"]);
    assert_eq!(new.load(session).await.unwrap().entries, taken.entries);

    new.mark_submitted(
        session,
        &ProviderId::new("provider"),
        &ModelId::new("model"),
        taken.generation,
    )
    .await
    .unwrap();
    assert!(
        new.save_compacted(
            session,
            taken.generation,
            taken.entries.clone(),
            model_layout("model", "compacted", 4),
        )
        .await
        .unwrap()
    );
    let after = new.load(session).await.unwrap();
    assert_eq!(after.entries, taken.entries);
    assert!(
        after
            .layouts(&ProviderId::new("provider"), &ModelId::new("model"))
            .unwrap()
            .submitted
            .as_ref()
            .is_some_and(|layout| layout.items == [4] && layout.generation == after.generation)
    );
    assert!(
        clients
            .observer
            .sessions()
            .owns_turn(session)
            .await
            .unwrap()
    );
}
