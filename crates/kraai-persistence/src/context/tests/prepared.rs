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
    let root = tempfile::tempdir().unwrap();
    let store = SqliteContextStateStore::new(root.path());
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
    let malformed = stored_json(root.path()).await;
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
    assert_eq!(stored_json(root.path()).await, malformed);
    connection
        .execute("UPDATE records SET kind = 'unmigrated_context'", [])
        .unwrap();
    let error = store
        .record_sent(&session, 0, model_layout("model", "sent", 1))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("could not be upgraded"));
    assert!(stored_layouts(root.path()).await.is_empty());
}

#[tokio::test]
async fn sent_checks_the_full_generation_before_reporting_layout_errors() {
    let root = tempfile::tempdir().unwrap();
    let store = SqliteContextStateStore::new(root.path());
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
    assert_eq!(stored_layouts(root.path()).await, "{");
}
