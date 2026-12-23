use super::*;
use crate::SessionStore;
use serde_json::json;

fn legacy_database(root: &Path, version: i64, documents: &[(&str, serde_json::Value)]) {
    let raw: Vec<_> = documents
        .iter()
        .map(|(session, document)| (*session, rusqlite::types::Value::Text(document.to_string())))
        .collect();
    legacy_database_with(root, version, &raw);
}

fn legacy_database_with(root: &Path, version: i64, documents: &[(&str, rusqlite::types::Value)]) {
    let connection = rusqlite::Connection::open(root.join("kraai.sqlite3")).unwrap();
    connection
        .execute_batch(include_str!("../../schema.sql"))
        .unwrap();
    connection
        .execute_batch("DROP TABLE context_texts;")
        .unwrap();
    connection
        .pragma_update(None, "user_version", version)
        .unwrap();
    for (session, document) in documents {
        connection
            .execute(
                "INSERT INTO records(kind, id, session_id, data) VALUES ('context', ?1, ?1, ?2)",
                rusqlite::params![session, document],
            )
            .unwrap();
    }
    connection
        .execute(
            "INSERT INTO records(kind, id, session_id, data) VALUES ('context_layouts', 'entries', 'entries', ?1)",
            [json!([{"provider_id": "provider", "model_id": "model",
                "submitted": {"latest": "m1", "items": [1, 2], "estimated_tokens": 5}}])
            .to_string()],
        )
        .unwrap();
}

/// Version 3 named open files pins; version 4 renamed them.
fn open_event(version: i64) -> serde_json::Value {
    let kind = if version == 3 {
        "pin-file"
    } else {
        "open-file"
    };
    json!({"id": "e1", "source": {"kind": "runtime", "component": "test"},
        "mutations": [{"kind": kind, "path": "/a", "scope": {"kind": "host"}}]})
}

fn with_folded_file(version: i64, mut document: serde_json::Value) -> serde_json::Value {
    let key = if version == 3 { "pinned" } else { "opened" };
    document[key] = json!([{"path": "/c", "scope": {"kind": "host"}, "opened_event": "e0"}]);
    document
}

#[tokio::test]
async fn version_3_documents_keep_their_open_files_events_layouts_and_entries() {
    legacy_documents_keep_their_open_files_events_layouts_and_entries(3).await;
}

#[tokio::test]
async fn version_4_documents_keep_their_open_files_events_layouts_and_entries() {
    legacy_documents_keep_their_open_files_events_layouts_and_entries(4).await;
}

async fn legacy_documents_keep_their_open_files_events_layouts_and_entries(version: i64) {
    let root = std::env::temp_dir().join(format!("context-migration-{}", Ulid::generate()));
    fs::create_dir(&root).await.unwrap();
    legacy_database(
        &root,
        version,
        &[
            (
                "snapshots",
                with_folded_file(
                    version,
                    json!({"revision": "e1", "events": [open_event(version)],
                    "snapshots": [{"path": "/a", "opened_event": "e1", "anchor": "m1", "text": "a v1"}],
                    "instructions": [{"key": "skills", "label": "Skills", "anchor": null, "text": "skills"}]}),
                ),
            ),
            (
                "entries",
                with_folded_file(
                    version,
                    json!({"revision": "e1", "events": [open_event(version)], "sequence": 4, "entries": [
                    {"source": {"kind": "instruction", "key": "skills", "label": "Skills"},
                        "state": "current", "text": "skills", "changes": 0, "changed_at": 1, "added": false},
                    {"anchor": "m1", "source": {"kind": "file", "path": "/a", "opened_event": "e1"},
                        "state": "superseded", "text": "a v1", "changes": 0, "changed_at": 1, "added": false},
                    {"anchor": "m2", "source": {"kind": "file", "path": "/a", "opened_event": "e1"},
                        "state": "current", "text": "a v2", "changes": 1, "changed_at": 3, "added": false}]}),
                ),
            ),
        ],
    );
    let store = SqliteContextStateStore::new(&root);
    let summary = |document: &ContextStateDocument| {
        document
            .entries
            .iter()
            .map(|entry| {
                (
                    entry.id,
                    entry
                        .anchor
                        .as_ref()
                        .map(MessageId::as_str)
                        .map(String::from),
                    entry.state,
                    entry.text.clone(),
                )
            })
            .collect::<Vec<_>>()
    };
    let old = store.load(&SessionId::new("snapshots")).await.unwrap();
    assert_eq!(
        summary(&old),
        [
            (Some(0), None, ContextEntryState::Current, "skills".into()),
            (
                Some(1),
                Some("m1".into()),
                ContextEntryState::Current,
                "a v1".into()
            ),
        ]
    );
    let migrated = store.load(&SessionId::new("entries")).await.unwrap();
    assert_eq!(
        summary(&migrated),
        [
            (Some(0), None, ContextEntryState::Current, "skills".into()),
            (
                Some(1),
                Some("m1".into()),
                ContextEntryState::Superseded,
                "a v1".into()
            ),
            (
                Some(2),
                Some("m2".into()),
                ContextEntryState::Current,
                "a v2".into()
            ),
        ]
    );
    for document in [&old, &migrated] {
        assert_eq!(document.generation, 0);
        assert!(
            document
                .open_files()
                .iter()
                .map(|file| file.path.as_path())
                .eq([Path::new("/c"), Path::new("/a")])
        );
    }
    assert_eq!(migrated.sequence, 4);
    let submitted = migrated
        .layouts(&ProviderId::new("provider"), &ModelId::new("model"))
        .and_then(|layouts| layouts.submitted.clone())
        .unwrap();
    assert_eq!(submitted.items, [1, 2]);

    let mut entries = migrated.entries.clone();
    entries.push(file_entry(
        Path::new("/b"),
        "e1",
        ContextEntryState::Current,
        "b",
    ));
    let saved = store
        .save_refresh(
            &SessionId::new("entries"),
            0,
            refresh(entries, vec![]),
            &HashSet::new(),
        )
        .await
        .unwrap()
        .unwrap();
    assert!(
        saved
            .entries
            .last()
            .is_some_and(|entry| entry.id == Some(3))
    );
    let connection = rusqlite::Connection::open(root.join("kraai.sqlite3")).unwrap();
    let version: i64 = connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(version, crate::database::SCHEMA_VERSION);
    let inline: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM records WHERE kind = 'context' AND data LIKE '%a v1%'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(inline, 0);
    fs::remove_dir_all(root).await.unwrap();
}

fn entries_document(version: i64) -> serde_json::Value {
    json!({"events": [open_event(version)], "sequence": 2, "entries": [
        {"anchor": "m1", "source": {"kind": "file", "path": "/a", "opened_event": "e1"},
            "state": "current", "text": "good contents", "changes": 0, "changed_at": 1,
            "added": false}]})
}

fn stored_rows(root: &Path, session: &str) -> Vec<(String, rusqlite::types::Value)> {
    let connection = rusqlite::Connection::open(root.join("kraai.sqlite3")).unwrap();
    connection
        .prepare("SELECT kind, data FROM records WHERE id = ?1 ORDER BY kind")
        .unwrap()
        .query_map([session], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

fn text_sessions(root: &Path) -> Vec<String> {
    let connection = rusqlite::Connection::open(root.join("kraai.sqlite3")).unwrap();
    connection
        .prepare("SELECT session_id FROM context_texts ORDER BY session_id, id")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

fn schema_version(root: &Path) -> i64 {
    rusqlite::Connection::open(root.join("kraai.sqlite3"))
        .unwrap()
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap()
}

#[tokio::test]
async fn unreadable_version_3_documents_are_kept_aside_while_other_sessions_migrate() {
    unreadable_documents_are_kept_aside_while_other_sessions_migrate(3).await;
}

#[tokio::test]
async fn unreadable_version_4_documents_are_kept_aside_while_other_sessions_migrate() {
    unreadable_documents_are_kept_aside_while_other_sessions_migrate(4).await;
}

async fn unreadable_documents_are_kept_aside_while_other_sessions_migrate(version: i64) {
    use rusqlite::types::Value;
    let root = std::env::temp_dir().join(format!("context-migration-{}", Ulid::generate()));
    fs::create_dir(&root).await.unwrap();
    let truncated = Value::Text(r#"{"events": [{"id": "e1""#.into());
    let misshapen = Value::Text(json!({"events": "none"}).to_string());
    let binary = Value::Blob(vec![0xff, 0x00, 0x7b]);
    legacy_database_with(
        &root,
        version,
        &[
            ("good", Value::Text(entries_document(version).to_string())),
            ("truncated", truncated.clone()),
            ("misshapen", misshapen.clone()),
            ("binary", binary.clone()),
        ],
    );
    let broken = [
        ("truncated", truncated, "EOF while parsing"),
        ("misshapen", misshapen, "invalid type"),
        ("binary", binary, "not text"),
    ];
    for restart in 0..2 {
        let store = SqliteContextStateStore::new(&root);
        let good = store.load(&SessionId::new("good")).await.unwrap();
        assert!(
            good.entries
                .iter()
                .map(|entry| entry.text.as_str())
                .eq(["good contents"])
        );
        assert_eq!(good.sequence, 2);
        for (session, data, reason) in &broken {
            let id = SessionId::new(*session);
            let error = format!("{:#}", store.load(&id).await.unwrap_err());
            assert!(error.contains(&format!("session {session} could not be upgraded")));
            assert!(error.contains(reason), "{error}");
            assert!(error.contains("delete the session"));
            assert!(store.list(&id).await.is_err());
            assert!(
                store
                    .append_runtime(&id, "test", vec![open_file("/b", OpenFileScope::Host)])
                    .await
                    .is_err()
            );
            assert!(
                store
                    .save_refresh(&id, 0, refresh(vec![], vec![]), &HashSet::new())
                    .await
                    .is_err()
            );
            assert!(store.save_compacted(&id, 0, vec![]).await.is_err());
            assert!(
                store
                    .revert_messages(&id, &[MessageId::new("m1")])
                    .await
                    .is_err()
            );
            assert_eq!(
                stored_rows(&root, session),
                [(
                    crate::context::migration::UNMIGRATED.to_string(),
                    data.clone()
                )],
                "restart {restart}"
            );
        }
        assert_eq!(text_sessions(&root), ["good"]);
        assert_eq!(schema_version(&root), crate::database::SCHEMA_VERSION);
    }

    let persistence =
        crate::Persistence::open_with_turn_lease(&root, kraai_test_support::OUTLIVES_ANY_TEST)
            .await
            .unwrap();
    persistence
        .sessions()
        .save(&crate::tests::session("truncated"))
        .await
        .unwrap();
    persistence
        .delete_session(&SessionId::new("truncated"))
        .await
        .unwrap();
    assert!(stored_rows(&root, "truncated").is_empty());
    let store = SqliteContextStateStore::new(&root);
    store.delete(&SessionId::new("misshapen")).await.unwrap();
    assert!(stored_rows(&root, "misshapen").is_empty());
    assert!(
        store
            .load(&SessionId::new("misshapen"))
            .await
            .unwrap()
            .entries
            .is_empty()
    );
    assert!(store.load(&SessionId::new("binary")).await.is_err());
    fs::remove_dir_all(root).await.unwrap();
}

#[tokio::test]
async fn a_failed_write_fails_the_whole_migration_and_a_later_open_retries_it() {
    let root = std::env::temp_dir().join(format!("context-migration-{}", Ulid::generate()));
    fs::create_dir(&root).await.unwrap();
    legacy_database(&root, 3, &[("good", entries_document(3))]);
    let original = stored_rows(&root, "good");
    let connection = rusqlite::Connection::open(root.join("kraai.sqlite3")).unwrap();
    connection
        .execute_batch(
            "CREATE TABLE context_texts (session_id TEXT NOT NULL, id INTEGER NOT NULL,
                 text TEXT NOT NULL, PRIMARY KEY (session_id, id));
             CREATE TRIGGER failing_write BEFORE INSERT ON context_texts
             BEGIN SELECT RAISE(ABORT, 'simulated write failure'); END;",
        )
        .unwrap();
    let error = SqliteContextStateStore::new(&root)
        .load(&SessionId::new("good"))
        .await
        .unwrap_err();
    assert!(format!("{error:#}").contains("simulated write failure"));
    assert_eq!(schema_version(&root), 3);
    assert_eq!(stored_rows(&root, "good"), original);
    assert!(text_sessions(&root).is_empty());

    connection
        .execute_batch("DROP TRIGGER failing_write")
        .unwrap();
    let good = SqliteContextStateStore::new(&root)
        .load(&SessionId::new("good"))
        .await
        .unwrap();
    assert!(
        good.entries
            .iter()
            .map(|entry| entry.text.as_str())
            .eq(["good contents"])
    );
    assert_eq!(schema_version(&root), crate::database::SCHEMA_VERSION);
    fs::remove_dir_all(root).await.unwrap();
}

#[tokio::test]
async fn version_3_documents_kept_aside_keep_their_bytes_even_where_version_4_renamed_them() {
    use rusqlite::types::Value;
    let root = std::env::temp_dir().join(format!("context-migration-{}", Ulid::generate()));
    fs::create_dir(&root).await.unwrap();
    let truncated = Value::Text(
        r#"{"pinned":[{"path":"/c","scope":{"kind":"host"},"opened_event":"e0"}],"events":[{"id":"e1","mutations":[{"kind":"pin-file","path":"/a"},{"kind":"unpin-file""#
            .into(),
    );
    legacy_database_with(
        &root,
        3,
        &[
            ("good", Value::Text(entries_document(3).to_string())),
            ("truncated", truncated.clone()),
        ],
    );
    let store = SqliteContextStateStore::new(&root);
    let good = store.load(&SessionId::new("good")).await.unwrap();
    assert_eq!(good.open_files().len(), 1);
    assert!(store.load(&SessionId::new("truncated")).await.is_err());
    assert_eq!(
        stored_rows(&root, "truncated"),
        [(crate::context::migration::UNMIGRATED.to_string(), truncated)]
    );
    fs::remove_dir_all(root).await.unwrap();
}

#[tokio::test]
async fn version_3_documents_with_unreadable_ids_are_kept_aside_row_by_row() {
    malformed_ids_are_kept_aside_row_by_row(3).await;
}

#[tokio::test]
async fn version_4_documents_with_unreadable_ids_are_kept_aside_row_by_row() {
    malformed_ids_are_kept_aside_row_by_row(4).await;
}

async fn malformed_ids_are_kept_aside_row_by_row(version: i64) {
    use rusqlite::types::Value;
    let root = std::env::temp_dir().join(format!("context-migration-{}", Ulid::generate()));
    fs::create_dir(&root).await.unwrap();
    let document = entries_document(version).to_string();
    legacy_database_with(&root, version, &[("good", Value::Text(document.clone()))]);
    rusqlite::Connection::open(root.join("kraai.sqlite3"))
        .unwrap()
        .execute(
            "INSERT INTO records(kind, id, data) VALUES
                 ('context', CAST(?1 AS BLOB), ?2),
                 ('context', CAST(x'ff676f6f64' AS TEXT), ?2)",
            rusqlite::params!["good", document],
        )
        .unwrap();
    let rows = || {
        rusqlite::Connection::open(root.join("kraai.sqlite3"))
            .unwrap()
            .prepare(
                "SELECT kind, typeof(id), CAST(id AS BLOB), data FROM records
                 WHERE kind IN ('context', ?1) ORDER BY rowid",
            )
            .unwrap()
            .query_map([crate::context::migration::UNMIGRATED], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Vec<u8>>(2)?,
                    row.get::<_, Value>(3)?,
                ))
            })
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap()
    };
    let before = rows();
    let store = SqliteContextStateStore::new(&root);
    let good = store.load(&SessionId::new("good")).await.unwrap();
    assert!(
        good.entries
            .iter()
            .map(|entry| entry.text.as_str())
            .eq(["good contents"])
    );
    let after = rows();
    let unmigrated = crate::context::migration::UNMIGRATED.to_string();
    assert_eq!(
        after.iter().skip(1).cloned().collect::<Vec<_>>(),
        before
            .iter()
            .skip(1)
            .map(|(_, kind, id, data)| (unmigrated.clone(), kind.clone(), id.clone(), data.clone()))
            .collect::<Vec<_>>()
    );
    assert!(
        after
            .first()
            .is_some_and(|(kind, id_type, id, _)| kind == "context"
                && id_type == "text"
                && id == b"good")
    );
    assert_eq!(text_sessions(&root), ["good"]);
    assert_eq!(schema_version(&root), crate::database::SCHEMA_VERSION);
    fs::remove_dir_all(root).await.unwrap();
}

fn section_entry(key: &str, state: ContextEntryState, text: &str) -> ContextEntry {
    ContextEntry {
        id: None,
        anchor: None,
        source: ContextSource::Instruction {
            key: key.into(),
            label: format!("The {key} section"),
        },
        state,
        text: text.into(),
        changes: 0,
        changed_at: 0,
        added: false,
    }
}

#[tokio::test]
async fn version_5_documents_drop_the_sections_the_system_prompt_holds_again() {
    let root = std::env::temp_dir().join(format!("context-migration-{}", Ulid::generate()));
    fs::create_dir(&root).await.unwrap();
    let session = SessionId::new("session");
    let entries = vec![
        section_entry(
            "execution-context",
            ContextEntryState::Superseded,
            "context v1",
        ),
        section_entry("commands", ContextEntryState::Current, "commands"),
        section_entry("profile", ContextEntryState::Withdrawal, "profile removed"),
        section_entry(
            "execution-context",
            ContextEntryState::Current,
            "context v2",
        ),
        section_entry("skills", ContextEntryState::Current, "skills"),
        file_entry(Path::new("/a"), "e1", ContextEntryState::Current, "a"),
    ];
    SqliteContextStateStore::new(&root)
        .save_refresh(&session, 0, refresh(entries, vec![]), &HashSet::new())
        .await
        .unwrap()
        .unwrap();
    rusqlite::Connection::open(root.join("kraai.sqlite3"))
        .unwrap()
        .pragma_update(None, "user_version", 5)
        .unwrap();

    let migrated = SqliteContextStateStore::new(&root)
        .load(&session)
        .await
        .unwrap();
    assert_eq!(schema_version(&root), crate::database::SCHEMA_VERSION);
    assert_eq!(
        migrated
            .entries
            .iter()
            .map(|entry| (entry.id, entry.text.as_str()))
            .collect::<Vec<_>>(),
        [(Some(4), "skills"), (Some(5), "a")]
    );
    assert_eq!(migrated.generation, 2);
    assert_eq!(text_sessions(&root), ["session", "session"]);
    fs::remove_dir_all(root).await.unwrap();
}

#[tokio::test]
async fn version_7_documents_open_and_can_store_context_usage() {
    let root = std::env::temp_dir().join(format!("context-migration-{}", Ulid::generate()));
    fs::create_dir(&root).await.unwrap();
    let session = SessionId::new("session");
    let file = file_entry(Path::new("/a"), "e1", ContextEntryState::Current, "a");
    SqliteContextStateStore::new(&root)
        .save_refresh(&session, 0, refresh(vec![file], vec![]), &HashSet::new())
        .await
        .unwrap()
        .unwrap();
    rusqlite::Connection::open(root.join("kraai.sqlite3"))
        .unwrap()
        .pragma_update(None, "user_version", 7)
        .unwrap();

    let store = SqliteContextStateStore::new(&root);
    let migrated = store.load(&session).await.unwrap();
    assert_eq!(schema_version(&root), crate::database::SCHEMA_VERSION);
    let mut entries = migrated.entries;
    assert_eq!(entries.len(), 1);
    entries.push(ContextEntry {
        id: None,
        source: ContextSource::Usage,
        state: ContextEntryState::Superseded,
        text: "usage".into(),
        ..entries[0].clone()
    });
    let saved = store
        .save_refresh(
            &session,
            migrated.generation,
            refresh(entries, vec![]),
            &HashSet::new(),
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(store.load(&session).await.unwrap().entries, saved.entries);
    fs::remove_dir_all(root).await.unwrap();
}
