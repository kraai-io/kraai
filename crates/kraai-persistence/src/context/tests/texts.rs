use super::*;
use crate::SessionStore;

struct Fixture {
    root: PathBuf,
    session: SessionId,
    store: SqliteContextStateStore,
}

impl Fixture {
    async fn new() -> Self {
        let root = std::env::temp_dir().join(format!("context-texts-{}", Ulid::generate()));
        fs::create_dir(&root).await.unwrap();
        let session = SessionId::new("session");
        let store = SqliteContextStateStore::new(&root);
        store
            .append_runtime(
                &session,
                "test",
                vec![ContextStateMutation::OpenFile {
                    path: root.join("a"),
                    scope: OpenFileScope::Host,
                }],
            )
            .await
            .unwrap();
        let connection = rusqlite::Connection::open(root.join("kraai.sqlite3")).unwrap();
        connection
            .execute_batch(
                "CREATE TABLE text_writes(id INTEGER, change TEXT);
                 CREATE TRIGGER text_inserted AFTER INSERT ON context_texts
                 BEGIN INSERT INTO text_writes VALUES (new.id, 'insert'); END;
                 CREATE TRIGGER text_updated AFTER UPDATE ON context_texts
                 BEGIN INSERT INTO text_writes VALUES (new.id, 'update'); END;
                 CREATE TRIGGER text_deleted AFTER DELETE ON context_texts
                 BEGIN INSERT INTO text_writes VALUES (old.id, 'delete'); END;",
            )
            .unwrap();
        Self {
            root,
            session,
            store,
        }
    }

    async fn save(&self, entries: Vec<ContextEntry>) -> Result<Vec<ContextEntry>> {
        let saved = self
            .store
            .save_refresh(
                &self.session,
                generation(&self.store, &self.session).await,
                refresh(entries, vec![]),
                &HashSet::new(),
            )
            .await?;
        Ok(saved.expect("the generation was just loaded").entries)
    }

    /// Text rows written or deleted since the last call, then the ids of every stored text.
    fn changes(&self) -> (Vec<(i64, String)>, Vec<i64>) {
        let connection = rusqlite::Connection::open(self.root.join("kraai.sqlite3")).unwrap();
        let writes = connection
            .prepare("SELECT id, change FROM text_writes ORDER BY rowid")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        connection.execute("DELETE FROM text_writes", []).unwrap();
        let stored = connection
            .prepare("SELECT id FROM context_texts ORDER BY id")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        (writes, stored)
    }

    async fn cleanup(self) {
        fs::remove_dir_all(self.root).await.unwrap();
    }
}

fn file(name: &str, text: &str) -> ContextEntry {
    file_entry(Path::new(name), "e", ContextEntryState::Current, text)
}

fn inserted(ids: &[i64]) -> Vec<(i64, String)> {
    ids.iter().map(|id| (*id, "insert".into())).collect()
}

fn deleted(ids: &[i64]) -> Vec<(i64, String)> {
    ids.iter().map(|id| (*id, "delete".into())).collect()
}

#[tokio::test]
async fn only_new_texts_are_written_and_metadata_changes_leave_texts_alone() {
    let fixture = Fixture::new().await;
    let stored = fixture
        .save(vec![file("a", "first a"), file("b", "first b")])
        .await
        .unwrap();
    assert!(stored.iter().map(|entry| entry.id).eq([Some(0), Some(1)]));
    assert_eq!(fixture.changes(), (inserted(&[0, 1]), vec![0, 1]));

    let mut moved = stored.clone();
    moved.reverse();
    if let Some(entry) = moved.first_mut() {
        entry.state = ContextEntryState::Superseded;
        entry.anchor = None;
        entry.added = true;
    }
    moved.push(file("b", "second b"));
    let saved = fixture.save(moved).await.unwrap();
    assert_eq!(fixture.changes(), (inserted(&[2]), vec![0, 1, 2]));
    let loaded = SqliteContextStateStore::new(&fixture.root)
        .load(&fixture.session)
        .await
        .unwrap();
    assert_eq!(loaded.entries, saved);
    assert!(
        loaded
            .entries
            .iter()
            .map(|entry| entry.text.as_str())
            .eq(["first b", "first a", "second b"])
    );

    let kept: Vec<_> = saved.into_iter().skip(1).collect();
    fixture.save(kept.clone()).await.unwrap();
    assert_eq!(fixture.changes(), (deleted(&[1]), vec![0, 2]));
    fixture.save(kept).await.unwrap();
    assert_eq!(fixture.changes(), (Vec::new(), vec![0, 2]));
    fixture.cleanup().await;
}

#[tokio::test]
async fn a_failed_save_writes_and_deletes_nothing() {
    let fixture = Fixture::new().await;
    let stored = fixture.save(vec![file("a", "first a")]).await.unwrap();
    fixture.changes();

    let stale = fixture
        .store
        .save_refresh(
            &fixture.session,
            generation(&fixture.store, &fixture.session)
                .await
                .saturating_sub(1),
            refresh(vec![file("b", "new b")], vec![]),
            &HashSet::new(),
        )
        .await
        .unwrap();
    assert!(stale.is_none());
    assert_eq!(fixture.changes(), (Vec::new(), vec![0]));

    let missing = ContextEntry {
        id: Some(7),
        ..file("c", "unknown")
    };
    let mut entries = vec![file("b", "new b")];
    entries.push(missing);
    assert!(fixture.save(entries).await.is_err());
    let duplicated = [stored.clone(), stored.clone()].concat();
    assert!(fixture.save(duplicated).await.is_err());
    assert_eq!(fixture.changes(), (Vec::new(), vec![0]));
    let loaded = fixture.store.load(&fixture.session).await.unwrap();
    assert_eq!(loaded.entries, stored);
    fixture.cleanup().await;
}

#[tokio::test]
async fn a_save_from_an_outdated_load_cannot_resurrect_removed_entries() {
    let fixture = Fixture::new().await;
    let stored = fixture
        .save(vec![file("a", "first a"), file("b", "first b")])
        .await
        .unwrap();
    fixture
        .save(stored.iter().skip(1).cloned().collect())
        .await
        .unwrap();
    fixture.changes();
    assert!(fixture.save(stored.clone()).await.is_err());
    assert_eq!(fixture.changes(), (Vec::new(), vec![1]));
    fixture.cleanup().await;
}

#[tokio::test]
async fn compaction_reversion_and_deletion_remove_the_texts_they_drop() {
    let fixture = Fixture::new().await;
    let anchored = |anchor: &str, text: &str| ContextEntry {
        anchor: Some(MessageId::new(anchor)),
        ..file("a", text)
    };
    let stored = fixture
        .save(vec![
            ContextEntry {
                state: ContextEntryState::Superseded,
                ..anchored("first", "old a")
            },
            anchored("first", "current a"),
            anchored("second", "later a"),
        ])
        .await
        .unwrap();
    fixture.changes();

    fixture
        .store
        .revert_messages(&fixture.session, &[MessageId::new("second")])
        .await
        .unwrap();
    assert_eq!(fixture.changes(), (deleted(&[2]), vec![0, 1]));

    let compacted: Vec<_> = stored
        .iter()
        .filter(|entry| entry.text == "current a")
        .map(|entry| ContextEntry {
            anchor: None,
            ..entry.clone()
        })
        .collect();
    assert!(
        fixture
            .store
            .save_compacted(
                &fixture.session,
                generation(&fixture.store, &fixture.session).await,
                compacted.clone(),
            )
            .await
            .unwrap()
            .is_some()
    );
    assert_eq!(fixture.changes(), (deleted(&[0]), vec![1]));
    assert_eq!(
        fixture.store.load(&fixture.session).await.unwrap().entries,
        compacted
    );

    fixture.store.delete(&fixture.session).await.unwrap();
    assert_eq!(fixture.changes(), (deleted(&[1]), Vec::new()));
    fixture.cleanup().await;
}

#[tokio::test]
async fn deleting_a_session_deletes_its_texts_only() {
    let root = std::env::temp_dir().join(format!("context-session-{}", Ulid::generate()));
    fs::create_dir(&root).await.unwrap();
    let persistence =
        crate::Persistence::open_with_turn_lease(&root, kraai_test_support::OUTLIVES_ANY_TEST)
            .await
            .unwrap();
    for id in ["deleted", "kept"] {
        let session = crate::tests::session(id);
        persistence.sessions().save(&session).await.unwrap();
        persistence
            .context()
            .save_refresh(
                &session.id,
                0,
                refresh(vec![file("a", id)], vec![]),
                &HashSet::new(),
            )
            .await
            .unwrap()
            .unwrap();
    }
    persistence
        .delete_session(&SessionId::new("deleted"))
        .await
        .unwrap();
    let connection = rusqlite::Connection::open(root.join("kraai.sqlite3")).unwrap();
    let remaining: Vec<String> = connection
        .prepare("SELECT session_id FROM context_texts")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert_eq!(remaining, ["kept"]);
    assert!(
        persistence
            .context()
            .load(&SessionId::new("kept"))
            .await
            .unwrap()
            .entries
            .iter()
            .map(|entry| entry.text.as_str())
            .eq(["kept"])
    );
    fs::remove_dir_all(root).await.unwrap();
}

#[tokio::test]
async fn reread_context_replays_open_files_without_loading_snapshot_text() {
    let fixture = Fixture::new().await;
    let a = fixture.root.join("a");
    let b = fixture.root.join("b");
    fixture
        .save(vec![
            file_entry(&a, "e", ContextEntryState::Current, "first"),
            file_entry(&b, "f", ContextEntryState::Edited, "second"),
        ])
        .await
        .unwrap();
    let store = &fixture.store;
    store
        .append_runtime(
            &fixture.session,
            "test",
            vec![ContextStateMutation::OpenFile {
                path: b.clone(),
                scope: OpenFileScope::Host,
            }],
        )
        .await
        .unwrap();
    let expected = store.load(&fixture.session).await.unwrap();
    rusqlite::Connection::open(fixture.root.join("kraai.sqlite3"))
        .unwrap()
        .execute("DELETE FROM context_texts", [])
        .unwrap();
    let context = store.reread_context(&fixture.session).await.unwrap();
    assert_eq!(context.opened, expected.open_files());
    assert_eq!(context.shown, HashSet::from([a]));
    assert!(store.load(&fixture.session).await.is_err());
    fixture.cleanup().await;
}
