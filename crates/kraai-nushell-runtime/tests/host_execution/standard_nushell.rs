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
async fn scripts_have_the_extra_commands() {
    assert_prints(
        r#"{
    trig: (90 | math sin --degrees)
    inverse: (1 | math arccos)
    log: (1 | math ln)
    xor: (5 | bits xor 3)
    cells: ([[a b]; [1 2]] | update cells {|value| $value * 10 })
    bits: (5 | format bits)
    case: ('two words' | str snake-case)
} | to json --raw"#,
        r#"{"trig":1.0,"inverse":0.0,"log":0.0,"xor":6,"cells":[{"a":10,"b":20}],"bits":"00000101","case":"two_words"}"#,
    )
    .await;
}

#[tokio::test]
async fn scripts_have_pi_and_the_nu_constant() {
    assert_prints(
        "const TAU = 2 * (math pi)\n[(math pi) $TAU] | math round -p 4 | to json --raw",
        "[3.1416,6.2832]",
    )
    .await;
    assert_prints("$nu.os-info.name", std::env::consts::OS).await;
}

#[tokio::test]
async fn scripts_and_files_they_source_can_use_the_standard_library() {
    assert_prints(
        "use std/assert\nuse std/math\nassert equal 1 1\n$math.E | math round -p 3",
        "2.718",
    )
    .await;

    let workspace = TestWorkspace::new();
    std::fs::write(
        workspace.0.join("lib.nu"),
        "use std/assert\ndef check [] { assert equal 1 1; 'checked' }\n",
    )
    .unwrap();
    let (stdout, stderr) = run("source lib.nu\ncheck", &workspace).await;
    assert_eq!(stderr, "");
    assert_eq!(stdout.trim_end(), "checked");
}

#[tokio::test]
async fn a_missing_standard_library_module_is_still_an_error() {
    let (stdout, stderr) = run("use std/nonexistent\nprint ran", &TestWorkspace::new()).await;
    assert_eq!(stdout, "");
    assert!(stderr.contains("std/nonexistent"), "{stderr}");
}

#[tokio::test]
async fn help_is_compact_however_it_is_asked_for() {
    let workspace = TestWorkspace::new();
    let (help, stderr) = run("help into float", &workspace).await;
    assert_eq!(stderr, "");
    assert!(help.contains("Usage:\n  > into float"), "{help}");
    assert!(help.contains("list<any>"), "{help}");
    assert_eq!(help.matches("\n  > ").count(), 4, "{help}");
    for noise in ['│', '─', '╭'] {
        assert!(!help.contains(noise), "{help}");
    }
    let (flag, _) = run("into float --help", &workspace).await;
    assert_eq!(flag, help);
}
