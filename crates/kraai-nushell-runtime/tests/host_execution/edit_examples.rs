use super::*;

#[tokio::test]
async fn documented_edits_produce_the_shown_files() {
    let fixtures = [
        (
            "settings.conf",
            "enabled = false\nretries = 1\nobsolete = true\n",
            "enabled = true\nretries = 1\n",
            "edited",
        ),
        (
            "notes.md",
            "old draft\n",
            "# Notes\nfresh start\n",
            "replaced",
        ),
    ];
    assert_eq!(
        kraai_commands::edit_file::METADATA.examples.len(),
        fixtures.len()
    );
    for (example, (path, before, after, operation)) in kraai_commands::edit_file::METADATA
        .examples
        .iter()
        .zip(fixtures)
    {
        let workspace = TestWorkspace::new();
        std::fs::write(workspace.0.join(path), before).unwrap();
        let mut execution = plan(example.script_input.as_bytes().to_vec(), &workspace);
        execution
            .active_commands
            .push(String::from("kraai-edit-file"));
        let output = execute(execution, CancellationToken::new())
            .await
            .unwrap()
            .output;
        assert_eq!(
            output.termination,
            Termination::Exited { code: Some(0) },
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            std::fs::read(workspace.0.join(path)).unwrap(),
            after.as_bytes()
        );
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert!(stdout.contains("success: true\n"), "{stdout}");
        assert!(
            stdout.contains(&format!("operation: {operation}\n")),
            "{stdout}"
        );
    }
}

#[tokio::test]
async fn overwrite_creates_missing_files_and_rejects_create() {
    let workspace = TestWorkspace::new();
    let mut execution = plan(
        b"kraai-edit-file new.txt --overwrite --contents 'first'\nkraai-edit-file new.txt --create --overwrite --contents 'second'".to_vec(),
        &workspace,
    );
    execution
        .active_commands
        .push(String::from("kraai-edit-file"));
    let output = execute(execution, CancellationToken::new())
        .await
        .unwrap()
        .output;
    assert_ne!(output.termination, Termination::Exited { code: Some(0) });
    assert_eq!(
        std::fs::read(workspace.0.join("new.txt")).unwrap(),
        b"first"
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("operation: created\n"), "{stdout}");
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.contains("use either --create or --overwrite"),
        "{stderr}"
    );
}

#[tokio::test]
async fn edits_report_the_contents_they_changed_and_wrote() {
    let workspace = TestWorkspace::new();
    let path = workspace.0.join("notes.txt");
    std::fs::write(&path, "one\n").unwrap();
    let effects = Arc::new(RecordingEffects::default());
    let mut execution = plan(
        b"kraai-edit-file notes.txt [{start_line: 1, end_line: 1, old_text: \"one\\n\", new_text: \"two\\n\"}]
        kraai-edit-file notes.txt [{start_line: 1, end_line: 1, old_text: \"one\\n\", new_text: \"\"}]"
            .to_vec(),
        &workspace,
    );
    execution.active_commands = vec![String::from("kraai-edit-file")];
    execution.state_effect_handler = effects.clone();
    let output = execute(execution, CancellationToken::new())
        .await
        .unwrap()
        .output;
    assert_ne!(output.termination, Termination::Exited { code: Some(0) });
    let shown = path.canonicalize().unwrap().display().to_string();
    let requests = effects.requests.lock().unwrap().clone();
    let deltas: Vec<_> = requests
        .iter()
        .map(|request| (request.command_id.as_str(), request.deltas.clone()))
        .collect();
    assert_eq!(
        deltas,
        [
            (
                "kraai-edit-file",
                vec![OpenedFilesOperation::edit_delta(
                    shown.clone(),
                    Some(kraai_workspace_fs::content_digest("one\n")),
                    kraai_workspace_fs::content_digest("two\n"),
                )]
            ),
            (
                "kraai-edit-file",
                vec![OpenedFilesOperation::FailEdit.into_delta(shown)]
            ),
        ]
    );
}
