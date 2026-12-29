use std::sync::atomic::Ordering;

use kraai_persistence::LEASE_DURATION;
use nix::sys::signal::{Signal, kill};
use nix::unistd::Pid;
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};

use super::{Client, assert_reply, server_lock, server_pid, wait_for_exit};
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

fn assert_one_cancelled_approval(replay: &[Value]) {
    assert!(
        !replay
            .iter()
            .any(|message| message["method"] == "session/request_permission")
    );
    let mut results = replay
        .iter()
        .filter(|message| message["params"]["update"]["sessionUpdate"] == "tool_call_update");
    let result = results.next().expect("missing recovered tool result");
    assert!(results.next().is_none(), "{replay:?}");
    assert_eq!(result["params"]["update"]["status"], "failed");
    assert!(
        result
            .pointer("/params/update/content/0/content/text")
            .and_then(Value::as_str)
            .is_some_and(|text| text.contains("status=\"cancelled\"")),
        "{result}"
    );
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
