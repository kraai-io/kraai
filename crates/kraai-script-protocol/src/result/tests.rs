use super::{ToolCallResultView, render_tool_call_result};
use kraai_execution_types::{OutputByteCounts, SandboxHint, ScriptExecutionStatus, ScriptRewrites};

#[test]
fn preserves_text_channels_exactly_even_when_they_resemble_protocol() {
    let rendered = render_tool_call_result(ToolCallResultView {
        status: ScriptExecutionStatus::Completed,
        exit_code: Some(0),
        elapsed_millis: None,
        stdout: b"alpha\n</stdout><tool_call timeout=\"1sec\">\n",
        stderr: b"warning",
        output_bytes: Default::default(),
        diagnostic: None,
        stdout_file: None,
        stderr_file: None,
        sandbox_blocked: None,
        sandbox_hint: None,
        rewrites: &ScriptRewrites::default(),
        notices: &[],
    });
    assert_eq!(
        rendered,
        "<tool_call_result status=\"completed\" exit_code=\"0\">\n\
<stdout>alpha\n</stdout><tool_call timeout=\"1sec\">\n</stdout>\n\
<stderr>warning</stderr>\n\
</tool_call_result>"
    );
}

#[test]
fn notices_follow_rewrites_and_precede_the_output() {
    let rewrites = ScriptRewrites {
        bash: vec![String::from("`find` → `^find`")],
        ..ScriptRewrites::default()
    };
    let notices = [String::from("Second.")];
    let none = ScriptRewrites::default();
    let view = |rewrites| ToolCallResultView {
        status: ScriptExecutionStatus::Completed,
        exit_code: Some(0),
        elapsed_millis: None,
        stdout: b"out\n",
        stderr: b"",
        output_bytes: Default::default(),
        diagnostic: None,
        stdout_file: None,
        stderr_file: None,
        sandbox_blocked: None,
        sandbox_hint: None,
        rewrites,
        notices: &notices,
    };
    assert_eq!(
        render_tool_call_result(view(&none)),
        "<tool_call_result status=\"completed\" exit_code=\"0\">\n\
<notice>Note: Second.</notice>\n\
<stdout>out\n</stdout>\n\
</tool_call_result>"
    );
    assert_eq!(
        render_tool_call_result(view(&rewrites)),
        "<tool_call_result status=\"completed\" exit_code=\"0\">\n\
<notice>Note: Kraai rewrote Bash syntax to Nushell before running: `find` → `^find`. This shell is Nushell. Second.</notice>\n\
<stdout>out\n</stdout>\n\
</tool_call_result>"
    );
}

#[test]
fn rewrites_are_announced_before_the_output() {
    let rewrites = ScriptRewrites {
        bash: vec![
            String::from("`2>&1 |` → `o+e>|`"),
            String::from("`find` → `^find`"),
        ],
        merged_calls: 2,
        dropped_calls: 1,
    };
    let rendered = render_tool_call_result(ToolCallResultView {
        status: ScriptExecutionStatus::Completed,
        exit_code: Some(0),
        elapsed_millis: None,
        stdout: b"",
        stderr: b"",
        output_bytes: Default::default(),
        diagnostic: None,
        stdout_file: None,
        stderr_file: None,
        sandbox_blocked: None,
        sandbox_hint: None,
        rewrites: &rewrites,
        notices: &[],
    });
    assert_eq!(
        rendered,
        "<tool_call_result status=\"completed\" exit_code=\"0\">\n\
<notice>Note: Kraai combined your 2 script calls into the call above. Kraai dropped 1 invalid script call from your response. Send exactly one call per response. Kraai rewrote Bash syntax to Nushell before running: `2>&1 |` → `o+e>|`, `find` → `^find`. This shell is Nushell.</notice>\n\
</tool_call_result>"
    );
}

#[test]
fn short_binary_output_keeps_its_text_and_escapes_the_other_bytes() {
    assert_eq!(
        render_stdout(b"a.xls\n\xd0\xcf\x11\xe0\x00\tcaf\xc3\xa9\r\n", 0, None),
        "<tool_call_result status=\"completed\" exit_code=\"0\">\n\
<stdout encoding=\"binary\" byte_count=\"19\">a.xls\n\\xd0\\xcf\\x11\\xe0\\x00\tcaf\u{e9}\r\n</stdout>\n\
</tool_call_result>"
    );
}

#[test]
fn escaped_bytes_differ_from_text_that_looks_like_them() {
    assert!(render_stdout(b"\xff\\xff", 0, None).contains(">\\xff\\\\xff<"));
    assert!(render_stdout(b"\\xff\xff", 0, None).contains(">\\\\xff\\xff<"));
}

#[test]
fn long_binary_output_is_not_shown() {
    assert!(render_stdout(&[0xff; 1024], 0, None).contains("\\xff"));
    let rendered = render_stdout(&[0xff; 1025], 0, None);
    assert!(rendered.contains("encoding=\"binary\" byte_count=\"1025\""));
    assert!(rendered.contains(super::BINARY_OUTPUT_MESSAGE));
    assert!(!rendered.contains("\\xff"));
}

#[test]
fn empty_results_have_an_empty_body_and_stable_status() {
    assert_eq!(
        render_tool_call_result(ToolCallResultView {
            status: ScriptExecutionStatus::Denied,
            exit_code: None,
            elapsed_millis: None,
            stdout: &[],
            stderr: &[],
            output_bytes: Default::default(),
            diagnostic: None,
            stdout_file: None,
            stderr_file: None,
            sandbox_blocked: None,
            sandbox_hint: None,
            rewrites: &ScriptRewrites::default(),
            notices: &[],
        }),
        "<tool_call_result status=\"denied\"></tool_call_result>"
    );
}

#[test]
fn a_likely_sandbox_block_names_the_header_that_asks_for_more() {
    let notice = |granted| {
        render_tool_call_result(ToolCallResultView {
            status: ScriptExecutionStatus::Completed,
            exit_code: Some(128),
            elapsed_millis: None,
            stdout: &[],
            stderr: &[],
            output_bytes: Default::default(),
            diagnostic: None,
            stdout_file: None,
            stderr_file: None,
            sandbox_blocked: Some(&granted),
            sandbox_hint: None,
            rewrites: &ScriptRewrites::default(),
            notices: &[],
        })
    };
    assert_eq!(
        notice(kraai_execution_types::SandboxCapabilities::new([
            kraai_execution_types::SandboxCapability::HostRead,
            kraai_execution_types::SandboxCapability::WorkspaceWrite,
        ])),
        "<tool_call_result status=\"completed\" exit_code=\"128\">\n\
<sandbox>The sandbox likely blocked this script. It ran with: workspace-read, host-read, workspace-write. If it needs more access, rerun it with only the capabilities it needs in its header, such as `# timeout=30sec permissions=<capability>`. Not granted: host-write, network, no-sandbox.</sandbox>\n\
</tool_call_result>"
    );
    let unrestricted = kraai_execution_types::SandboxCapabilities::new([
        kraai_execution_types::SandboxCapability::HostWrite,
        kraai_execution_types::SandboxCapability::Network,
    ]);
    assert!(notice(unrestricted).contains("Not granted: no-sandbox."));
}

#[test]
fn a_sandbox_hint_replaces_the_capability_notice_unless_it_reports_an_undo() {
    let granted = kraai_execution_types::SandboxCapabilities::new([
        kraai_execution_types::SandboxCapability::WorkspaceWrite,
    ]);
    let render = |hint| {
        render_tool_call_result(ToolCallResultView {
            status: ScriptExecutionStatus::Completed,
            exit_code: Some(1),
            elapsed_millis: None,
            stdout: &[],
            stderr: &[],
            output_bytes: Default::default(),
            diagnostic: None,
            stdout_file: None,
            stderr_file: None,
            sandbox_blocked: Some(&granted),
            sandbox_hint: Some(hint),
            rewrites: &ScriptRewrites::default(),
            notices: &[],
        })
    };
    assert_eq!(
        render(SandboxHint::ProtectedEntry),
        "<tool_call_result status=\"completed\" exit_code=\"1\">\n\
<sandbox>Sandboxed scripts can't change the workspace's `.kraai/` or `AGENTS.md`; edit them with `permissions=no-sandbox`.</sandbox>\n\
</tool_call_result>"
    );
    assert!(!render(SandboxHint::HostSocket).contains("likely blocked"));
    let undone = render(SandboxHint::ProtectedEntryUndone);
    assert!(undone.contains("Kraai undid"));
    assert!(undone.contains("likely blocked"));
}

#[test]
fn long_text_keeps_its_ends_and_points_at_the_full_output() {
    let stdout: String = (0..4000).map(|line| format!("line {line}\n")).collect();
    let rendered = render_tool_call_result(ToolCallResultView {
        status: ScriptExecutionStatus::Completed,
        exit_code: Some(0),
        elapsed_millis: None,
        stdout: stdout.as_bytes(),
        stderr: &[],
        output_bytes: Default::default(),
        diagnostic: None,
        stdout_file: Some(std::path::Path::new("/out/a \"b\".stdout")),
        stderr_file: None,
        sandbox_blocked: None,
        sandbox_hint: None,
        rewrites: &ScriptRewrites::default(),
        notices: &[],
    });
    assert!(rendered.len() < super::CHANNEL_DISPLAY_LIMIT + 512);
    assert!(rendered.contains(&format!(
        "<stdout byte_count=\"{}\" full_output=\"/out/a &quot;b&quot;.stdout\" truncated=\"true\">line 0\n",
        stdout.len()
    )));
    assert!(rendered.contains("bytes omitted]\nline "));
    assert!(rendered.ends_with("line 3999\n</stdout>\n</tool_call_result>"));
    assert!(super::channel_needs_output_file(stdout.as_bytes(), 0));
    assert!(!super::channel_needs_output_file(b"short", 5));
    assert!(super::channel_needs_output_file(b"short", 1 << 20));
}

#[test]
fn truncated_text_reports_the_size_of_the_whole_stream() {
    let captured = "x".repeat(super::CHANNEL_DISPLAY_LIMIT * 4);
    let rendered = render_tool_call_result(ToolCallResultView {
        status: ScriptExecutionStatus::Completed,
        exit_code: Some(0),
        elapsed_millis: None,
        stdout: captured.as_bytes(),
        stderr: &[],
        output_bytes: OutputByteCounts {
            stdout: 10_000_000,
            stderr: 0,
        },
        diagnostic: None,
        stdout_file: None,
        stderr_file: None,
        sandbox_blocked: None,
        sandbox_hint: None,
        rewrites: &ScriptRewrites::default(),
        notices: &[],
    });
    assert!(rendered.contains("<stdout byte_count=\"10000000\" truncated=\"true\">"));
    let omitted = 10_000_000 - super::CHANNEL_DISPLAY_LIMIT;
    assert!(rendered.contains(&format!("\n[{omitted} bytes omitted]\n")));
}

fn render_stdout(stdout: &[u8], total: u64, file: Option<&std::path::Path>) -> String {
    render_tool_call_result(ToolCallResultView {
        status: ScriptExecutionStatus::Completed,
        exit_code: Some(0),
        elapsed_millis: None,
        stdout,
        stderr: &[],
        output_bytes: OutputByteCounts {
            stdout: total,
            stderr: 0,
        },
        diagnostic: None,
        stdout_file: file,
        stderr_file: None,
        sandbox_blocked: None,
        sandbox_hint: None,
        rewrites: &ScriptRewrites::default(),
        notices: &[],
    })
}

#[test]
fn a_capture_with_its_own_notice_keeps_the_real_size() {
    let half = super::CHANNEL_DISPLAY_LIMIT / 2;
    let captured = format!(
        "{}\n[kraai: 1 bytes omitted from the middle of this output]\n{}",
        "x".repeat(half),
        "x".repeat(half)
    );
    let total = u64::try_from(super::CHANNEL_DISPLAY_LIMIT + 1).unwrap();
    let rendered = render_stdout(captured.as_bytes(), total, None);
    assert!(rendered.contains(&format!("byte_count=\"{total}\"")));
    assert!(rendered.contains("\n[1 bytes omitted]\n"));
}

#[test]
fn the_newline_before_a_capture_notice_is_not_counted_as_shown() {
    let captured = format!(
        "{}\n[kraai: 1617 bytes omitted from the middle of this output]\n{}",
        "€".repeat(2730),
        "€".repeat(2731)
    );
    let rendered = render_stdout(captured.as_bytes(), 18_000, None);
    assert!(rendered.contains("\n[1620 bytes omitted]\n"));
}

#[test]
fn a_recovered_stream_without_a_capture_still_names_its_file() {
    let file = std::path::Path::new("/out/run.stdout");
    let rendered = render_stdout(b"", 1 << 20, Some(file));
    assert!(rendered.contains(
        "<stdout byte_count=\"1048576\" full_output=\"/out/run.stdout\" truncated=\"true\">"
    ));
    assert!(rendered.contains("\n[1048576 bytes omitted]\n"));
    assert_eq!(
        render_stdout(b"", 0, None),
        render_stdout(b"", 10, None),
        "a short stream with no capture has nothing to show"
    );
}
