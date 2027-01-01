use std::collections::VecDeque;
use std::time::Duration;

use color_eyre::eyre::Result;
use kraai_provider_core::{ProviderManager, ProviderStreamEvent};
use kraai_test_support::hang_guard;
use kraai_types::{AssistantPhase, ProviderId, ScriptCall, SessionId, ToolCallId};
use tokio::sync::{Mutex, mpsc};

use super::harness::{RuntimeTestHarness, create_session_with_profile};
use super::shared_sessions::ControlledProvider;
use crate::Event;

type Reply = mpsc::UnboundedSender<Result<ProviderStreamEvent>>;

async fn owner() -> (RuntimeTestHarness, SessionId, Reply) {
    let (reply, receiver) = mpsc::unbounded_channel();
    let mut providers = ProviderManager::new();
    providers.register_provider(
        ProviderId::new("mock"),
        Box::new(ControlledProvider {
            events: Mutex::new(VecDeque::from([receiver])),
        }),
    );
    let owner = RuntimeTestHarness::new_with_parts(providers).await;
    let session = create_session_with_profile(&owner.handle, "test-profile").await;
    (owner, session, reply)
}

async fn observer(owner: &RuntimeTestHarness, session: &SessionId) -> RuntimeTestHarness {
    let observer = RuntimeTestHarness::new_shared(Vec::new(), owner.data_dir.clone()).await;
    assert!(observer.handle.load_session(session.clone()).await.unwrap());
    observer
}

async fn start_turn(owner: &RuntimeTestHarness, session: &SessionId) {
    owner
        .handle
        .send_message(
            session.clone(),
            "prompt".into(),
            "mock-model".into(),
            "mock".into(),
            Default::default(),
        )
        .await
        .unwrap();
}

async fn stream(
    owner: &RuntimeTestHarness,
    observers: &[&RuntimeTestHarness],
    session: &SessionId,
    reply: &Reply,
    text: &str,
) {
    reply
        .send(Ok(ProviderStreamEvent::TextDelta {
            item_id: "text".into(),
            phase: AssistantPhase::FinalAnswer,
            delta: text.into(),
        }))
        .unwrap();
    hang_guard(async {
        while !stored(observers[0], session, text).await {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    for observer in observers {
        catch_up(owner, observer, session).await;
    }
}

async fn stored(observer: &RuntimeTestHarness, session: &SessionId, text: &str) -> bool {
    let manager = &observer.runtime.agent_manager;
    let reader = manager.capture_session_snapshot(session).await.unwrap();
    let history = reader.load().await.unwrap().history;
    history
        .values()
        .any(|message| message.display_text().ends_with(text))
}

async fn revision(owner: &RuntimeTestHarness, session: &SessionId) -> i64 {
    let observation = owner.runtime.session_store.observe(session).await.unwrap();
    observation.unwrap().revision
}

async fn catch_up(owner: &RuntimeTestHarness, observer: &RuntimeTestHarness, session: &SessionId) {
    let stored = revision(owner, session).await;
    hang_guard(async {
        loop {
            let watched = observer.runtime.observed_sessions.watched();
            if watched.iter().any(|(watched, observed)| {
                watched == session && observed.observation.revision >= stored
            }) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}

fn updates(observer: &RuntimeTestHarness, session: &SessionId) -> usize {
    observer
        .events
        .snapshot()
        .iter()
        .filter(
            |event| matches!(event, Event::HistoryUpdated { session_id } if session_id == session),
        )
        .count()
}

async fn wait_until_listed(
    observer: &RuntimeTestHarness,
    session: &SessionId,
    expected: impl Fn(&crate::Session) -> bool,
) {
    hang_guard(async {
        loop {
            let seen = updates(observer, session);
            let sessions = observer.handle.list_sessions().await.unwrap();
            if sessions
                .iter()
                .any(|listed| &listed.id == session && expected(listed))
            {
                break;
            }
            while updates(observer, session) == seen {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn a_closed_session_reports_only_changes_of_its_activity() {
    let (owner, session, reply) = owner().await;
    let left = observer(&owner, &session).await;
    let stayed = observer(&owner, &session).await;
    left.handle.close_session(session.clone()).await.unwrap();
    left.handle
        .get_session_snapshot(session.clone())
        .await
        .unwrap();

    start_turn(&owner, &session).await;
    wait_until_listed(&left, &session, |listed| {
        listed.is_running && listed.is_streaming
    })
    .await;
    stream(&owner, &[&left, &stayed], &session, &reply, "0").await;
    let (left_before, stayed_before) = (updates(&left, &session), updates(&stayed, &session));
    for text in ["1", "2", "3", "4", "5", "6"] {
        stream(&owner, &[&left, &stayed], &session, &reply, text).await;
    }
    drop(reply);
    wait_until_listed(&left, &session, |listed| !listed.is_running).await;
    assert!(updates(&left, &session) - left_before <= 2);
    stayed
        .events
        .wait_for("an update for every change", |_| {
            updates(&stayed, &session) >= stayed_before + 6
        })
        .await;
    left.shutdown().await;
    stayed.shutdown().await;
    owner.shutdown().await;
}

#[tokio::test]
async fn a_closed_session_reports_activity_that_comes_without_a_new_revision() {
    let (owner, session, reply) = owner().await;
    let observer = observer(&owner, &session).await;
    start_turn(&owner, &session).await;
    stream(&owner, &[&observer], &session, &reply, "0").await;
    owner.runtime.event_tx.finish_turn(&session);
    let last = owner.runtime.event_tx.turn_snapshot(&session).timer;
    observer
        .events
        .wait_for("the last change of the open session", |events| {
            events.iter().any(
                |event| matches!(event, Event::TurnTimingChanged { timer, .. } if *timer == last),
            )
        })
        .await;
    observer
        .handle
        .close_session(session.clone())
        .await
        .unwrap();
    let before = updates(&observer, &session);
    owner.runtime.event_tx.resume_timer(&session);
    observer
        .events
        .wait_for("the activity", |_| updates(&observer, &session) > before)
        .await;
    drop(reply);
    observer.shutdown().await;
    owner.shutdown().await;
}

#[tokio::test]
async fn a_client_that_returns_to_a_session_gets_what_it_missed_and_what_follows() {
    let (owner, session, reply) = owner().await;
    let observer = observer(&owner, &session).await;
    start_turn(&owner, &session).await;
    observer
        .handle
        .close_session(session.clone())
        .await
        .unwrap();
    stream(&owner, &[&observer], &session, &reply, "missed").await;
    assert!(observer.handle.load_session(session.clone()).await.unwrap());
    let snapshot = observer
        .handle
        .get_session_snapshot(session.clone())
        .await
        .unwrap();
    assert!(
        snapshot
            .history
            .values()
            .any(|message| message.display_text() == "missed")
    );
    let before = updates(&observer, &session);
    stream(&owner, &[&observer], &session, &reply, " and seen").await;
    observer
        .events
        .wait_for("an update after returning", |_| {
            updates(&observer, &session) > before
        })
        .await;
    drop(reply);
    observer.shutdown().await;
    owner.shutdown().await;
}

#[tokio::test]
async fn a_closed_session_that_waits_for_approval_is_listed_as_waiting() {
    let (owner, session, reply) = owner().await;
    let observer = observer(&owner, &session).await;
    observer
        .handle
        .close_session(session.clone())
        .await
        .unwrap();
    start_turn(&owner, &session).await;
    wait_until_listed(&observer, &session, |listed| listed.is_streaming).await;
    reply
        .send(Ok(ProviderStreamEvent::ScriptCall(ScriptCall {
            call_id: ToolCallId::new("call"),
            name: "kraai_nushell".into(),
            input: "# timeout=30sec permissions=workspace-write\nprint hello".into(),
            arguments_error: None,
            rewrite: None,
        })))
        .unwrap();
    drop(reply);
    wait_until_listed(&observer, &session, |listed| listed.waiting_for_approval).await;
    observer.shutdown().await;
    owner.shutdown().await;
}

#[tokio::test]
async fn closing_a_session_keeps_it_open_for_its_subscribers() {
    let (owner, session, reply) = owner().await;
    let observer = observer(&owner, &session).await;
    let subscription = observer.handle.subscribe_session(&session);
    start_turn(&owner, &session).await;
    observer
        .handle
        .close_session(session.clone())
        .await
        .unwrap();
    stream(&owner, &[&observer], &session, &reply, "0").await;
    let before = updates(&observer, &session);
    for text in ["1", "2", "3", "4"] {
        stream(&owner, &[&observer], &session, &reply, text).await;
    }
    observer
        .events
        .wait_for("updates for the subscriber", |_| {
            updates(&observer, &session) >= before + 4
        })
        .await;
    drop((subscription, reply));
    observer.shutdown().await;
    owner.shutdown().await;
}

#[tokio::test]
async fn a_closed_session_is_listed_as_stopped_when_its_owner_dies() {
    let (owner, session, reply) = owner().await;
    let observer = observer(&owner, &session).await;
    observer
        .handle
        .close_session(session.clone())
        .await
        .unwrap();
    start_turn(&owner, &session).await;
    wait_until_listed(&observer, &session, |listed| listed.is_running).await;
    let connection = rusqlite::Connection::open(owner.data_dir.join("kraai.sqlite3")).unwrap();
    connection
        .busy_timeout(kraai_test_support::HANG_TIMEOUT)
        .unwrap();
    connection
        .execute(
            "UPDATE sessions SET lease_expires_at = 0 WHERE id = ?1",
            [session.as_str()],
        )
        .unwrap();
    wait_until_listed(&observer, &session, |listed| !listed.is_running).await;
    drop(reply);
    observer.shutdown().await;
    owner.shutdown().await;
}
