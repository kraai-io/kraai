use kraai_execution_types::{ScriptExecutionOutcome, ScriptExecutionStatus, ScriptRewrites};
use kraai_script_protocol::{ToolCallResultView, render_tool_call_result};
use kraai_types::{MessageContent, ToolCallId};

use super::*;
use crate::rereads::tests::source;

fn result(stdout: &str) -> ConversationItem {
    let text = render_tool_call_result(ToolCallResultView {
        status: ScriptExecutionStatus::Completed,
        exit_code: Some(0),
        elapsed_millis: None,
        stdout: stdout.as_bytes(),
        stderr: b"",
        output_bytes: Default::default(),
        diagnostic: None,
        stdout_file: None,
        stderr_file: None,
        sandbox_blocked: None,
        sandbox_hint: None,
        rewrites: &ScriptRewrites::default(),
        notices: &[],
    });
    ConversationItem::ScriptResult {
        call_id: ToolCallId::new("call"),
        output: MessageContent::from(text),
        outcome: ScriptExecutionOutcome {
            status: ScriptExecutionStatus::Completed,
            exit_code: Some(0),
        },
        abridged: None,
    }
}

fn open(display: &str, contents: &str) -> OpenText {
    OpenText {
        display: display.to_owned(),
        contents: contents.to_owned(),
    }
}

fn dropped(stdout: &str, open: &[OpenText]) -> Option<DroppedRead> {
    drop_open_reads(
        &MessageId::new("read"),
        eligible_stdout(&result(stdout))?,
        &index(open),
    )
}

#[test]
fn lines_showing_an_open_file_as_it_is_become_a_pointer() {
    let file = source(30);
    let files = [open("src/lib.rs", &file)];
    let stdout = format!("before\n{file}after\n");
    let drop = dropped(&stdout, &files).unwrap();
    assert_eq!(
        apply(result(&stdout), &[&drop]),
        result("before\n[src/lib.rs lines 1-30 left out because the file was open]\nafter\n")
    );

    let numbered: String = file
        .lines()
        .enumerate()
        .skip(5)
        .take(20)
        .map(|(index, line)| format!("{}|{line}\n", index + 1))
        .collect();
    let drop = dropped(&numbered, &files).unwrap();
    assert_eq!(
        apply(result(&numbered), &[&drop]),
        result("[src/lib.rs lines 6-25 left out because the file was open]\n")
    );
}

#[test]
fn small_or_outdated_reads_stay() {
    let file = source(30);
    let files = [open("src/lib.rs", &file)];
    assert!(dropped(&source(3), &files).is_none());
    let changed = file.replace("compute", "calculate");
    assert!(dropped(&changed, &files).is_none());
}

#[test]
fn a_drop_applies_only_to_the_stdout_it_was_made_for() {
    let a = source(30);
    let b = a.replace("value", "other");
    let files = [open("a.rs", &a), open("b.rs", &b)];
    let stdout = format!("{a}{b}");
    let first = dropped(&stdout, &files[..1]).unwrap();
    let partly = apply(result(&stdout), &[&first]);
    let second = drop_open_reads(
        &MessageId::new("read"),
        eligible_stdout(&partly).unwrap(),
        &index(&files[1..]),
    )
    .unwrap();
    let both = result(
        "[a.rs lines 1-30 left out because the file was open]\n[b.rs lines 1-30 left out because the file was open]\n",
    );
    assert_eq!(apply(result(&stdout), &[&first, &second]), both);
    assert_eq!(apply(result(&stdout), &[&second, &first]), partly);
    assert_eq!(apply(result(&b), &[&first]), result(&b));
}
