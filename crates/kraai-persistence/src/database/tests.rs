use super::*;

fn stored() -> Connection {
    let connection = Connection::open_in_memory().unwrap();
    connection
        .execute_batch(include_str!("../schema.sql"))
        .unwrap();
    for (index, (kind, id, session)) in [
        ("usage", "e", Some("a")),
        ("usage", "b", Some("b")),
        ("usage", "d", None),
        ("execution", "a", Some("a")),
        ("usage", "a", Some("a")),
        ("usage", "f", Some("A")),
        ("usage", "c", Some("a")),
        ("execution", "c", None),
    ]
    .into_iter()
    .enumerate()
    {
        connection
            .execute(
                "INSERT INTO records(kind, id, session_id, data) VALUES (?1, ?2, ?3, ?4)",
                params![
                    kind,
                    id,
                    session,
                    serde_json::to_string(&(index, id, session)).unwrap()
                ],
            )
            .unwrap();
    }
    connection
}

type Stored = (usize, String, Option<String>);

#[test]
fn the_records_of_a_session_are_the_matching_part_of_the_full_list() {
    let connection = stored();
    for (kind, ids) in [("usage", "abcdef"), ("execution", "ac"), ("message", "")] {
        let all: Vec<Stored> = list_records(&connection, kind, None).unwrap();
        assert_eq!(
            all.iter().map(|(_, id, _)| id.as_str()).collect::<String>(),
            ids
        );
        for session in ["a", "b", "A", "missing"] {
            let session = SessionId::new(session);
            let listed: Vec<Stored> = list_records(&connection, kind, Some(&session)).unwrap();
            let expected: Vec<_> = all
                .iter()
                .filter(|(_, _, owner)| owner.as_deref() == Some(session.as_str()))
                .cloned()
                .collect();
            assert_eq!(listed, expected);
        }
    }
}

#[test]
fn the_records_of_a_session_are_found_through_their_index() {
    let connection = stored();
    let plan: String = connection
        .prepare(&format!("EXPLAIN QUERY PLAN {RECORDS_OF_SESSION}"))
        .unwrap()
        .query_row(["usage", "a"], |row| row.get(3))
        .unwrap();
    assert_eq!(
        plan,
        "SEARCH records USING INDEX records_session (session_id=? AND kind=?)"
    );
}

#[tokio::test]
async fn queued_timer_does_not_seek_a_write_lock_after_losing_its_lease() {
    use crate::SessionStore;

    let directory = tempfile::tempdir().unwrap();
    let owner = crate::Persistence::open_with_turn_lease(
        directory.path(),
        kraai_test_support::OUTLIVES_ANY_TEST,
    )
    .await
    .unwrap();
    let sessions = owner.sessions();
    let session = crate::tests::session("queued");
    sessions.save(&session).await.unwrap();
    sessions.claim_turn(&session.id).await.unwrap();
    let db = sessions.sqlite_database();
    db.run(|connection, _| Ok(connection.busy_timeout(Duration::ZERO)?))
        .await
        .unwrap();
    let queue = db.queue.get().unwrap().lock().await;
    let save = sessions.save_turn_timer(&session.id, "stale".into());
    tokio::pin!(save);
    tokio::select! {
        biased;
        _ = &mut save => panic!("Expected the timer to wait in the writer queue"),
        () = std::future::ready(()) => {}
    }
    let mut other = Connection::open(&db.path).unwrap();
    let lock = other
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .unwrap();
    db.leases().remove(&session.id).unwrap();
    drop(queue);
    save.await.unwrap();
    lock.rollback().unwrap();
}
