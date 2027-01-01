use super::*;

async fn run(script: &str, workspace: &TestWorkspace) -> (String, String) {
    let result = execute(plan(script, workspace), CancellationToken::new())
        .await
        .unwrap();
    (
        String::from_utf8(result.output.stdout).unwrap(),
        String::from_utf8(result.output.stderr).unwrap(),
    )
}

async fn assert_prints(script: &str, expected: &str) {
    let (stdout, stderr) = run(script, &TestWorkspace::new()).await;
    assert_eq!(stderr, "", "{script}");
    assert_eq!(stdout.trim_end(), expected, "{script}");
}

#[tokio::test]
async fn a_script_loads_files_it_wrote() {
    for (script, expected) in [
        (
            "let n = 2\n'def double [x] { $x * 2 }' | save lib.nu\nsource lib.nu\ndouble $n",
            "4",
        ),
        (
            "'export def f [] { 7 }' | save lib.nu; use lib.nu; lib f",
            "7",
        ),
        (
            "'export def f [] { 7 }' | save lib.nu\nuse lib.nu [f]\nf",
            "7",
        ),
        (
            "const LIB = 'lib.nu'\n'def f [] { 7 }' | save $LIB\nsource $LIB\nf",
            "7",
        ),
        (
            "'$env.F = 7' | save env.nu\nif true { source env.nu; $env.F }",
            "7",
        ),
        (
            "mkdir sub; cd sub\n'def f [] { 7 }' | save lib.nu\nsource lib.nu\nf",
            "7",
        ),
        (
            "'use std/assert\ndef f [] { assert true; 7 }' | save lib.nu\nsource lib.nu\nf",
            "7",
        ),
        (
            "'const A = 1' | save a.nu\nsource a.nu\n$'const B = ($A + 1)' | save b.nu\nsource b.nu\n$A + $B",
            "3",
        ),
        (
            "'def f [] { 1 }' | save lib.nu\nsource lib.nu\nf\n'def f [] { 2 }' | save -f lib.nu\nsource lib.nu\nf",
            "1\n2",
        ),
        (
            "'def f [] { 1 }' | save lib.nu\nsource lib.nu\nf\n'def f [] { 2 }' | save -f lib.nu\nif true { source lib.nu; f }",
            "1\n2",
        ),
        (
            "if true {\n  # writes the library\n  'def f [] { 7 }' | save lib.nu\n}\nsource lib.nu\nf",
            "7",
        ),
    ] {
        assert_prints(script, expected).await;
    }
}

#[tokio::test]
async fn a_script_loads_its_own_changes_to_an_existing_file() {
    let workspace = TestWorkspace::new();
    for (file, contents) in [
        ("lib.nu", "def f [] { 'old' }"),
        ("broken.nu", "def g [] {"),
        ("inner.nu", "def h [] { 'old' }"),
        ("outer.nu", "source inner.nu"),
    ] {
        std::fs::write(workspace.0.join(file), contents).unwrap();
    }
    let script = "open --raw lib.nu | str replace old new | save -f lib.nu
source lib.nu
'def g [] { \"fixed\" }' | save -f broken.nu
source broken.nu
'def h [] { \"nested\" }' | save -f inner.nu
source outer.nu
[(f) (g) (h)] | str join ' '";
    let (stdout, stderr) = run(script, &workspace).await;
    assert_eq!(stderr, "");
    assert_eq!(stdout.trim_end(), "new fixed nested");
}

#[tokio::test]
async fn nothing_runs_when_a_loaded_file_cannot_appear() {
    let workspace = TestWorkspace::new();
    let (stdout, stderr) = run("print ran\nsource absent.nu", &workspace).await;
    assert_eq!(stdout, "");
    assert!(stderr.contains("File not found: absent.nu"), "{stderr}");
}

#[tokio::test]
async fn a_comment_that_names_a_missing_file_does_not_count_as_writing_it() {
    for comment in ["# absent.nu", "if true {\n  # absent.nu\n}"] {
        let workspace = TestWorkspace::new();
        let script = format!("'marker' | save marker.txt\n{comment}\nsource absent.nu");
        let (_, stderr) = run(&script, &workspace).await;
        assert!(stderr.contains("File not found: absent.nu"), "{stderr}");
        assert!(!workspace.0.join("marker.txt").exists(), "{comment}");
    }
}

#[tokio::test]
async fn unbalanced_delimiters_after_a_written_file_stop_the_whole_script() {
    let workspace = TestWorkspace::new();
    let script = "'def f [] { 7 }' | save lib.nu\nsource lib.nu\nif true { f";
    let (_, stderr) = run(script, &workspace).await;
    assert!(stderr.contains("unclosed_delimiter"), "{stderr}");
    assert!(!workspace.0.join("lib.nu").exists());
}

#[tokio::test]
async fn errors_after_a_written_file_keep_their_line() {
    let workspace = TestWorkspace::new();
    let script = "'def f [] { 7 }' | save lib.nu\nsource lib.nu\nf\n$undefined";
    let (stdout, stderr) = run(script, &workspace).await;
    assert_eq!(stdout, "");
    assert!(stderr.contains("line 4: $undefined"), "{stderr}");
    assert!(workspace.0.join("lib.nu").exists());
}

#[tokio::test]
async fn returning_early_skips_the_rest() {
    assert_prints(
        "print before; 'def f [] { 7 }' | save lib.nu; return\nsource lib.nu\nf",
        "before",
    )
    .await;
}
