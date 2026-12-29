use super::*;

#[tokio::test]
async fn a_pooled_read_sees_one_commit_across_its_queries() {
    let directory = tempfile::tempdir().unwrap();
    let persistence = open_persistence(directory.path()).await.unwrap();
    persistence
        .sessions()
        .save(&session("session"))
        .await
        .unwrap();
    let path = directory.path().join("kraai.sqlite3");
    let (before, after) = persistence
        .sessions()
        .sqlite_database()
        .read(move |connection, _| {
            let revision = |connection: &rusqlite::Connection| {
                connection.query_row(
                    "SELECT revision FROM sessions WHERE id = 'session'",
                    [],
                    |row| row.get::<_, i64>(0),
                )
            };
            let before = revision(connection)?;
            rusqlite::Connection::open(&path)?.execute(
                "UPDATE sessions SET revision = revision + 1 WHERE id = 'session'",
                [],
            )?;
            Ok((before, revision(connection)?))
        })
        .await
        .unwrap();
    assert!(
        before == after,
        "A read observed a commit made between its queries"
    );
}

#[tokio::test]
async fn active_lease_rejection_does_not_require_the_database_write_lock() {
    let directory = tempfile::tempdir().unwrap();
    let owner = open_persistence(directory.path()).await.unwrap();
    owner.sessions().save(&session("session")).await.unwrap();
    owner
        .sessions()
        .claim_turn(&SessionId::new("session"))
        .await
        .unwrap();
    let observer = open_persistence(directory.path()).await.unwrap();
    observer
        .sessions()
        .sqlite_database()
        .transaction(|connection, _| {
            connection.busy_timeout(Duration::ZERO)?;
            Ok(())
        })
        .await
        .unwrap();
    let mut connection =
        rusqlite::Connection::open(directory.path().join("kraai.sqlite3")).unwrap();
    let transaction = connection
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .unwrap();
    let error = observer
        .sessions()
        .claim_turn(&SessionId::new("session"))
        .await
        .expect_err("An active foreign lease must reject the claim");
    assert!(
        error
            .downcast_ref::<kraai_execution_types::DomainError>()
            .is_some_and(|error| error.kind() == kraai_execution_types::DomainErrorKind::Conflict),
        "Expected an ownership conflict while the writer is held, got {error}"
    );
    transaction.rollback().unwrap();
    assert!(
        owner
            .sessions()
            .owns_turn(&SessionId::new("session"))
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn lease_and_usage_updates_do_not_invalidate_metadata_writes() {
    let directory = tempfile::tempdir().unwrap();
    let persistence = open_persistence(directory.path()).await.unwrap();
    persistence
        .sessions()
        .save(&session("session"))
        .await
        .unwrap();
    let root = persistence
        .conversations()
        .append_message(request("session", "root"))
        .await
        .unwrap();
    let mut metadata = persistence
        .sessions()
        .get(&SessionId::new("session"))
        .await
        .unwrap()
        .expect("Missing session");
    persistence
        .sessions()
        .claim_turn(&SessionId::new("session"))
        .await
        .unwrap();
    persistence
        .usage()
        .save(
            &SessionId::new("session"),
            &kraai_types::RequestUsage {
                message_id: root.message.id.clone(),
                provider_id: kraai_types::ProviderId::new("provider"),
                model_id: kraai_types::ModelId::new("model"),
                started_at: 1,
                subscription: false,
                unpriced_attempts: 0,
                usage: None,
            },
        )
        .await
        .unwrap();
    metadata.title = Some("changed-title".into());
    persistence.sessions().save(&metadata).await.unwrap();
    let mut metadata = persistence
        .sessions()
        .get(&SessionId::new("session"))
        .await
        .unwrap()
        .expect("Missing session");
    persistence.messages().save(&root.message).await.unwrap();
    let mut message = root.message.clone();
    message.id = MessageId::new("new-message");
    message.parent_id = Some(root.message.id.clone());
    metadata.tip_id = Some(message.id.clone());
    let linked = persistence
        .messages()
        .save_linked(LinkRequest {
            messages: std::slice::from_ref(&message),
            session: &metadata,
            expected_tip: Some(&root.message.id),
            consumed_queue_through: None,
        })
        .await
        .unwrap();
    assert!(linked == Some(true));
    let saved = persistence
        .sessions()
        .get(&SessionId::new("session"))
        .await
        .unwrap()
        .expect("Missing session");
    assert!(saved.title.as_deref() == Some("changed-title"));
    assert!(saved.tip_id.as_ref() == Some(&message.id));
    assert!(
        persistence
            .usage()
            .load(&SessionId::new("session"))
            .await
            .unwrap()
            .contains_key(&root.message.id)
    );
}

#[tokio::test]
async fn stale_tip_conditional_save_preserves_concurrent_metadata_changes() {
    let directory = tempfile::tempdir().unwrap();
    let a = open_persistence(directory.path()).await.unwrap();
    let b = open_persistence(directory.path()).await.unwrap();
    a.sessions().save(&session("session")).await.unwrap();
    let root = a
        .conversations()
        .append_message(request("session", "root"))
        .await
        .unwrap();
    let mut stale = a
        .sessions()
        .get(&SessionId::new("session"))
        .await
        .unwrap()
        .expect("Missing session");
    let mut current = b
        .sessions()
        .get(&SessionId::new("session"))
        .await
        .unwrap()
        .expect("Missing session");
    current.selected_profile_id = Some("changed-profile".into());
    current.workspace_dir = PathBuf::from("/changed-workspace");
    b.sessions().save(&current).await.unwrap();
    stale.tip_id = None;
    let result = a
        .sessions()
        .save_if_tip_matches(&stale, Some(&root.message.id))
        .await;
    assert!(result.is_err());
    let saved = b
        .sessions()
        .get(&SessionId::new("session"))
        .await
        .unwrap()
        .expect("Missing session");
    assert!(saved.tip_id.as_ref() == Some(&root.message.id));
    assert!(saved.selected_profile_id == current.selected_profile_id);
    assert!(saved.workspace_dir == current.workspace_dir);
}

#[tokio::test]
async fn stale_metadata_cannot_resurrect_a_deleted_session() {
    let directory = tempfile::tempdir().unwrap();
    let a = open_persistence(directory.path()).await.unwrap();
    let b = open_persistence(directory.path()).await.unwrap();
    a.sessions().save(&session("session")).await.unwrap();
    a.conversations()
        .append_message(request("session", "root"))
        .await
        .unwrap();
    let mut stale = a
        .sessions()
        .get(&SessionId::new("session"))
        .await
        .unwrap()
        .expect("Missing session");
    b.sessions()
        .delete(&SessionId::new("session"))
        .await
        .unwrap();
    stale.title = Some("late update".into());
    let result = a.sessions().save(&stale).await;
    assert!(result.is_err());
    assert!(
        b.sessions()
            .get(&SessionId::new("session"))
            .await
            .unwrap()
            .is_none()
    );
    assert!(b.messages().list_ids().await.unwrap().is_empty());
}

#[tokio::test]
async fn stale_linked_message_does_not_overwrite_concurrent_metadata() {
    let directory = tempfile::tempdir().unwrap();
    let a = open_persistence(directory.path()).await.unwrap();
    let b = open_persistence(directory.path()).await.unwrap();
    a.sessions().save(&session("session")).await.unwrap();
    let root = a
        .conversations()
        .append_message(request("session", "root"))
        .await
        .unwrap();
    let mut stale = a
        .sessions()
        .get(&SessionId::new("session"))
        .await
        .unwrap()
        .expect("Missing session");
    let mut current = b
        .sessions()
        .get(&SessionId::new("session"))
        .await
        .unwrap()
        .expect("Missing session");
    current.selected_profile_id = Some("changed-profile".into());
    b.sessions().save(&current).await.unwrap();
    let mut message = root.message.clone();
    message.id = MessageId::new("new-message");
    message.parent_id = Some(root.message.id.clone());
    stale.tip_id = Some(message.id.clone());
    let result = a
        .messages()
        .save_linked(LinkRequest {
            messages: std::slice::from_ref(&message),
            session: &stale,
            expected_tip: Some(&root.message.id),
            consumed_queue_through: None,
        })
        .await;
    assert!(result.is_err());
    let saved = b
        .sessions()
        .get(&SessionId::new("session"))
        .await
        .unwrap()
        .expect("Missing session");
    assert!(saved.tip_id.as_ref() == Some(&root.message.id));
    assert!(saved.selected_profile_id == current.selected_profile_id);
    assert!(b.messages().get(&message.id).await.unwrap().is_none());
}

#[tokio::test]
async fn failed_release_stops_renewing_the_abandoned_claim() {
    let directory = tempfile::tempdir().unwrap();
    let persistence = open_persistence(directory.path()).await.unwrap();
    persistence
        .sessions()
        .save(&session("session"))
        .await
        .unwrap();
    persistence
        .sessions()
        .claim_turn_for(&SessionId::new("session"), Duration::from_millis(1))
        .await
        .unwrap();
    let connection = rusqlite::Connection::open(directory.path().join("kraai.sqlite3")).unwrap();
    connection.execute_batch("CREATE TRIGGER fail_release BEFORE UPDATE OF lease_active ON sessions WHEN NEW.lease_active = 0 BEGIN SELECT RAISE(FAIL, 'injected release failure'); END;").unwrap();
    assert!(
        persistence
            .sessions()
            .release_turn(&SessionId::new("session"))
            .await
            .is_err()
    );
    assert!(persistence.sessions().owned_sessions().is_empty());
    assert!(
        persistence
            .sessions()
            .renew_turn(&SessionId::new("session"))
            .await
            .is_err()
    );
    tokio::time::sleep(Duration::from_millis(5)).await;
    let observer = open_persistence(directory.path()).await.unwrap();
    observer
        .sessions()
        .claim_turn(&SessionId::new("session"))
        .await
        .unwrap();
}

#[tokio::test]
async fn release_abandons_the_claim_when_the_write_cannot_start() {
    let directory = tempfile::tempdir().unwrap();
    let persistence = open_persistence(directory.path()).await.unwrap();
    persistence
        .sessions()
        .save(&session("session"))
        .await
        .unwrap();
    persistence
        .sessions()
        .claim_turn(&SessionId::new("session"))
        .await
        .unwrap();
    rusqlite::Connection::open(directory.path().join("kraai.sqlite3"))
        .unwrap()
        .pragma_update(None, "user_version", crate::database::SCHEMA_VERSION + 1)
        .unwrap();
    assert!(
        persistence
            .sessions()
            .release_turn(&SessionId::new("session"))
            .await
            .is_err()
    );
    assert!(persistence.sessions().owned_sessions().is_empty());
}

#[tokio::test]
async fn failed_tip_commit_rolls_back_the_message_and_title() {
    let directory = tempfile::tempdir().unwrap();
    let persistence = open_persistence(directory.path()).await.unwrap();
    persistence
        .sessions()
        .save(&session("session"))
        .await
        .unwrap();
    let connection = rusqlite::Connection::open(directory.path().join("kraai.sqlite3")).unwrap();
    connection.execute_batch("CREATE TRIGGER fail_tip BEFORE UPDATE OF tip_id ON sessions BEGIN SELECT RAISE(FAIL, 'injected tip failure'); END;").unwrap();
    assert!(
        persistence
            .conversations()
            .append_message(request("session", "failed"))
            .await
            .is_err()
    );
    assert!(persistence.messages().list_ids().await.unwrap().is_empty());
    let saved = persistence
        .sessions()
        .get(&SessionId::new("session"))
        .await
        .unwrap()
        .expect("Missing session");
    assert!(saved.tip_id.is_none() && saved.title.is_none());
    connection.execute_batch("DROP TRIGGER fail_tip").unwrap();
    persistence
        .conversations()
        .append_message(request("session", "accepted"))
        .await
        .unwrap();
}

#[tokio::test]
async fn failed_execution_finish_preserves_both_output_streams_and_running_phase() {
    let directory = tempfile::tempdir().unwrap();
    let persistence = open_persistence(directory.path()).await.unwrap();
    persistence
        .sessions()
        .save(&session("session"))
        .await
        .unwrap();
    let record = persistence
        .executions()
        .create(execution("session"))
        .await
        .unwrap();
    persistence
        .executions()
        .mark_running(&record.id)
        .await
        .unwrap();
    for stream in [ScriptOutputStream::Stdout, ScriptOutputStream::Stderr] {
        persistence
            .executions()
            .append_output(&record.id, vec![(stream, b"prefix".to_vec())])
            .await
            .unwrap();
    }
    let connection = rusqlite::Connection::open(directory.path().join("kraai.sqlite3")).unwrap();
    connection.execute_batch("CREATE TRIGGER fail_finish BEFORE INSERT ON records WHEN NEW.kind = 'execution' BEGIN SELECT RAISE(FAIL, 'injected execution failure'); END;").unwrap();
    assert!(
        persistence
            .executions()
            .finish(
                &record.id,
                ScriptExecutionCompletion {
                    status: ScriptExecutionStatus::Completed,
                    exit_code: Some(0),
                    sandbox_denied: false,
                    sandbox_hint: None,
                    error: None,
                    stdout: b"replacement".to_vec(),
                    stderr: Vec::new(),
                    output_bytes: Default::default(),
                }
            )
            .await
            .is_err()
    );
    assert!(
        persistence
            .executions()
            .get(&record.id)
            .await
            .unwrap()
            .is_some_and(|record| record.phase == ScriptExecutionPhase::Running)
    );
    let output = persistence
        .executions()
        .read_output(&record.id)
        .await
        .unwrap();
    assert!(output.stdout == b"prefix" && output.stderr == b"prefix");
}

#[tokio::test]
async fn retries_link_one_stable_message_and_reject_changed_content() {
    let directory = tempfile::tempdir().unwrap();
    let persistence = open_persistence(directory.path()).await.unwrap();
    persistence
        .sessions()
        .save(&session("session"))
        .await
        .unwrap();
    let conversations = persistence.conversations();
    let id = MessageId::new("stable");
    let (first, second) = tokio::join!(
        conversations.append_message_idempotent(id.clone(), request("session", "result")),
        conversations.append_message_idempotent(id.clone(), request("session", "result")),
    );
    let first = first.unwrap();
    let second = second.unwrap();
    assert!(first.linked_now != second.linked_now);
    assert!(persistence.messages().list_ids().await.unwrap().len() == 1);
    conversations
        .append_message(request("session", "later"))
        .await
        .unwrap();
    assert!(
        !conversations
            .append_message_idempotent(id.clone(), request("session", "result"))
            .await
            .unwrap()
            .linked_now
    );
    assert!(
        conversations
            .append_message_idempotent(id.clone(), request("session", "changed"))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn failed_session_deletion_restores_history_and_execution_data() {
    let directory = tempfile::tempdir().unwrap();
    let persistence = open_persistence(directory.path()).await.unwrap();
    persistence
        .sessions()
        .save(&session("session"))
        .await
        .unwrap();
    let message = persistence
        .conversations()
        .append_message(request("session", "retained"))
        .await
        .unwrap();
    let execution = persistence
        .executions()
        .create(execution("session"))
        .await
        .unwrap();
    let connection = rusqlite::Connection::open(directory.path().join("kraai.sqlite3")).unwrap();
    connection.execute_batch("CREATE TRIGGER fail_delete BEFORE DELETE ON execution_sources BEGIN SELECT RAISE(FAIL, 'injected deletion failure'); END;").unwrap();
    assert!(
        persistence
            .sessions()
            .delete(&SessionId::new("session"))
            .await
            .is_err()
    );
    assert!(
        persistence
            .sessions()
            .get(&SessionId::new("session"))
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        persistence
            .messages()
            .get(&message.message.id)
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        persistence
            .executions()
            .get(&execution.id)
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        persistence
            .executions()
            .read_source(&execution.id)
            .await
            .unwrap()
            == b"print hello"
    );
    connection
        .execute_batch("DROP TRIGGER fail_delete")
        .unwrap();
    persistence
        .sessions()
        .delete(&SessionId::new("session"))
        .await
        .unwrap();
    assert!(persistence.messages().list_ids().await.unwrap().is_empty());
    assert!(
        persistence
            .executions()
            .list_all()
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn compaction_validation_preserves_the_saved_checkpoint() {
    let directory = tempfile::tempdir().unwrap();
    let persistence = open_persistence(directory.path()).await.unwrap();
    persistence
        .sessions()
        .save(&session("session"))
        .await
        .unwrap();
    let message = persistence
        .conversations()
        .append_message(request("session", "original"))
        .await
        .unwrap();
    let checkpoint = CompactionCheckpoint {
        covered_through: message.message.id.clone(),
        superseded_usage: Vec::new(),
        previous_boundary: None,
        replacement: vec![ConversationItem::User {
            content: "summary".into(),
        }],
        model_id: kraai_types::ModelId::new("model"),
        provider_id: kraai_types::ProviderId::new("provider"),
        prompt_version: 1,
        usage: None,
    };
    persistence.compactions().save(&checkpoint).await.unwrap();
    for invalid in [
        CompactionCheckpoint {
            replacement: Vec::new(),
            ..checkpoint.clone()
        },
        CompactionCheckpoint {
            prompt_version: 0,
            ..checkpoint.clone()
        },
        CompactionCheckpoint {
            previous_boundary: Some(checkpoint.covered_through.clone()),
            ..checkpoint.clone()
        },
    ] {
        assert!(persistence.compactions().save(&invalid).await.is_err());
    }
    let reopened = open_persistence(directory.path()).await.unwrap();
    assert!(
        reopened
            .compactions()
            .get(&checkpoint.covered_through)
            .await
            .unwrap()
            .as_ref()
            == Some(&checkpoint)
    );
    assert!(
        reopened
            .messages()
            .get(&message.message.id)
            .await
            .unwrap()
            .is_some_and(|message| message.content.text() == Some("original"))
    );
    persistence
        .sessions()
        .claim_turn(&SessionId::new("session"))
        .await
        .unwrap();
    let before = reopened
        .sessions()
        .observe(&SessionId::new("session"))
        .await
        .unwrap()
        .expect("Missing session");
    assert!(
        reopened
            .compactions()
            .delete(&checkpoint.covered_through)
            .await
            .is_err()
    );
    persistence
        .compactions()
        .delete(&checkpoint.covered_through)
        .await
        .unwrap();
    let after = reopened
        .sessions()
        .observe(&SessionId::new("session"))
        .await
        .unwrap()
        .expect("Missing session");
    assert!(after.revision == before.revision + 1);
    assert!(
        reopened
            .compactions()
            .get(&checkpoint.covered_through)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn a_busy_heartbeat_keeps_only_live_claims_and_renews_after_the_lock_clears() {
    let directory = tempfile::tempdir().unwrap();
    let owner = open_persistence(directory.path()).await.unwrap();
    let sessions = owner.sessions();
    for name in ["live", "expired", "taken"] {
        sessions.save(&session(name)).await.unwrap();
        sessions.claim_turn(&SessionId::new(name)).await.unwrap();
    }
    let turns = sessions.owned_turns();
    sessions
        .sqlite_database()
        .run(|writer, _| {
            writer.busy_timeout(Duration::ZERO)?;
            writer.execute_batch(
                "UPDATE sessions SET lease_expires_at = 0 WHERE id = 'expired';
                 UPDATE sessions SET lease_token = lease_token + 1 WHERE id = 'taken';",
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let live = SessionId::new("live");
    let expiry = sessions
        .observe(&live)
        .await
        .unwrap()
        .unwrap()
        .lease_expires_at;
    let mut writer = rusqlite::Connection::open(directory.path().join("kraai.sqlite3")).unwrap();
    let held = writer
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .unwrap();
    let failed = sessions.renew_turns(&turns).await;
    assert_eq!(
        failed
            .iter()
            .map(|(id, ..)| id.as_str())
            .collect::<Vec<_>>(),
        ["expired", "taken"]
    );
    held.rollback().unwrap();
    let failed = sessions.renew_turns(&turns).await;
    assert!(matches!(failed.as_slice(), [(id, _, _)] if id.as_str() == "taken"));
    assert!(
        sessions
            .observe(&live)
            .await
            .unwrap()
            .unwrap()
            .lease_expires_at
            > expiry
    );
}

#[tokio::test]
async fn a_failed_heartbeat_write_does_not_cancel_other_agents() {
    let directory = tempfile::tempdir().unwrap();
    let owner = open_persistence(directory.path()).await.unwrap();
    let sessions = owner.sessions();
    for name in ["first", "second", "third"] {
        sessions.save(&session(name)).await.unwrap();
        sessions.claim_turn(&SessionId::new(name)).await.unwrap();
    }
    sessions
        .sqlite_database()
        .run(|writer, _| {
            writer.execute_batch(
                "CREATE TRIGGER fail_renew BEFORE UPDATE OF lease_expires_at ON sessions
                 WHEN NEW.id = 'second' BEGIN SELECT RAISE(ABORT, 'cannot renew'); END;",
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let failed = sessions.renew_turns(&sessions.owned_turns()).await;
    assert!(
        matches!(failed.as_slice(), [(id, _, error)] if id.as_str() == "second" && error.to_string().contains("cannot renew"))
    );
}

#[tokio::test]
async fn server_excludes_other_writers_and_recovers_without_a_timeout() {
    let directory = tempfile::tempdir().unwrap();
    let session = session("unfinished");
    let direct = Persistence::open(directory.path()).await.unwrap();
    direct.sessions().save(&session).await.unwrap();
    assert!(Persistence::open_exclusive(directory.path()).await.is_err());
    direct.sessions().sqlite_database().close().await.unwrap();
    let server = Persistence::open_exclusive(directory.path()).await.unwrap();
    assert!(Persistence::open(directory.path()).await.is_err());
    assert!(Persistence::open_exclusive(directory.path()).await.is_err());
    let store = server.sessions();
    assert!(store.resume_unfinished_turns().await.unwrap().is_empty());
    store.claim_turn(&session.id).await.unwrap();
    assert!(store.owns_turn(&session.id).await.unwrap());
    assert!(store.claim_turn(&session.id).await.is_err());
    assert_eq!(
        store
            .observe(&session.id)
            .await
            .unwrap()
            .unwrap()
            .lease_expires_at,
        0
    );
    store.sqlite_database().close().await.unwrap();
    let next = Persistence::open_exclusive(directory.path()).await.unwrap();
    let recovered = next.sessions();
    assert_eq!(
        recovered.resume_unfinished_turns().await.unwrap(),
        std::slice::from_ref(&session.id)
    );
    assert!(recovered.owns_turn(&session.id).await.unwrap());
    assert!(recovered.release_turn(&session.id).await.unwrap());
    assert!(!recovered.owns_turn(&session.id).await.unwrap());
    assert!(
        recovered
            .resume_unfinished_turns()
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn schema_upgrade_waits_for_older_active_runtimes() {
    let directory = tempfile::tempdir().unwrap();
    let persistence = Persistence::open(directory.path()).await.unwrap();
    let session = session("previous");
    persistence.sessions().save(&session).await.unwrap();
    persistence
        .sessions()
        .claim_turn(&session.id)
        .await
        .unwrap();
    persistence
        .sessions()
        .sqlite_database()
        .close()
        .await
        .unwrap();
    let path = directory.path().join("kraai.sqlite3");
    let old = rusqlite::Connection::open(&path).unwrap();
    old.pragma_update(None, "user_version", 10).unwrap();
    let error = Persistence::open_exclusive(directory.path())
        .await
        .err()
        .unwrap();
    assert!(format!("{error:#}").contains("older Kraai runtime"));
    let version = || {
        old.pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))
            .unwrap()
    };
    assert_eq!(version(), 10);
    old.execute("UPDATE sessions SET lease_expires_at = 0", [])
        .unwrap();
    let server = Persistence::open_exclusive(directory.path()).await.unwrap();
    assert_eq!(version(), database::SCHEMA_VERSION);
    assert_eq!(
        server.sessions().resume_unfinished_turns().await.unwrap(),
        [session.id]
    );
}

#[tokio::test]
async fn cancelled_preparation_cannot_consume_new_messages_after_queue_clear() {
    for exclusive in [false, true] {
        let directory = tempfile::tempdir().unwrap();
        let store = if exclusive {
            Persistence::open_exclusive(directory.path()).await.unwrap()
        } else {
            open_persistence(directory.path()).await.unwrap()
        };
        let meta = session("session");
        let id = &meta.id;
        let sessions = store.sessions();
        sessions.save(&meta).await.unwrap();
        sessions.claim_turn(id).await.unwrap();
        let queued = |text: &str| QueuedMessage {
            content: text.into(),
            selection: kraai_types::ModelSelection {
                provider_id: kraai_types::ProviderId::new("provider"),
                model_id: kraai_types::ModelId::new("model"),
                options: Default::default(),
            },
        };
        sessions.enqueue_message(id, &queued("old")).await.unwrap();
        sessions
            .sqlite_database()
            .transaction(|tx, _| {
                tx.execute("UPDATE queued_messages SET sequence = 100", [])?;
                Ok(())
            })
            .await
            .unwrap();
        let batch = sessions.queued_messages(id).await.unwrap();
        let through = batch.last().unwrap().sequence;
        assert!(sessions.clear_queued_messages(id).await.unwrap());
        let new = queued("new");
        assert_eq!(sessions.enqueue_message(id, &new).await.unwrap(), 1);
        let old = request("session", "old");
        store
            .conversations()
            .append_messages(
                id,
                None,
                vec![NewMessage {
                    id: MessageId::new("old"),
                    content: old.content,
                    status: old.status,
                    generation: None,
                    agent_profile_id: None,
                }],
                None,
                Some(through),
            )
            .await
            .unwrap();
        let remaining = sessions.queued_messages(id).await.unwrap();
        assert_eq!(remaining.len(), 1);
        let entry = remaining.first().unwrap();
        assert!(entry.sequence > through);
        assert_eq!(entry.message, new);
        sessions
            .remove_queued_messages(id, entry.sequence)
            .await
            .unwrap();
        sessions.enqueue_message(id, &queued("next")).await.unwrap();
        sessions
            .remove_queued_messages(id, entry.sequence)
            .await
            .unwrap();
        assert_eq!(
            sessions
                .queued_messages(id)
                .await
                .unwrap()
                .first()
                .unwrap()
                .message,
            queued("next")
        );
    }
}
