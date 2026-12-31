use std::sync::atomic::Ordering;

use kraai_persistence::LEASE_DURATION;
use nix::sys::signal::{Signal, kill};
use nix::unistd::Pid;
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};

use super::{Client, assert_reply, server_lock, server_pid, wait_for_exit};
use crate::recovery::assert_one_cancelled_approval;
use crate::support::{Harness, Reply, text_prompt};

fn turn_state(harness: &Harness, session: &str) -> (bool, String) {
    Connection::open_with_flags(
        harness.root.path().join("state/data/kraai.sqlite3"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap()
    .query_row(
        "SELECT lease_active, tip_id FROM sessions WHERE id = ?1",
        [session],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
    .unwrap()
}

async fn interrupt_live_client(
    harness: &mut Harness,
    session: &str,
    interrupted: fn(&Value) -> bool,
) -> Vec<Value> {
    harness
        .send(json!({
            "jsonrpc":"2.0","id":42,"method":"session/prompt",
            "params":text_prompt(session, "Interrupted task")
        }))
        .await;
    let mut messages = harness.until(interrupted).await;
    let pid = server_pid(harness);
    let lock = server_lock(harness);
    kill(Pid::from_raw(i32::try_from(pid).unwrap()), Signal::SIGKILL).unwrap();
    wait_for_exit(lock).await;
    messages.extend(harness.until(|message| message["id"] == 42).await);
    assert!(
        messages.last().unwrap()["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("Shared runtime disconnected")),
        "{messages:?}"
    );
    messages
}

#[tokio::test]
async fn two_live_clients_reconnect_to_one_replacement_server() {
    let mut harness = Harness::new(vec![
        Reply::Streaming,
        Reply::Streaming,
        "Resumed".into(),
        "Resumed".into(),
        "Still running".into(),
    ])
    .await;
    let mut peer = Client::spawn(harness.root.path());
    let mut sessions = Vec::new();
    for _ in 0..2 {
        harness.initialize().await;
        let session = harness.session().await;
        harness
            .send(json!({"jsonrpc":"2.0","id":2,"method":"session/prompt","params":text_prompt(&session, "Begin")}))
            .await;
        harness
            .until(|message| {
                message.pointer("/params/update/content/text") == Some(&json!("partial"))
            })
            .await;
        sessions.push(session);
        peer = peer.activate(&mut harness);
    }
    let original = server_pid(&harness);
    let lock = server_lock(&harness);
    kill(
        Pid::from_raw(i32::try_from(original).unwrap()),
        Signal::SIGKILL,
    )
    .unwrap();
    wait_for_exit(lock).await;
    for _ in 0..2 {
        let stopped = harness.until(|message| message["id"] == 2).await;
        assert!(
            stopped.last().unwrap().get("error").is_some(),
            "{stopped:?}"
        );
        peer = peer.activate(&mut harness);
    }
    let launch = std::fs::File::options()
        .read(true)
        .write(true)
        .open(harness.root.path().join("state/shared-runtime/launch.lock"))
        .unwrap();
    launch.try_lock().unwrap();
    for session in &sessions {
        harness
            .send(json!({"jsonrpc":"2.0","id":3,"method":"session/prompt","params":text_prompt(session, "Resume")}))
            .await;
        peer = peer.activate(&mut harness);
    }
    drop(launch);

    let mut replacement = None;
    for session in &sessions {
        let resumed = harness.until(|message| message["id"] == 3).await;
        assert_eq!(
            resumed.last().unwrap()["result"]["stopReason"],
            "end_turn",
            "{resumed:?}"
        );
        assert!(
            resumed.iter().any(|message| {
                message["params"]["sessionId"] == *session
                    && message.pointer("/params/update/content/text") == Some(&json!("Resumed"))
            }),
            "{resumed:?}"
        );
        let pid = server_pid(&harness);
        assert_ne!(pid, original);
        assert_eq!(*replacement.get_or_insert(pid), pid);
        peer = peer.activate(&mut harness);
    }
    let lock = server_lock(&harness);
    harness.stop().await;
    peer.activate(&mut harness);
    assert_reply(&mut harness, &sessions[1], "Still running").await;
    assert_eq!(Some(server_pid(&harness)), replacement);
    assert_eq!(harness.model_requests.load(Ordering::SeqCst), 5);
    harness.stop().await;
    wait_for_exit(lock).await;
}

#[tokio::test]
async fn live_client_resumes_the_loaded_thread_without_replaying_the_prompt() {
    let mut harness = Harness::new(vec![
        "Earlier reply".into(),
        Reply::Streaming,
        "Resumed".into(),
    ])
    .await;
    harness.initialize_like_t3_code().await;
    let session = harness.session().await;
    assert_reply(&mut harness, &session, "Earlier reply").await;
    let loaded = harness.load_session(&session, 3).await;
    assert!(loaded.last().unwrap().get("result").is_some(), "{loaded:?}");
    interrupt_live_client(&mut harness, &session, |message| {
        message.pointer("/params/update/content/text") == Some(&json!("partial"))
    })
    .await;
    assert_reply(&mut harness, &session, "Resumed").await;
    assert_eq!(harness.model_requests.load(Ordering::SeqCst), 3);
    let replay = harness.load_session(&session, 4).await;
    let texts: Vec<_> = replay
        .iter()
        .filter_map(|message| message.pointer("/params/update/content/text")?.as_str())
        .collect();
    assert_eq!(
        texts,
        [
            "Run the task",
            "Earlier reply",
            "Interrupted task",
            "Run the task",
            "Resumed"
        ]
    );
    harness.stop().await;
}

#[tokio::test]
async fn live_client_reloading_on_reconnect_replays_missed_turns_only_once() {
    let mut harness = Harness::new(vec![Reply::Streaming, "Elsewhere".into()]).await;
    harness.initialize().await;
    let session = harness.session().await;
    interrupt_live_client(&mut harness, &session, |message| {
        message.pointer("/params/update/content/text") == Some(&json!("partial"))
    })
    .await;

    let original = Client::spawn(harness.root.path()).activate(&mut harness);
    harness.initialize().await;
    let loaded = harness.load_session(&session, 1).await;
    assert!(loaded.last().unwrap().get("result").is_some(), "{loaded:?}");
    assert_reply(&mut harness, &session, "Elsewhere").await;
    let other = original.activate(&mut harness);
    let replay = harness.load_session(&session, 3).await;
    assert!(replay.last().unwrap().get("result").is_some(), "{replay:?}");
    let text: Vec<_> = replay
        .iter()
        .filter_map(|message| message.pointer("/params/update/content/text")?.as_str())
        .collect();
    assert_eq!(text, ["Interrupted task", "Run the task", "Elsewhere"]);
    harness.stop().await;
    other.activate(&mut harness);
    harness.stop().await;
}

#[tokio::test]
async fn live_client_does_not_echo_its_queued_steering_message_after_reconnect() {
    let mut harness = Harness::new(vec![Reply::Streaming, "Resumed".into()]).await;
    harness.initialize().await;
    let session = harness.session().await;
    harness
        .send(json!({"jsonrpc":"2.0","id":2,"method":"session/prompt","params":text_prompt(&session, "Begin")}))
        .await;
    harness
        .until(|message| message.pointer("/params/update/content/text") == Some(&json!("partial")))
        .await;
    harness
        .send(json!({"jsonrpc":"2.0","id":3,"method":"session/prompt","params":text_prompt(&session, "Change course")}))
        .await;
    let first = harness.until(|message| message["id"] == 2).await;
    assert_eq!(first.last().unwrap()["result"]["stopReason"], "end_turn");

    let pid = server_pid(&harness);
    let lock = server_lock(&harness);
    kill(Pid::from_raw(i32::try_from(pid).unwrap()), Signal::SIGKILL).unwrap();
    wait_for_exit(lock).await;
    let stopped = harness.until(|message| message["id"] == 3).await;
    assert!(
        stopped.last().unwrap().get("error").is_some(),
        "{stopped:?}"
    );

    let next = harness
        .request(4, "session/prompt", text_prompt(&session, "Continue"))
        .await;
    assert_eq!(
        next.last().unwrap()["result"]["stopReason"],
        "end_turn",
        "{next:?}"
    );
    assert_eq!(
        crate::support::updates(&next, "user_message_chunk").count(),
        0,
        "{next:?}"
    );
    let requests = harness.provider_payloads.lock().await;
    assert_eq!(requests.len(), 2);
    let sent = requests[1].to_string();
    assert_eq!(sent.matches("Change course").count(), 1, "{sent}");
    assert!(sent.contains("Continue"));
    drop(requests);
    harness.stop().await;
}

#[tokio::test]
async fn live_client_reconnects_idle_session_observers_with_the_active_thread() {
    let mut harness = Harness::new(vec![Reply::Streaming, "Resumed".into()]).await;
    harness.initialize().await;
    let idle = harness.session().await;
    let active = harness.session().await;
    interrupt_live_client(&mut harness, &active, |message| {
        message.pointer("/params/update/content/text") == Some(&json!("partial"))
    })
    .await;
    assert_reply(&mut harness, &active, "Resumed").await;
    let writer = super::runtime(&harness);
    writer
        .set_session_model(
            kraai_types::SessionId::new(&idle),
            kraai_types::ModelSelection {
                model_id: kraai_types::ModelId::new("mock-alternate"),
                provider_id: kraai_types::ProviderId::new("mock"),
                options: Default::default(),
            },
        )
        .await
        .unwrap();
    harness
        .until(|message| {
            let params = &message["params"];
            params["sessionId"] == idle
                && params["update"]["sessionUpdate"] == "config_option_update"
                && params["update"]["configOptions"]
                    .as_array()
                    .is_some_and(|options| {
                        options.iter().any(|option| {
                            option["id"] == "model"
                                && option["currentValue"] == "4:mock:mock-alternate"
                        })
                    })
        })
        .await;
    writer.shutdown().await.unwrap();
    harness.stop().await;
}

#[tokio::test]
async fn live_client_drops_the_dead_servers_approval_and_resumes_once() {
    let mut harness = Harness::new(vec![
        Reply::Script("# timeout=10min permissions=no-sandbox\nprint 'must-not-run'".into()),
        "Resumed".into(),
    ])
    .await;
    harness.initialize().await;
    let session = harness.session().await;
    let interrupted = interrupt_live_client(&mut harness, &session, |message| {
        message["method"] == "session/request_permission"
    })
    .await;
    let permission = interrupted
        .iter()
        .find(|message| message["method"] == "session/request_permission")
        .unwrap();
    harness
        .send(json!({
            "jsonrpc":"2.0","id":permission["id"],
            "result":{"outcome":{"outcome":"selected","optionId":"allow"}}
        }))
        .await;
    let resumed = harness
        .request(3, "session/prompt", text_prompt(&session, "Continue"))
        .await;
    assert_eq!(
        resumed.last().unwrap()["result"]["stopReason"],
        "end_turn",
        "{resumed:?}"
    );
    assert!(
        resumed.iter().any(
            |message| message.pointer("/params/update/content/text") == Some(&json!("Resumed"))
        )
    );
    assert_one_cancelled_approval(&resumed);
    assert_eq!(harness.model_requests.load(Ordering::SeqCst), 2);
    harness.stop().await;
}

async fn crash_and_resume(
    harness: &mut Harness,
    session: &str,
    interrupted: fn(&Value) -> bool,
) -> Vec<Value> {
    harness
        .send(json!({
            "jsonrpc":"2.0","id":2,"method":"session/prompt",
            "params":text_prompt(session, "Interrupted task")
        }))
        .await;
    harness.until(interrupted).await;
    let (active, abandoned_tip) = turn_state(harness, session);
    assert!(active);
    let pid = server_pid(harness);
    let lock = server_lock(harness);

    tokio::time::timeout(LEASE_DURATION / 2, async {
        kill(Pid::from_raw(i32::try_from(pid).unwrap()), Signal::SIGKILL).unwrap();
        wait_for_exit(lock).await;
        drop(Client::spawn(harness.root.path()).activate(harness));
        harness.initialize().await;
        assert_ne!(server_pid(harness), pid);
        let (active, recovered_tip) = turn_state(harness, session);
        assert!(!active);
        assert_ne!(recovered_tip, abandoned_tip);

        let replay = harness.load_session(session, 1).await;
        assert!(replay.last().unwrap().get("result").is_some(), "{replay:?}");
        assert_eq!(harness.model_requests.load(Ordering::SeqCst), 1);
        assert_reply(harness, session, "Resumed").await;
        assert_eq!(harness.model_requests.load(Ordering::SeqCst), 2);
        replay
    })
    .await
    .expect("restarting and resuming must not wait for lease expiry")
}

#[tokio::test]
async fn server_crash_discards_the_partial_stream_before_load() {
    let mut harness = Harness::new(vec![Reply::Streaming, "Resumed".into()]).await;
    harness.initialize().await;
    let session = harness.session().await;
    let replay = crash_and_resume(&mut harness, &session, |message| {
        message.pointer("/params/update/content/text") == Some(&json!("partial"))
    })
    .await;
    let texts: Vec<_> = replay
        .iter()
        .filter_map(|message| message.pointer("/params/update/content/text")?.as_str())
        .collect();
    assert_eq!(texts, ["Interrupted task"]);
    let payloads = harness.provider_payloads.lock().await;
    let history = payloads.last().unwrap()["messages"].as_array().unwrap();
    assert!(!history.iter().any(|message| message["role"] == "assistant"));
    drop(payloads);
    harness.stop().await;
}

#[tokio::test]
async fn server_crash_settles_a_pending_approval_once_across_restarts() {
    let mut harness = Harness::new(vec![
        Reply::Script("# timeout=10min permissions=no-sandbox\nprint 'must-not-run'".into()),
        "Resumed".into(),
    ])
    .await;
    harness.initialize().await;
    let session = harness.session().await;
    let replay = crash_and_resume(&mut harness, &session, |message| {
        message["method"] == "session/request_permission"
    })
    .await;
    assert_one_cancelled_approval(&replay);

    let lock = server_lock(&harness);
    harness.stop().await;
    wait_for_exit(lock).await;
    harness.restart().await;
    harness.initialize().await;
    let replay = harness.load_session(&session, 1).await;
    assert!(replay.last().unwrap().get("result").is_some(), "{replay:?}");
    assert_one_cancelled_approval(&replay);
    assert_eq!(harness.model_requests.load(Ordering::SeqCst), 2);
    harness.stop().await;
}
