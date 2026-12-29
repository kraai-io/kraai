use super::SessionObservation;
use crate::{Persistence, SessionStore};
use kraai_types::SessionId;
use std::path::Path;

async fn open(directory: &Path) -> Persistence {
    Persistence::open_with_turn_lease(directory, kraai_test_support::OUTLIVES_ANY_TEST)
        .await
        .unwrap()
}

#[tokio::test]
async fn a_batch_matches_single_observations_and_keeps_an_unreadable_row_to_itself() {
    let directory = tempfile::tempdir().unwrap();
    let owner = open(directory.path()).await;
    let observer = open(directory.path()).await;
    let ids = ["running", "missing", "unreadable", "expired", "idle"].map(SessionId::new);
    let [running, _, _, expired, _] = &ids;
    for id in ids.iter().filter(|id| id.as_str() != "missing") {
        let session = crate::tests::session(id.as_str());
        owner.sessions().save(&session).await.unwrap();
    }
    for id in [running, expired] {
        owner.sessions().claim_turn(id).await.unwrap();
    }
    owner
        .sessions()
        .save_turn_timer(running, || Ok(Some("timer".into())))
        .await
        .unwrap();
    owner
        .sessions()
        .sqlite_database()
        .run(|writer, _| {
            writer.execute_batch(
                "UPDATE sessions SET lease_expires_at = 0 WHERE id = 'expired';
                 UPDATE sessions SET turn_timer = X'00' WHERE id = 'unreadable';",
            )?;
            Ok(())
        })
        .await
        .unwrap();

    for store in [owner.sessions(), observer.sessions()] {
        let batch = store.observe_all(ids.to_vec()).await.unwrap();
        assert_eq!(batch.len(), ids.len());
        for (id, observed) in ids.iter().zip(&batch) {
            match store.observe(id).await {
                Ok(single) => assert_eq!(observed.as_ref().unwrap(), &single),
                Err(error) => {
                    assert_eq!(id.as_str(), "unreadable");
                    assert_eq!(
                        observed.as_ref().unwrap_err().to_string(),
                        error.to_string()
                    );
                }
            }
        }
        let [
            Ok(Some(running)),
            Ok(None),
            Err(_),
            Ok(Some(expired)),
            Ok(Some(idle)),
        ] = batch.as_slice()
        else {
            panic!("unexpected batch: {batch:?}");
        };
        let state = |observation: &SessionObservation| {
            (observation.lease_active, observation.lease_expired)
        };
        assert_eq!(state(running), (true, false));
        assert_eq!(running.turn_timer.as_deref(), Some("timer"));
        assert_eq!(state(expired), (false, true));
        assert_eq!(state(idle), (false, false));
    }
}

#[tokio::test]
async fn an_empty_batch_does_not_read_the_database() {
    let directory = tempfile::tempdir().unwrap();
    let persistence = open(directory.path()).await;
    let sessions = persistence.sessions();
    sessions.sqlite_database().close().await.unwrap();
    assert!(sessions.observe_all(Vec::new()).await.unwrap().is_empty());
    assert!(
        sessions
            .observe_all(vec![SessionId::new("session")])
            .await
            .is_err()
    );
}

#[tokio::test]
async fn conversation_captures_the_queue_and_turn_for_each_reader() {
    let directory = tempfile::tempdir().unwrap();
    let owner = open(directory.path()).await;
    let observer = open(directory.path()).await;
    let session = crate::tests::session("snapshot");
    owner.sessions().save(&session).await.unwrap();
    let id = &session.id;
    owner.sessions().claim_turn(id).await.unwrap();
    owner
        .sessions()
        .enqueue_message(
            id,
            &crate::QueuedMessage {
                content: "pending".into(),
                selection: kraai_types::ModelSelection {
                    provider_id: kraai_types::ProviderId::new("provider"),
                    model_id: kraai_types::ModelId::new("model"),
                    options: Default::default(),
                },
            },
        )
        .await
        .unwrap();
    for (store, owns) in [(&owner, true), (&observer, false)] {
        let snapshot = store
            .messages()
            .read_conversation(id, 1)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(snapshot.status.owns_turn, owns);
        assert_eq!(snapshot.status.queued_messages, 1);
        assert_eq!(
            snapshot.status.observation,
            store.sessions().observe(id).await.unwrap()
        );
    }
    owner.sessions().clear_queued_messages(id).await.unwrap();
    owner
        .sessions()
        .release_turn_with_timer(id, "finished".into())
        .await
        .unwrap();
    let snapshot = observer
        .messages()
        .read_conversation(id, 1)
        .await
        .unwrap()
        .unwrap();
    assert!(!snapshot.status.owns_turn);
    assert_eq!(snapshot.status.queued_messages, 0);
    assert_eq!(
        snapshot.status.observation.unwrap().turn_timer.as_deref(),
        Some("finished")
    );
}

#[tokio::test]
async fn history_reads_keep_the_lease_state_at_the_start_of_the_snapshot() {
    let directory = tempfile::tempdir().unwrap();
    let owner = open(directory.path()).await;
    let observer = open(directory.path()).await;
    let session = crate::tests::session("renewing");
    let id = &session.id;
    owner.sessions().save(&session).await.unwrap();
    owner
        .sessions()
        .claim_turn_for(id, kraai_test_support::HANG_TIMEOUT)
        .await
        .unwrap();

    let db = observer.sessions().sqlite_database();
    let mut reader = rusqlite::Connection::open(directory.path().join("kraai.sqlite3")).unwrap();
    let snapshot = reader.transaction().unwrap();
    let status = super::read_snapshot_status(&snapshot, db.leases(), id).unwrap();
    let initial = status.observation.unwrap();
    assert!(!status.owns_turn);
    owner.sessions().renew_turn(id).await.unwrap();

    let after_expiry = initial.lease_expires_at + 1;
    let late = super::read_observation(&snapshot, id, after_expiry)
        .unwrap()
        .unwrap();
    assert!(late.lease_expired);
    assert!(initial.lease_active);
    snapshot.commit().unwrap();
    let renewed = super::read_observation(&reader, id, after_expiry)
        .unwrap()
        .unwrap();
    assert!(renewed.lease_active);
}
