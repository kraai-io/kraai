use std::fs::{File, TryLockError};
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use kraai_test_support::hang_guard;
use serde_json::json;
use tokio::io::BufReader;
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

use crate::support::{Harness, prompt};

pub(crate) struct Client {
    child: Child,
    input: Option<ChildStdin>,
    output: BufReader<ChildStdout>,
}

impl Client {
    fn spawn(root: &Path) -> Self {
        Self::spawn_with_env(root, &[])
    }

    pub(crate) fn spawn_with_env(root: &Path, env: &[(&str, &str)]) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_kraai-acp"))
            .args(["--provider", "mock", "--model", "mock-model"])
            .arg("--storage-root")
            .arg(root.join("state"))
            .arg("--provider-config")
            .arg(root.join("providers.toml"))
            .envs(env.iter().copied())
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

    pub(crate) fn activate(mut self, harness: &mut Harness) -> Self {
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
    #[cfg(target_os = "linux")]
    let fresh_pid = server_pid(&harness);
    harness.stop().await;
    #[cfg(target_os = "linux")]
    assert!(
        !Path::new(&format!("/proc/{fresh_pid}"))
            .try_exists()
            .unwrap()
    );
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
    let updates = harness
        .until(|value| {
            value["params"]["update"]["sessionUpdate"] == "tool_call_update"
                && value["params"]["update"]["status"] == "failed"
        })
        .await;
    crate::recovery::assert_one_cancelled_approval(&updates);
    assert_eq!(
        harness
            .model_requests
            .load(std::sync::atomic::Ordering::SeqCst),
        1
    );
    assert_reply(&mut harness, &session, "New owner").await;
    assert_eq!(
        harness
            .model_requests
            .load(std::sync::atomic::Ordering::SeqCst),
        2
    );
    harness.stop().await;
}

#[tokio::test]
async fn idle_observer_can_reload_and_follow_the_owners_next_turn() {
    let mut harness = Harness::new(vec!["First".into(), "Second".into()]).await;
    harness.initialize().await;
    let session = harness.session().await;
    assert_reply(&mut harness, &session, "First").await;
    let owner = Client::spawn(harness.root.path()).activate(&mut harness);
    harness.initialize().await;
    for id in [1, 2] {
        let loaded = harness.load_session(&session, id).await;
        assert!(loaded.last().unwrap().get("result").is_some(), "{loaded:?}");
    }
    let observer = owner.activate(&mut harness);
    assert_reply(&mut harness, &session, "Second").await;
    let owner = observer.activate(&mut harness);
    harness
        .until(|value| value.pointer("/params/update/content/text") == Some(&json!("Second")))
        .await;
    harness.stop().await;
    owner.activate(&mut harness);
    harness.stop().await;
}

fn runtime(harness: &Harness) -> kraai_runtime::RuntimeHandle {
    kraai_runtime::RuntimeClient {
        storage_root: Some(harness.root.path().join("state")),
        provider_config_path: Some(harness.root.path().join("providers.toml")),
        ..Default::default()
    }
    .connect_shared_on(
        &tokio::runtime::Handle::current(),
        env!("CARGO_BIN_EXE_kraai-acp").into(),
    )
}

#[tokio::test]
async fn rejected_prompt_and_explicit_close_allow_handoff_without_disconnect() {
    let mut harness = Harness::new(vec!["Valid".into(), "Resumed".into()]).await;
    harness.initialize().await;
    let session = harness.session().await;
    let id = kraai_types::SessionId::new(session.as_str());
    let first = runtime(&harness);
    let second = runtime(&harness);
    assert!(
        first
            .send_message(
                id.clone(),
                "invalid".into(),
                "mock-model".into(),
                "missing".into(),
                Default::default()
            )
            .await
            .is_err()
    );
    let mut events = second.subscribe_session(&id);
    second
        .send_message(
            id.clone(),
            "valid".into(),
            "mock-model".into(),
            "mock".into(),
            Default::default(),
        )
        .await
        .unwrap();
    hang_guard(async {
        while !matches!(
            events.recv().await.unwrap().event,
            kraai_runtime::Event::TurnCompleted { .. }
        ) {}
    })
    .await
    .unwrap();
    assert!(
        first
            .get_session_snapshot(id.clone())
            .await
            .unwrap()
            .read_only
    );
    second.close_session(id.clone()).await.unwrap();
    assert!(
        !first
            .get_session_snapshot(id.clone())
            .await
            .unwrap()
            .read_only
    );
    assert_reply(&mut harness, &session, "Resumed").await;
    assert!(second.get_session_snapshot(id).await.unwrap().read_only);
    first.shutdown().await.unwrap();
    second.shutdown().await.unwrap();
    harness.stop().await;
}

#[cfg(target_os = "linux")]
mod crash;

#[tokio::test]
async fn relative_global_profiles_are_resolved_at_the_launcher_and_checked_on_attach() {
    let mut harness =
        Harness::new_with_env(vec![], &[("KRAAI_AGENT_PROFILES", "first.toml")]).await;
    harness.install_profile().await;
    let root = harness.root.path();
    std::fs::rename(root.join(".kraai/agents.toml"), root.join("first.toml")).unwrap();
    std::fs::write(
        root.join("second.toml"),
        std::fs::read_to_string(root.join("first.toml"))
            .unwrap()
            .replace("Workspace Test", "Other profile"),
    )
    .unwrap();
    harness.initialize().await;
    let created = harness
        .request(
            1,
            "session/new",
            json!({"cwd":harness.root.path(),"mcpServers":[]}),
        )
        .await;
    assert!(
        created.last().unwrap()["result"]
            .to_string()
            .contains("Workspace Test"),
        "{created:?}"
    );
    let mut rejected = Client::spawn_with_env(
        harness.root.path(),
        &[("KRAAI_AGENT_PROFILES", "second.toml")],
    );
    let status = hang_guard(rejected.child.wait()).await.unwrap().unwrap();
    assert!(!status.success());
    harness.session().await;
    harness.stop().await;
}

#[tokio::test]
async fn observers_see_metadata_commits_without_polling() {
    let mut harness = Harness::new(Vec::new()).await;
    harness.initialize().await;
    let session = kraai_types::SessionId::new(harness.session().await);
    let first = runtime(&harness);
    let second = runtime(&harness);
    let mut observed = second.subscribe_session(&session);
    assert!(second.load_session(session.clone()).await.unwrap());
    let workspace = harness.root.path().join("somewhere");
    std::fs::create_dir(&workspace).unwrap();
    first
        .set_workspace_dir(session.clone(), workspace.display().to_string())
        .await
        .unwrap();
    hang_guard(async {
        while !matches!(
            observed.recv().await.unwrap().event,
            kraai_runtime::Event::HistoryUpdated { .. }
        ) {}
    })
    .await
    .unwrap();
    let after = second.get_workspace_state(session).await.unwrap().unwrap();
    assert_eq!(
        Path::new(&after.workspace_dir).canonicalize().unwrap(),
        workspace.canonicalize().unwrap()
    );
    first.shutdown().await.unwrap();
    second.shutdown().await.unwrap();
    harness.stop().await;
}

mod metadata;

#[tokio::test]
async fn disconnected_queue_is_preserved_until_explicit_cancellation() {
    use crate::support::Reply;
    use kraai_runtime::{Event, SubmitMessageOutcome};

    let mut harness = Harness::new(vec![Reply::Streaming, "After takeover".into()]).await;
    harness.initialize().await;
    let session = harness.session().await;
    let id = kraai_types::SessionId::new(session.as_str());
    let owner = runtime(&harness);
    let observer = runtime(&harness);
    let mut changes = observer.subscribe_session(&id);
    assert!(observer.load_session(id.clone()).await.unwrap());
    for text in ["first", "second"] {
        let outcome = owner
            .send_message(
                id.clone(),
                text.into(),
                "mock-model".into(),
                "mock".into(),
                Default::default(),
            )
            .await
            .unwrap();
        if text == "second" {
            assert!(matches!(outcome, SubmitMessageOutcome::Queued { .. }));
        } else {
            hang_guard(async {
                while !matches!(
                    changes.recv().await.unwrap().event,
                    Event::ItemStarted { .. }
                ) {}
            })
            .await
            .unwrap();
        }
    }
    assert!(observer.cancel_turn(id.clone()).await.is_err());
    assert!(
        observer
            .get_session_snapshot(id.clone())
            .await
            .unwrap()
            .read_only
    );
    owner.shutdown().await.unwrap();
    hang_guard(async {
        while !matches!(
            changes.recv().await.unwrap().event,
            Event::HistoryUpdated { .. }
        ) {}
    })
    .await
    .unwrap();
    let snapshot = observer.get_session_snapshot(id.clone()).await.unwrap();
    assert!(!snapshot.read_only);
    assert!(!snapshot.session.is_running);
    assert_eq!(snapshot.queued_messages, 1);
    assert!(observer.cancel_turn(id.clone()).await.unwrap());
    assert_eq!(
        observer
            .get_session_snapshot(id)
            .await
            .unwrap()
            .queued_messages,
        0
    );
    assert_reply(&mut harness, &session, "After takeover").await;
    observer.shutdown().await.unwrap();
    harness.stop().await;
}

mod sessions;
