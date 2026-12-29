use super::*;
use std::cell::Cell;

#[test]
fn prepared_reads_reuse_only_the_exact_text_checked_before_the_write() {
    let mut connection = Connection::open_in_memory().unwrap();
    connection
        .execute_batch(
            "CREATE TABLE records(kind TEXT, id TEXT, data TEXT);
             INSERT INTO records VALUES ('context', 'session', '1');",
        )
        .unwrap();
    let session = SessionId::new("session");
    let decodes = Cell::new(0);
    let decode = |json: &str| {
        decodes.set(decodes.get() + 1);
        serde_json::from_str::<u64>(json)
    };
    let read = prepare_record(&connection, DOCUMENT, &session, decode);
    assert_eq!(decodes.get(), 1);
    let transaction = connection.transaction().unwrap();
    assert_eq!(read(&transaction).unwrap(), Some(1));
    assert_eq!(decodes.get(), 1);
    transaction.commit().unwrap();

    for (before, after) in [("1", "2"), ("{", "3")] {
        connection
            .execute("UPDATE records SET data = ?1", [before])
            .unwrap();
        let read = prepare_record(&connection, DOCUMENT, &session, decode);
        connection
            .execute("UPDATE records SET data = ?1", [after])
            .unwrap();
        assert_eq!(read(&connection).unwrap(), Some(after.parse().unwrap()));
    }
    let read = prepare_record(&connection, DOCUMENT, &session, decode);
    connection
        .execute("UPDATE records SET data = '{'", [])
        .unwrap();
    assert!(read(&connection).is_err());
    connection
        .execute("UPDATE records SET data = '3'", [])
        .unwrap();
    let read = prepare_record(&connection, DOCUMENT, &session, decode);
    connection
        .execute("UPDATE records SET data = CAST(data AS BLOB)", [])
        .unwrap();
    assert!(read(&connection).is_err());
}

#[tokio::test]
async fn context_writes_reject_malformed_metadata_even_on_a_generation_mismatch() {
    for exclusive in [false, true] {
        check_malformed_metadata(exclusive).await;
    }
}

async fn check_malformed_metadata(exclusive: bool) {
    let root = tempfile::tempdir().unwrap();
    let store =
        SqliteContextStateStore::with_database(Database::with_access(root.path(), exclusive));
    let session = SessionId::new("session");
    let saved = save(&store, &session, ContextRefresh::default())
        .await
        .unwrap();
    let connection = Connection::open(root.path().join("kraai.sqlite3")).unwrap();
    connection
        .execute(
            "UPDATE records SET data = json_set(data, '$.entries', json('[{}]'))",
            [],
        )
        .unwrap();
    let malformed = stored_json(&store.database).await;
    for generation in [0, saved.generation] {
        assert!(
            store
                .record_sent(&session, generation, model_layout("model", "sent", 1))
                .await
                .is_err()
        );
        assert!(
            store
                .save_refresh(
                    &session,
                    generation,
                    ContextRefresh::default(),
                    &HashSet::new()
                )
                .await
                .is_err()
        );
        assert!(
            store
                .save_compacted(&session, generation, vec![])
                .await
                .is_err()
        );
    }
    assert_eq!(stored_json(&store.database).await, malformed);
    connection
        .execute("UPDATE records SET kind = 'unmigrated_context'", [])
        .unwrap();
    let error = store
        .record_sent(&session, 0, model_layout("model", "sent", 1))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("could not be upgraded"));
    assert!(stored_layouts(&store.database).await.is_empty());
}

#[tokio::test]
async fn sent_checks_the_full_generation_before_reporting_layout_errors() {
    for exclusive in [false, true] {
        check_layout_errors(exclusive).await;
    }
}

async fn check_layout_errors(exclusive: bool) {
    let root = tempfile::tempdir().unwrap();
    let store =
        SqliteContextStateStore::with_database(Database::with_access(root.path(), exclusive));
    let session = SessionId::new("session");
    store
        .database
        .transaction(|transaction, _| {
            let document = StoredDocument {
                generation: u64::MAX,
                ..StoredDocument::default()
            };
            write_record(transaction, DOCUMENT, "session", None, &document)
        })
        .await
        .unwrap();
    let layout = || model_layout("model", "sent", 1);
    assert!(
        store
            .record_sent(&session, u64::MAX, layout())
            .await
            .unwrap()
    );
    let connection = Connection::open(root.path().join("kraai.sqlite3")).unwrap();
    connection
        .execute(
            "UPDATE records SET data = '{' WHERE kind = 'context_layouts'",
            [],
        )
        .unwrap();
    assert!(!store.record_sent(&session, 0, layout()).await.unwrap());
    assert!(
        store
            .record_sent(&session, u64::MAX, layout())
            .await
            .is_err()
    );
    let reply = reply_usage("model", "sent", 1, prompt(10, 0, 10));
    assert!(store.record_reply(&session, &reply).await.is_err());
    assert_eq!(stored_layouts(&store.database).await, "{");
}

#[tokio::test]
async fn only_exclusive_context_writes_share_a_commit_in_queue_order() {
    for exclusive in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let db = Database::with_access(root.path(), exclusive);
        let store = SqliteContextStateStore::with_database(db.clone());
        let session = SessionId::new("session");
        let path = root.path().join("kraai.sqlite3");
        let entry = file_entry(Path::new("a"), "e", ContextEntryState::Current, "text");
        let mut missing = entry.clone();
        missing.id = Some(42);
        let none = HashSet::new();
        let (release, resume) = std::sync::mpsc::channel();
        let reply = reply_usage("model", "sent", 1, prompt(10, 0, 10));
        let (setup, saved, failed, sent, compacted, stale, observed, repeated, revisions, ()) = tokio::join!(
            biased;
            db.run(move |connection, _| {
                connection.execute("INSERT INTO sessions(id, data) VALUES ('session', '{}')", [])?;
                resume.recv()?;
                Ok(())
            }),
            store.save_refresh(&session, 0, ContextRefresh::default(), &none),
            store.save_compacted(&session, 1, vec![entry.clone(), missing]),
            store.record_sent(&session, 1, model_layout("model", "sent", 1)),
            store.save_compacted(&session, 1, vec![entry]),
            store.record_sent(&session, 1, model_layout("model", "stale", 2)),
            store.record_reply(&session, &reply),
            store.record_reply(&session, &reply),
            db.transaction(move |transaction, _| {
                let revision = |connection: &Connection| {
                    connection.query_row("SELECT revision FROM sessions", [], |row| row.get::<_, i64>(0))
                };
                let observer = Connection::open(path)?;
                Ok((revision(&observer)?, revision(transaction)?))
            }),
            async { release.send(()).unwrap() },
        );
        setup.unwrap();
        assert_eq!(saved.unwrap().unwrap().generation, 1);
        assert!(failed.unwrap_err().is::<DomainError>());
        assert!(sent.unwrap());
        assert_eq!(compacted.unwrap(), Some(2));
        assert!(!stale.unwrap());
        let observation = observed.unwrap().unwrap();
        assert_eq!(observation.tokens_permille, Some(2000));
        assert_eq!(repeated.unwrap(), Some(observation));
        assert_eq!(revisions.unwrap(), (if exclusive { 0 } else { 4 }, 4));
        let document = store.load(&session).await.unwrap();
        assert_eq!(document.generation, 2);
        let mut model = model_layout("model", "sent", 1);
        model.layout.observed = true;
        let layouts = document
            .layouts(&model.provider_id, &model.model_id)
            .unwrap();
        assert_eq!(layouts.submitted.as_ref(), Some(&model.layout));
    }
}
