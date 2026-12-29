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
    let release = pause_writer(&db).await;
    let save = pending(sessions.save_turn_timer(&session.id, || Ok(Some("stale".into()))));
    let mut other = Connection::open(&db.path).unwrap();
    let lock = other
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .unwrap();
    db.leases().remove(&session.id).unwrap();
    release.send(()).unwrap();
    save.await.unwrap();
    lock.rollback().unwrap();
}

fn pending<F: Future>(future: F) -> std::pin::Pin<Box<F>> {
    let mut future = Box::pin(future);
    let mut context = std::task::Context::from_waker(std::task::Waker::noop());
    assert!(future.as_mut().poll(&mut context).is_pending());
    future
}

async fn pause_writer(database: &Database) -> std::sync::mpsc::Sender<()> {
    let (started, waiting) = tokio::sync::oneshot::channel();
    let (release, resume) = std::sync::mpsc::channel();
    let paused = pending(database.run(move |_, _| {
        let _ = started.send(());
        resume.recv()?;
        Ok(())
    }));
    waiting.await.unwrap();
    drop(paused);
    release
}

#[tokio::test]
async fn dropped_exclusive_claims_and_releases_update_tokens_in_commit_order() {
    use crate::SessionStore;

    let directory = tempfile::tempdir().unwrap();
    let owner = crate::Persistence::open_exclusive(directory.path())
        .await
        .unwrap();
    let sessions = owner.sessions();
    let session = crate::tests::session("queued");
    sessions.save(&session).await.unwrap();
    let db = sessions.sqlite_database();

    let resume = pause_writer(&db).await;
    drop(pending(sessions.claim_turn(&session.id)));
    resume.send(()).unwrap();
    db.run(|_, _| Ok(())).await.unwrap();
    assert!(sessions.lease_token_matches(&session.id, 1));

    let resume = pause_writer(&db).await;
    drop(pending(sessions.release_turn(&session.id)));
    drop(pending(sessions.claim_turn(&session.id)));
    let stale = pending(sessions.release_turn(&session.id));
    resume.send(()).unwrap();
    assert!(!stale.await.unwrap());
    assert!(sessions.lease_token_matches(&session.id, 2));

    let resume = pause_writer(&db).await;
    drop(pending(sessions.release_turn(&session.id)));
    resume.send(()).unwrap();
    db.run(|_, _| Ok(())).await.unwrap();
    assert!(!sessions.owns_turn(&session.id).await.unwrap());
    sessions.claim_turn(&session.id).await.unwrap();
}

#[tokio::test]
async fn grouped_writes_share_a_commit_but_roll_back_independently() {
    let directory = tempfile::tempdir().unwrap();
    let db = Database::new(directory.path());
    let release = pause_writer(&db).await;
    let observer = Connection::open(&db.path).unwrap();
    let first = pending(db.transaction_with_commit(
        |transaction, _| {
            write_record(transaction, "test", "value", None, &1)?;
            Ok("first")
        },
        |leases, _| leases.insert(SessionId::new("session"), 1),
    ));
    let failed = pending(db.transaction_with_commit(
        |transaction, _| {
            write_record(transaction, "test", "value", None, &2)?;
            Err::<(), _>(eyre!("rejected write"))
        },
        |leases, _| leases.insert(SessionId::new("rejected"), 1),
    ));
    let (started, waiting) = tokio::sync::oneshot::channel();
    let (finish, resume) = std::sync::mpsc::channel();
    let last = pending(db.transaction_with_commit(
        move |transaction, _| {
            let visible = read_record::<i32>(&observer, "test", "value")?;
            let previous = read_record::<i32>(transaction, "test", "value")?;
            write_record(transaction, "test", "value", None, &3)?;
            let _ = started.send(());
            resume.recv()?;
            Ok((visible, previous))
        },
        |leases, _| leases.insert(SessionId::new("session"), 3),
    ));

    release.send(()).unwrap();
    waiting.await.unwrap();
    let first = pending(first);
    assert!(db.leases().snapshot().is_empty());
    finish.send(()).unwrap();
    assert_eq!(first.await.unwrap(), "first");
    assert_eq!(failed.await.unwrap_err().to_string(), "rejected write");
    assert_eq!(last.await.unwrap(), (None, Some(1)));
    assert_eq!(db.leases().snapshot(), [(SessionId::new("session"), 3)]);
    assert_eq!(
        db.read(|connection, _| read_record::<i32>(connection, "test", "value"))
            .await
            .unwrap(),
        Some(3)
    );
}

#[tokio::test]
async fn failed_outer_commit_rejects_every_write_and_releases_the_writer() {
    let directory = tempfile::tempdir().unwrap();
    let db = Database::new(directory.path());
    db.run(|connection, _| {
        connection.execute_batch(
            "CREATE TABLE parent(id INTEGER PRIMARY KEY);
             CREATE TABLE child(id INTEGER REFERENCES parent(id) DEFERRABLE INITIALLY DEFERRED);",
        )?;
        Ok(())
    })
    .await
    .unwrap();
    let release = pause_writer(&db).await;
    let first = pending(db.transaction_with_commit(
        |transaction, _| Ok(transaction.execute("INSERT INTO parent VALUES (1)", [])?),
        |leases, _| leases.insert(SessionId::new("rejected"), 1),
    ));
    let second = pending(db.transaction(|transaction, _| {
        Ok(transaction.execute("INSERT INTO child VALUES (2)", [])?)
    }));
    release.send(()).unwrap();

    for result in [first.await, second.await] {
        let error = result.unwrap_err();
        assert_eq!(
            error
                .downcast_ref::<rusqlite::Error>()
                .and_then(rusqlite::Error::sqlite_error_code),
            Some(ErrorCode::ConstraintViolation)
        );
    }
    assert!(db.leases().snapshot().is_empty());
    db.transaction(|transaction, _| {
        transaction.execute("INSERT INTO parent VALUES (1)", [])?;
        Ok(())
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn dropped_callers_and_other_connections_keep_their_places_around_run() {
    let directory = tempfile::tempdir().unwrap();
    let db = Database::new(directory.path());
    let other = Database::new(directory.path());
    let release = pause_writer(&db).await;
    drop(pending(db.transaction(|transaction, _| {
        write_record(transaction, "test", "value", None, &1)
    })));
    let barrier = pending(db.run(|connection, leases| {
        ensure!(connection.is_autocommit());
        let previous = read_record::<i32>(connection, "test", "value")?;
        leases.insert(SessionId::new("session"), 2);
        Ok(previous)
    }));
    let separate = pending(other.transaction(|transaction, leases| {
        ensure!(leases.get(&SessionId::new("session")).is_none());
        write_record(transaction, "test", "value", None, &3)
    }));
    let last = pending(db.transaction(|transaction, leases| {
        Ok((
            leases.get(&SessionId::new("session")),
            read_record::<i32>(transaction, "test", "value")?,
        ))
    }));
    release.send(()).unwrap();
    assert_eq!(barrier.await.unwrap(), Some(1));
    separate.await.unwrap();
    assert_eq!(last.await.unwrap(), (Some(2), Some(3)));
}

#[tokio::test]
async fn close_waits_for_abandoned_work_and_rejects_queued_operations() {
    let directory = tempfile::tempdir().unwrap();
    let db = Database::new(directory.path());
    let release = pause_writer(&db).await;
    let queued = pending(
        db.transaction(|transaction, _| write_record(transaction, "test", "value", None, &1)),
    );
    let closing = pending(db.close());
    assert!(db.run(|_, _| Ok(())).await.is_err());
    release.send(()).unwrap();
    closing.await.unwrap();
    assert!(queued.await.is_err());
    assert!(!directory.path().join("kraai.sqlite3-wal").exists());
    directory.close().unwrap();
}

#[tokio::test]
async fn a_full_group_commits_before_the_next_waiting_write() {
    let directory = tempfile::tempdir().unwrap();
    let db = Database::new(directory.path());
    let release = pause_writer(&db).await;
    let observer = Connection::open(&db.path).unwrap();
    let mut writes = Vec::new();
    for index in 1..=writer::MAX_GROUP {
        writes.push(pending(db.transaction(move |transaction, _| {
            write_record(transaction, "test", "value", None, &index)
        })));
    }
    let next =
        pending(db.transaction(move |_, _| read_record::<usize>(&observer, "test", "value")));
    release.send(()).unwrap();
    for write in writes {
        write.await.unwrap();
    }
    assert_eq!(next.await.unwrap(), Some(writer::MAX_GROUP));
}

#[tokio::test]
async fn late_exclusive_timer_cannot_replace_a_finished_turn_after_reclaim() {
    use crate::SessionStore;

    let directory = tempfile::tempdir().unwrap();
    let owner = crate::Persistence::open_exclusive(directory.path())
        .await
        .unwrap();
    let sessions = owner.sessions();
    let session = crate::tests::session("timer");
    sessions.save(&session).await.unwrap();
    let id = &session.id;
    sessions.claim_turn(id).await.unwrap();

    let db = sessions.sqlite_database();
    let resume = pause_writer(&db).await;
    let release = pending(sessions.release_turn_with_timer(id, "finished".into()));
    let replacement = pending(sessions.claim_turn(id));
    let stale = pending(sessions.save_turn_timer(id, || Ok(Some("stale".into()))));
    resume.send(()).unwrap();
    assert!(release.await.unwrap());
    replacement.await.unwrap();
    stale.await.unwrap();
    assert!(sessions.release_turn(id).await.unwrap());
    db.close().await.unwrap();

    let reopened = crate::Persistence::open_exclusive(directory.path())
        .await
        .unwrap();
    let status = reopened
        .messages()
        .read_conversation(id, 1)
        .await
        .unwrap()
        .unwrap()
        .status;
    assert!(!status.owns_turn);
    assert_eq!(
        status.observation.unwrap().turn_timer.as_deref(),
        Some("finished")
    );
}

#[test]
fn a_database_that_another_opener_upgraded_opens_during_a_turn() {
    let directory = tempfile::tempdir().unwrap();
    let database = Database::new(directory.path());
    let mut connection = Connection::open(directory.path().join("kraai.sqlite3")).unwrap();
    connection
        .execute_batch(include_str!("../schema.sql"))
        .unwrap();
    connection
        .execute(
            "INSERT INTO sessions(id, data, lease_active, lease_expires_at) VALUES ('a', '{}', 1, ?1)",
            [i64::MAX],
        )
        .unwrap();
    for (version, opens) in [(SCHEMA_VERSION - 1, false), (SCHEMA_VERSION, true)] {
        connection
            .pragma_update(None, "user_version", version)
            .unwrap();
        assert_eq!(database.update_schema(&mut connection).is_ok(), opens);
    }
}
