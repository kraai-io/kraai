use std::fs::{File, TryLockError};
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use kraai_test_support::hang_guard;
use serde_json::json;
use tokio::io::BufReader;
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

use crate::support::{Harness, prompt};

struct Client {
    child: Child,
    input: Option<ChildStdin>,
    output: BufReader<ChildStdout>,
}

impl Client {
    fn spawn(root: &Path) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_kraai-acp"))
            .args(["--provider", "mock", "--model", "mock-model"])
            .arg("--storage-root")
            .arg(root.join("state"))
            .arg("--provider-config")
            .arg(root.join("providers.toml"))
            .current_dir(root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        Self {
            input: child.stdin.take(),
            output: BufReader::new(child.stdout.take().unwrap()),
            child,
        }
    }

    fn activate(mut self, harness: &mut Harness) -> Self {
        std::mem::swap(&mut self.child, &mut harness.child);
        std::mem::swap(&mut self.input, &mut harness.input);
        std::mem::swap(&mut self.output, &mut harness.output);
        self
    }
}

fn server_pid(harness: &Harness) -> u32 {
    let path = harness.root.path().join("state/shared-runtime/pid");
    let pid = std::fs::read_to_string(path)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert_ne!(pid, 0);
    assert_ne!(Some(pid), harness.child.id());
    pid
}

fn server_lock(harness: &Harness) -> File {
    let lock = File::options()
        .read(true)
        .write(true)
        .open(harness.root.path().join("state/shared-runtime/server.lock"))
        .unwrap();
    assert!(matches!(lock.try_lock(), Err(TryLockError::WouldBlock)));
    lock
}

async fn wait_for_exit(lock: File) {
    hang_guard(async {
        loop {
            match lock.try_lock() {
                Ok(()) => break,
                Err(TryLockError::WouldBlock) => {
                    tokio::time::sleep(Duration::from_millis(10)).await
                }
                Err(TryLockError::Error(error)) => panic!("server lock failed: {error}"),
            }
        }
    })
    .await
    .expect("shared runtime still holds server.lock after the last client exited");
}

async fn assert_reply(harness: &mut Harness, session: &str, expected: &str) {
    let messages = harness.request(2, "session/prompt", prompt(session)).await;
    assert_eq!(
        messages
            .last()
            .and_then(|message| message.pointer("/result/stopReason")),
        Some(&json!("end_turn")),
        "{messages:?}"
    );
    assert!(
        messages.iter().any(|message| {
            message.pointer("/params/sessionId") == Some(&json!(session))
                && message.pointer("/params/update/content/text") == Some(&json!(expected))
        }),
        "{messages:?}"
    );
}

#[tokio::test]
async fn shared_runtime_survives_launcher_death_and_exits_with_last_client() {
    let mut harness = Harness::new(vec!["Still running".into(), "Fresh start".into()]).await;
    harness.initialize().await;
    harness.session().await;
    let pid = server_pid(&harness);
    let lock = server_lock(&harness);

    let mut launcher = Client::spawn(harness.root.path()).activate(&mut harness);
    harness.initialize().await;
    let session = harness.session().await;
    assert_eq!(server_pid(&harness), pid);

    hang_guard(launcher.child.kill()).await.unwrap().unwrap();
    assert_reply(&mut harness, &session, "Still running").await;
    assert_eq!(server_pid(&harness), pid);
    assert!(matches!(lock.try_lock(), Err(TryLockError::WouldBlock)));
    harness.stop().await;
    wait_for_exit(lock).await;

    harness.restart().await;
    harness.initialize().await;
    let session = harness.session().await;
    let lock = server_lock(&harness);
    assert_reply(&mut harness, &session, "Fresh start").await;
    harness.stop().await;
    wait_for_exit(lock).await;
}

#[tokio::test]
async fn simultaneous_launches_share_one_runtime() {
    let mut harness = Harness::new(vec!["Both connected".into(), "One remaining".into()]).await;
    let peer = Client::spawn(harness.root.path());
    harness.initialize().await;
    let first = harness.session().await;
    let pid = server_pid(&harness);
    let lock = server_lock(&harness);

    let original = peer.activate(&mut harness);
    harness.initialize().await;
    let second = harness.session().await;
    assert_eq!(server_pid(&harness), pid);
    assert_reply(&mut harness, &second, "Both connected").await;
    harness.stop().await;

    original.activate(&mut harness);
    assert_reply(&mut harness, &first, "One remaining").await;
    assert_eq!(server_pid(&harness), pid);
    assert!(matches!(lock.try_lock(), Err(TryLockError::WouldBlock)));
    harness.stop().await;
    wait_for_exit(lock).await;
}

#[tokio::test]
async fn observer_cannot_answer_another_clients_approval_and_can_resume_after_disconnect() {
    let mut harness = Harness::new(vec![
        crate::support::Reply::Script(
            "# timeout=10min permissions=no-sandbox\nprint 'never run'".into(),
        ),
        "New owner".into(),
    ])
    .await;
    harness.initialize().await;
    let session = harness.session().await;
    harness
        .send(json!({"jsonrpc":"2.0","id":2,"method":"session/prompt","params":prompt(&session)}))
        .await;
    harness
        .until(|message| message["method"] == "session/request_permission")
        .await;
    let pid = server_pid(&harness);
    let owner = Client::spawn(harness.root.path()).activate(&mut harness);
    harness.initialize().await;
    let loaded = harness.load_session(&session, 1).await;
    assert!(loaded.last().unwrap().get("result").is_some(), "{loaded:?}");
    let busy = harness.request(3, "session/prompt", prompt(&session)).await;
    assert!(busy.last().unwrap().get("error").is_some(), "{busy:?}");
    assert!(
        !loaded
            .iter()
            .chain(&busy)
            .any(|message| message["method"] == "session/request_permission")
    );
    let observer = owner.activate(&mut harness);
    harness.stop().await;
    observer.activate(&mut harness);
    assert_eq!(server_pid(&harness), pid);
    assert_reply(&mut harness, &session, "New owner").await;
    assert_eq!(
        harness
            .model_requests
            .load(std::sync::atomic::Ordering::SeqCst),
        2
    );
    harness.stop().await;
}
