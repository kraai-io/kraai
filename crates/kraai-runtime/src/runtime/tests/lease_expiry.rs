use std::time::Duration;

use kraai_test_support::hang_guard;

use super::harness::FullHistory as _;
use super::harness::{RuntimeTestHarness, ScriptedChunk, create_session_with_profile};
use crate::Event;
use kraai_persistence::SessionStore;

#[tokio::test]
async fn observers_refresh_on_expiry_without_a_revision_change_and_can_submit() {
    let observer = RuntimeTestHarness::new(vec![vec![ScriptedChunk::plain("reply")]]).await;
    let session = create_session_with_profile(&observer.handle, "test-profile").await;
    let owner = kraai_persistence::Persistence::open(&observer.data_dir)
        .await
        .unwrap();
    owner.sessions().claim_turn(&session).await.unwrap();
    assert!(observer.handle.load_session(session.clone()).await.unwrap());
    let before = observer
        .handle
        .get_session_snapshot(session.clone())
        .await
        .unwrap();
    assert!(before.session.is_running);
    assert!(before.profiles.profile_locked);
    let revision = owner
        .sessions()
        .observe(&session)
        .await
        .unwrap()
        .expect("lease")
        .revision;
    let connection = rusqlite::Connection::open(observer.data_dir.join("kraai.sqlite3")).unwrap();
    connection
        .busy_timeout(kraai_test_support::HANG_TIMEOUT)
        .unwrap();
    connection
        .execute(
            "UPDATE sessions SET lease_expires_at = 0 WHERE id = ?1",
            [session.as_str()],
        )
        .unwrap();
    let after = hang_guard(async {
        loop {
            let snapshot = observer
                .handle
                .get_session_snapshot(session.clone())
                .await?;
            if !snapshot.session.is_running {
                break Ok::<_, crate::RuntimeError>(snapshot);
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap()
    .unwrap();
    assert!(!after.session.is_running);
    assert!(!after.profiles.profile_locked);
    assert_eq!(
        owner
            .sessions()
            .observe(&session)
            .await
            .unwrap()
            .expect("lease")
            .revision,
        revision
    );
    observer
        .handle
        .send_message(
            session.clone(),
            "new turn".into(),
            "mock-model".into(),
            "mock".into(),
            Default::default(),
        )
        .await
        .unwrap();
    observer.events.wait_for("turn completion", |events| events.iter().any(|event| matches!(event, Event::TurnCompleted { session_id } if session_id == &session))).await;
    observer.shutdown().await;
}

#[tokio::test]
async fn startup_recovers_sessions_whose_owner_stopped_mid_stream() {
    let directory = std::env::temp_dir().join(format!(
        "kraai-startup-sweep-{}-{}",
        std::process::id(),
        ulid::Ulid::generate()
    ));
    let session = kraai_types::SessionId::new("crashed");
    {
        let crashed = kraai_persistence::Persistence::open(&directory)
            .await
            .unwrap();
        crashed
            .sessions()
            .save(&kraai_persistence::SessionMeta {
                revision: 0,
                id: session.clone(),
                tip_id: None,
                workspace_dir: directory.join("workspace"),
                created_at: 1,
                updated_at: 1,
                title: None,
                selected_profile_id: Some("test-profile".into()),
                selected_model: None,
                forked_from: Vec::new(),
            })
            .await
            .unwrap();
        crashed.sessions().claim_turn(&session).await.unwrap();
        crashed
            .conversations()
            .append_messages(
                &session,
                None,
                vec![kraai_persistence::NewMessage {
                    id: kraai_types::MessageId::new("partial"),
                    content: kraai_types::ConversationItem::Assistant { items: Vec::new() },
                    status: kraai_types::MessageStatus::Streaming {
                        stream_id: kraai_types::StreamId::new("stream"),
                    },
                    agent_profile_id: None,
                    generation: None,
                }],
                None,
                None,
            )
            .await
            .unwrap();
    }
    let connection = rusqlite::Connection::open(directory.join("kraai.sqlite3")).unwrap();
    connection
        .execute(
            "UPDATE sessions SET lease_expires_at = 0 WHERE id = ?1",
            [session.as_str()],
        )
        .unwrap();

    let restarted = RuntimeTestHarness::new_shared(Vec::new(), directory.clone()).await;
    assert!(
        restarted
            .handle
            .get_chat_history(session.clone())
            .await
            .is_empty()
    );
    let lease_active: bool = connection
        .query_row(
            "SELECT lease_active FROM sessions WHERE id = ?1",
            [session.as_str()],
            |row| row.get(0),
        )
        .unwrap();
    assert!(!lease_active);
    restarted.shutdown().await;
    tokio::fs::remove_dir_all(directory).await.unwrap();
}

#[test]
fn a_timer_left_running_by_an_expired_lease_stops_at_the_expiry() {
    let now = std::time::Instant::now();
    let mut running = crate::TurnTimer::default();
    running.start(
        now.checked_sub(Duration::from_secs(60))
            .expect("clock too early"),
    );
    let expired_at = std::time::SystemTime::now()
        .checked_sub(Duration::from_secs(30))
        .expect("clock too early");
    let mut observation = kraai_persistence::SessionObservation {
        revision: 0,
        lease_active: true,
        lease_expired: false,
        lease_expires_at: i64::try_from(
            expired_at
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
        )
        .unwrap(),
        turn_timer: Some(serde_json::to_string(&running).unwrap()),
    };
    let session = kraai_types::SessionId::new("session");
    let stored = crate::runtime::session_maintenance::stored_turn_timer(&session, &observation);
    assert!(stored.is_some_and(|timer| timer.elapsed(now).is_some()));

    observation.lease_active = false;
    let stopped = crate::runtime::session_maintenance::stored_turn_timer(&session, &observation)
        .expect("missing timer");
    assert_eq!(stopped.elapsed(std::time::Instant::now()), None);
    assert!(stopped.last_duration().is_some_and(|duration| {
        duration >= Duration::from_secs(29) && duration <= Duration::from_secs(31)
    }));
}

#[test]
fn observers_wait_for_a_missed_renewal_before_taking_over_an_expired_lease() {
    use crate::runtime::session_maintenance::ExpiredLeases;
    use kraai_persistence::LEASE_RENEWAL_INTERVAL;

    let session = kraai_types::SessionId::new("session");
    let mut leases = ExpiredLeases::default();
    let start = std::time::Instant::now();
    let at = |intervals: u32| start + LEASE_RENEWAL_INTERVAL * intervals;
    assert!(!leases.ready_for_takeover(&session, true, at(0)));
    assert!(!leases.ready_for_takeover(&session, true, at(1)));
    assert!(!leases.ready_for_takeover(&session, false, at(2)));
    assert!(!leases.ready_for_takeover(&session, true, at(3)));
    assert!(!leases.ready_for_takeover(&session, true, at(4)));
    assert!(leases.ready_for_takeover(&session, true, at(5)));
    assert!(!leases.ready_for_takeover(&session, true, at(5)));
}

async fn paused_observer(
    count: usize,
) -> (
    RuntimeTestHarness,
    kraai_persistence::Persistence,
    Vec<kraai_types::SessionId>,
) {
    let observer = RuntimeTestHarness::new(Vec::new()).await;
    for task in &observer.maintenance_tasks {
        task.abort();
    }
    let owner = kraai_persistence::Persistence::open_with_turn_lease(
        &observer.data_dir,
        kraai_test_support::OUTLIVES_ANY_TEST,
    )
    .await
    .unwrap();
    let mut sessions = Vec::new();
    for _ in 0..count {
        let session = create_session_with_profile(&observer.handle, "test-profile").await;
        let observation = owner.sessions().observe(&session).await.unwrap().unwrap();
        observer
            .runtime
            .observed_sessions
            .open(session.clone(), observation, |_| true);
        sessions.push(session);
    }
    (observer, owner, sessions)
}

async fn poll(
    observer: &RuntimeTestHarness,
    expired_leases: &mut crate::runtime::session_maintenance::ExpiredLeases,
) -> Vec<Event> {
    let mut receiver = observer.runtime.event_tx.subscribe();
    observer
        .runtime
        .changed_sessions(expired_leases)
        .await
        .report(&observer.runtime, expired_leases)
        .await;
    let mut events = Vec::new();
    while let Ok(event) = receiver.try_recv() {
        events.push(event.event);
    }
    events
}

fn updated(events: &[Event], session: &kraai_types::SessionId) -> bool {
    events
        .iter()
        .any(|event| matches!(event, Event::HistoryUpdated { session_id } if session_id == session))
}

fn failed(events: &[Event], session: &kraai_types::SessionId) -> bool {
    events.iter().any(
        |event| matches!(event, Event::SessionError { session_id, .. } if session_id == session),
    )
}

#[tokio::test]
async fn one_poll_reports_each_session_by_its_own_state() {
    let (observer, owner, sessions) = paused_observer(5).await;
    let [foreign, local, deleted, unreadable, idle] = sessions.as_slice() else {
        panic!("five sessions must be created");
    };
    owner.sessions().claim_turn(foreign).await.unwrap();
    observer
        .runtime
        .session_store
        .claim_turn(local)
        .await
        .unwrap();
    owner.sessions().delete(deleted).await.unwrap();
    let connection = rusqlite::Connection::open(observer.data_dir.join("kraai.sqlite3")).unwrap();
    connection
        .busy_timeout(kraai_test_support::HANG_TIMEOUT)
        .unwrap();
    connection
        .execute(
            "UPDATE sessions SET turn_timer = X'00' WHERE id = ?1",
            [unreadable.as_str()],
        )
        .unwrap();

    let mut expired_leases = Default::default();
    let events = poll(&observer, &mut expired_leases).await;
    assert_eq!(
        sessions
            .iter()
            .map(|session| (updated(&events, session), failed(&events, session)))
            .collect::<Vec<_>>(),
        [
            (true, false),
            (false, false),
            (true, false),
            (false, true),
            (false, false),
        ]
    );
    let watched = observer.runtime.observed_sessions.watched();
    assert!(!watched.iter().any(|(session, _)| session == deleted));
    assert_eq!(watched.len(), 4);

    connection
        .execute(
            "UPDATE sessions SET turn_timer = NULL WHERE id = ?1",
            [unreadable.as_str()],
        )
        .unwrap();
    assert!(
        observer
            .runtime
            .session_store
            .release_turn(local)
            .await
            .unwrap()
    );
    owner.sessions().claim_turn(local).await.unwrap();
    owner.sessions().release_turn(foreign).await.unwrap();
    observer
        .runtime
        .session_store
        .claim_turn(foreign)
        .await
        .unwrap();
    let events = poll(&observer, &mut expired_leases).await;
    assert!(updated(&events, local));
    for session in [foreign, unreadable, idle] {
        assert!(!updated(&events, session) && !failed(&events, session));
    }
    assert!(
        observer
            .runtime
            .changed_sessions(&mut expired_leases)
            .await
            .sessions()
            .is_empty()
    );
    observer.shutdown().await;
}

#[tokio::test]
async fn a_poll_that_cannot_read_reports_every_session_and_keeps_watching() {
    let (observer, _owner, sessions) = paused_observer(2).await;
    observer
        .runtime
        .session_store
        .sqlite_database()
        .close()
        .await
        .unwrap();
    let events = poll(&observer, &mut Default::default()).await;
    assert!(sessions.iter().all(|session| failed(&events, session)));
    assert_eq!(observer.runtime.observed_sessions.watched().len(), 2);
    observer.shutdown().await;
}

#[tokio::test]
async fn sessions_reported_after_the_first_use_their_latest_state() {
    let (observer, owner, sessions) = paused_observer(2).await;
    for session in &sessions {
        owner.sessions().claim_turn(session).await.unwrap();
    }
    let mut expired_leases = Default::default();
    let changed = observer.runtime.changed_sessions(&mut expired_leases).await;
    let order = changed.sessions();
    let [_, last] = order.as_slice() else {
        panic!("both sessions must have changed");
    };
    owner.sessions().release_turn(last).await.unwrap();
    changed.report(&observer.runtime, &mut expired_leases).await;

    let latest = owner.sessions().observe(last).await.unwrap().unwrap();
    assert!(!latest.lease_active);
    let watched = observer.runtime.observed_sessions.watched();
    assert!(
        watched
            .iter()
            .any(|(session, observed)| session == last && observed.observation == latest)
    );
    assert!(
        observer
            .runtime
            .changed_sessions(&mut expired_leases)
            .await
            .sessions()
            .is_empty()
    );
    observer.shutdown().await;
}

#[tokio::test]
async fn a_takeover_leaves_a_lease_that_was_renewed_after_the_batch() {
    let (observer, owner, sessions) = paused_observer(2).await;
    for session in &sessions {
        owner.sessions().claim_turn(session).await.unwrap();
    }
    let connection = rusqlite::Connection::open(observer.data_dir.join("kraai.sqlite3")).unwrap();
    connection
        .busy_timeout(kraai_test_support::HANG_TIMEOUT)
        .unwrap();
    connection
        .execute("UPDATE sessions SET lease_expires_at = 0", [])
        .unwrap();
    let mut expired_leases = crate::runtime::session_maintenance::ExpiredLeases::default();
    let expired_since = std::time::Instant::now()
        .checked_sub(kraai_persistence::LEASE_RENEWAL_INTERVAL * 2)
        .expect("clock too early");
    for session in &sessions {
        assert!(!expired_leases.ready_for_takeover(session, true, expired_since));
    }
    let changed = observer.runtime.changed_sessions(&mut expired_leases).await;
    let order = changed.sessions();
    let [first, last] = order.as_slice() else {
        panic!("both sessions must have changed");
    };
    owner.sessions().renew_turn(last).await.unwrap();
    changed.report(&observer.runtime, &mut expired_leases).await;

    let recovered = owner.sessions().observe(first).await.unwrap().unwrap();
    assert!(!recovered.lease_active && !recovered.lease_expired);
    assert!(!owner.sessions().owns_turn(first).await.unwrap());
    assert!(owner.sessions().owns_turn(last).await.unwrap());
    let kept = owner.sessions().observe(last).await.unwrap().unwrap();
    assert!(kept.lease_active);
    let watched = observer.runtime.observed_sessions.watched();
    assert!(
        watched
            .iter()
            .any(|(session, observed)| session == last && observed.observation == kept)
    );
    observer.shutdown().await;
}
