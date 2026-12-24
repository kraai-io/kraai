use kraai_execution_types::ScriptExecutionStatus;
use kraai_types::{ContextStateMutation, ConversationItem, OpenFileScope, SessionId};

use super::harness::{RuntimeTestHarness, ScriptedChunk, create_session_with_profile};
use crate::Event;

const READ: &str = "# permissions=workspace-write\nopen --raw lib.rs";

async fn wait_for_approval(harness: &RuntimeTestHarness, session_id: &SessionId, count: usize) {
    harness
        .events
        .wait_for("script approval", |events| {
            events
                .iter()
                .filter(|event| matches!(event, Event::ScriptApprovalRequested { session_id: id, .. } if id == session_id))
                .count()
                >= count
        })
        .await;
}

async fn finish_pending_script(
    harness: &RuntimeTestHarness,
    session_id: &SessionId,
    count: usize,
    stdout: &str,
) {
    wait_for_approval(harness, session_id, count).await;
    let stdout = stdout.as_bytes().to_vec();
    harness
        .runtime
        .with_session_actor(session_id, move |actor| {
            Box::pin(async move {
                let pending = actor.take_pending_approval().expect("pending script");
                let store = actor.runtime.execution_store.clone();
                store
                    .mark_running(&pending.request.id)
                    .await
                    .expect("start execution");
                let record = store
                    .finish(
                        &pending.request.id,
                        kraai_persistence::ScriptExecutionCompletion {
                            status: ScriptExecutionStatus::Completed,
                            exit_code: Some(0),
                            sandbox_denied: false,
                            sandbox_hint: None,
                            error: None,
                            stdout,
                            stderr: Vec::new(),
                            output_bytes: Default::default(),
                        },
                    )
                    .await
                    .expect("finish execution");
                let output = store.read_output(&record.id).await.expect("read output");
                actor
                    .finish_script(super::super::script_execution::CompletedScriptExecution {
                        record,
                        output,
                    })
                    .await
                    .expect("finish script");
            })
        })
        .await;
}

fn script_results(items: &[kraai_provider_core::RequestItem]) -> Vec<String> {
    items
        .iter()
        .filter(|item| matches!(***item, ConversationItem::ScriptResult { .. }))
        .map(|item| item.display_text().into_owned())
        .collect()
}

const OPEN_FILES_PROFILE: &str = "\n[[profiles]]\n\
id = \"open-files-profile\"\n\
display_name = \"Open Files Profile\"\n\
description = \"Runtime test profile with kraai-open-files\"\n\
system_prompt = \"Runtime test profile\"\n\
commands = [\"kraai-open-files\"]\n\
capabilities = [\"workspace-read\"]\n\
escalation_policy = \"prompt\"\n\
environment = \"allow-list\"\n\
nushell_startup = \"clean\"\n\
path = \"inherit\"\n";

const REMINDER: &str = "You read lib.rs before. Open files you reread with `kraai-open-files` so they stay current without rereading.";

#[derive(PartialEq)]
enum Opened {
    No,
    Yes,
    ThenEdited,
}

struct Reads {
    file: String,
    sent: Vec<String>,
    shown: Vec<String>,
    requests: Vec<Vec<String>>,
}

async fn read_repeatedly(profile: &str, reads: usize, opened: Opened) -> Reads {
    let mut scripts: Vec<_> = (1..=reads)
        .map(|call| vec![ScriptedChunk::native_call(&format!("call-{call}"), READ)])
        .collect();
    scripts.push(vec![ScriptedChunk::plain("done")]);
    let harness = RuntimeTestHarness::new(scripts).await;
    let workspace = harness.data_dir.join("workspace");
    let profiles = workspace.join(".kraai/agents.toml");
    let mut config = tokio::fs::read_to_string(&profiles).await.unwrap();
    config.push_str(OPEN_FILES_PROFILE);
    tokio::fs::write(&profiles, config).await.unwrap();
    let file: String = (1..=40)
        .map(|line| format!("pub fn function_{line}() -> usize {{ {line} * 1000 }}\n"))
        .collect();
    tokio::fs::write(workspace.join("lib.rs"), &file)
        .await
        .unwrap();
    let session_id = create_session_with_profile(&harness.handle, profile).await;
    let canonical = workspace.canonicalize().unwrap();
    if opened != Opened::No {
        let workspace = canonical.clone();
        harness
            .runtime
            .context_state_store
            .append_runtime(
                &session_id,
                "test",
                vec![ContextStateMutation::OpenFile {
                    path: workspace.join("lib.rs"),
                    scope: OpenFileScope::Workspace { root: workspace },
                }],
            )
            .await
            .unwrap();
    }
    harness
        .handle
        .send_message(
            session_id.clone(),
            "read it".into(),
            "mock-model".into(),
            "mock".into(),
            Default::default(),
        )
        .await
        .unwrap();
    let mut file = file;
    for count in 1..=reads {
        if count == 1 && opened == Opened::ThenEdited {
            wait_for_approval(&harness, &session_id, count).await;
            file = file.replace("1000", "2000");
            tokio::fs::write(canonical.join("lib.rs"), &file)
                .await
                .unwrap();
            harness
                .runtime
                .context_state_store
                .append_runtime(
                    &session_id,
                    "test",
                    vec![ContextStateMutation::EditFile {
                        path: canonical.join("lib.rs"),
                        previous: None,
                        digest: kraai_workspace_fs::content_digest(&file),
                    }],
                )
                .await
                .unwrap();
        }
        finish_pending_script(&harness, &session_id, count, &file).await;
    }
    let events = harness
        .events
        .wait_for("turn completed", |events| {
            events.iter().any(|event| matches!(event, Event::TurnCompleted { session_id: id } if id == &session_id))
        })
        .await;
    let requests = harness.provider_requests.lock().unwrap().clone();
    let sent = script_results(&requests[reads].messages);
    let requests = requests
        .iter()
        .map(|request| script_results(&request.messages))
        .collect();
    let shown = events
        .iter()
        .filter_map(|event| {
            if let Event::ScriptResultReady { output, .. } = event {
                Some(output.display_text().into_owned())
            } else {
                None
            }
        })
        .collect();
    harness.shutdown().await;
    Reads {
        file,
        sent,
        shown,
        requests,
    }
}

#[tokio::test]
async fn rereading_an_unchanged_file_sends_the_model_a_pointer() {
    let Reads {
        file, sent, shown, ..
    } = read_repeatedly("test-profile", 2, Opened::No).await;
    assert_eq!(sent.len(), 2);
    assert!(sent[0].contains(&file));
    assert!(!sent[1].contains(&file));
    assert!(
        sent[1].contains("[lib.rs lines 1-40 unchanged since you read them 1 tool result ago]")
    );
    assert!(!sent[1].contains("kraai-open-files"));
    assert_eq!(shown.len(), 2);
    assert!(shown.iter().all(|text| text.contains(&file)));
}

#[tokio::test]
async fn the_first_reread_in_a_context_suggests_opening_the_file() {
    let Reads {
        file, sent, shown, ..
    } = read_repeatedly("open-files-profile", 3, Opened::No).await;
    assert_eq!(sent.len(), 3);
    assert!(!sent[0].contains("kraai-open-files"));
    assert!(sent[1].contains(&format!("<notice>Note: {REMINDER}</notice>")));
    assert!(sent[2].contains("[lib.rs lines 1-40 unchanged since you read them"));
    assert!(!sent[2].contains("kraai-open-files"));
    assert!(
        shown
            .iter()
            .all(|text| text.contains(&file) && !text.contains(REMINDER))
    );
}

#[tokio::test]
async fn reads_of_an_open_file_are_left_out_and_say_it_is_already_in_context() {
    let Reads {
        file,
        sent,
        shown,
        requests,
        ..
    } = read_repeatedly("open-files-profile", 2, Opened::Yes).await;
    assert_eq!(sent.len(), 2);
    assert_eq!(shown.len(), 2);
    assert!(shown.iter().all(|text| text.contains(&file)));
    let notice = "<notice>Note: lib.rs is open, so its current contents are already in your context. No need to read it.</notice>";
    let pointer = "[lib.rs lines 1-40 left out because the file was open]";
    assert!(
        sent.iter()
            .all(|text| text.contains(notice) && text.contains(pointer))
    );
    assert!(!requests.iter().flatten().any(|text| text.contains(&file)));
    assert!(!sent.iter().any(|text| text.contains("kraai-open-files")));
}

#[tokio::test]
async fn reads_of_an_open_file_the_model_edited_stay() {
    let Reads { file, sent, .. } =
        read_repeatedly("open-files-profile", 2, Opened::ThenEdited).await;
    assert_eq!(sent.len(), 2);
    assert!(sent[0].contains(&file));
    assert!(
        sent[1].contains("[lib.rs lines 1-40 unchanged since you read them 1 tool result ago]")
    );
    assert!(!sent.iter().any(|text| text.contains("left out")));
    assert!(!sent[1].contains("is open"));
}
