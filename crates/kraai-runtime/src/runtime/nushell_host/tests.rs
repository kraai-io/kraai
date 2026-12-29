use super::*;

#[test]
fn nushell_host_uses_frontend_when_enabled_and_external_host_otherwise() {
    let directory =
        std::env::temp_dir().join(format!("kraai-host-resolution-{}", ulid::Ulid::generate()));
    std::fs::create_dir_all(&directory).unwrap();
    let frontend = directory.join("kraai");
    std::fs::write(&frontend, []).unwrap();
    let frontend = frontend.canonicalize().unwrap();

    let embedded = resolve_nushell_host_from(frontend.clone(), true).unwrap();
    if embedded.executable != frontend {
        panic!("frontend host selected the wrong executable");
    }
    if embedded.arguments
        != [std::ffi::OsString::from(
            kraai_nushell_runtime::INTERNAL_HOST_ARGUMENT,
        )]
    {
        panic!("frontend host omitted the internal host argument");
    }
    if resolve_nushell_host_from(frontend.clone(), false).is_ok() {
        panic!("frontend host was enabled without opt-in");
    }

    let packaged = directory.join(format!(
        "kraai-nushell-host{}",
        std::env::consts::EXE_SUFFIX
    ));
    std::fs::write(&packaged, []).unwrap();
    let packaged = packaged.canonicalize().unwrap();
    let resolved = resolve_nushell_host_from(frontend.clone(), true).unwrap();
    if resolved.executable != embedded.executable || resolved.arguments != embedded.arguments {
        panic!("packaged host overrode the frontend host");
    }
    let resolved = resolve_nushell_host_from(frontend, false).unwrap();
    if resolved.executable != packaged || !resolved.arguments.is_empty() {
        panic!("packaged host was not selected");
    }

    let explicit = directory.join("custom-host");
    std::fs::write(&explicit, []).unwrap();
    let resolved = resolve_nushell_host(Some(&explicit), false).unwrap();
    if resolved.executable != explicit.canonicalize().unwrap() || !resolved.arguments.is_empty() {
        panic!("explicit host was not selected");
    }
    let missing = directory.join("missing-host");
    let Err(error) = resolve_nushell_host(Some(&missing), true) else {
        panic!("invalid explicit host silently fell back");
    };
    let diagnostic = format!("{error:#}");
    assert!(diagnostic.contains(&missing.display().to_string()));
    assert!(diagnostic.contains(&missing.canonicalize().unwrap_err().to_string()));

    std::fs::remove_dir_all(directory).unwrap();
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn embedded_host_survives_replacement() {
    use std::fs;
    use std::process::Command;

    use kraai_execution_types::{SandboxCapabilities, SandboxCapability};
    use kraai_sandbox::{LaunchPlan, ProcessGuard, SandboxError, Termination, process_tree};
    use tokio_util::sync::CancellationToken;

    const TEST: &str = "runtime::nushell_host::tests::embedded_host_survives_replacement";
    const FRONTEND: &str = "KRAAI_TEST_FRONTEND_COPY";

    let mut args = std::env::args_os();
    if args.any(|arg| arg == kraai_sandbox::PROCESS_GUARD_ARGUMENT) {
        std::process::exit(kraai_sandbox::run_process_guard(args));
    }
    let Some(frontend) = std::env::var_os(FRONTEND).map(PathBuf::from) else {
        let temp = tempfile::tempdir().unwrap();
        let frontend = temp.path().canonicalize().unwrap().join("frontend");
        let test_binary = std::env::current_exe().unwrap();
        if fs::hard_link(&test_binary, &frontend).is_err() {
            fs::copy(test_binary, &frontend).unwrap();
        }
        let output = Command::new(&frontend)
            .args(["--exact", TEST, "--nocapture"])
            .env(FRONTEND, &frontend)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
        return;
    };

    assert_eq!(frontend, std::env::current_exe().unwrap());
    let original = resolve_nushell_host(None, true).unwrap();
    let mut arguments = vec!["--exact".into(), TEST.into(), "--".into()];
    arguments.extend(original.arguments);
    let guard = ProcessGuard::new(original.executable, arguments);
    let replacement = frontend.with_extension("new");
    fs::write(&replacement, b"not the running host").unwrap();
    fs::rename(replacement, &frontend).unwrap();

    let mut guarded = process_tree("false", std::iter::empty::<&str>(), Some(&guard));
    let mut child = guarded.spawn().unwrap();
    assert_eq!(child.wait().await.unwrap().code(), Some(1));

    let host = resolve_nushell_host(None, true).unwrap();
    let probe = ["--list", "--exact", TEST];
    let direct = Command::new(&host.executable).args(probe).output().unwrap();
    assert!(direct.status.success(), "{direct:?}");
    assert!(String::from_utf8_lossy(&direct.stdout).contains(TEST));

    let workspace = tempfile::tempdir().unwrap();
    let host = host.for_sandbox().await.unwrap();
    assert_ne!(host.executable, frontend);
    assert_ne!(host.executable, Path::new(RUNNING_EXE));
    assert!(host.executable.is_file());
    let mut plan = LaunchPlan::new(
        host.executable,
        workspace.path().to_owned(),
        SandboxCapabilities::new([SandboxCapability::WorkspaceRead]),
        kraai_test_support::HANG_TIMEOUT,
    );
    plan.runtime_roots.push(plan.executable.clone());
    if Path::new("/nix/store").exists() {
        plan.runtime_roots.push("/nix/store".into());
    }
    plan.args(probe);
    let result = kraai_sandbox::run(plan, CancellationToken::new()).await;
    if let Err(SandboxError::SandboxUnavailable(_)) = result {
        return;
    }
    let output = result.unwrap();
    assert_eq!(
        output.termination,
        Termination::Exited { code: Some(0) },
        "{output:?}"
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains(TEST));
}
