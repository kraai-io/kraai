use crate::sandbox::*;
use std::fs;

#[test]
fn sandbox_keeps_host_shell_aliases_executable_for_native_runners() {
    let Some(git) = find_program("git") else {
        return;
    };
    if find_program("bwrap").is_none() || !Path::new("/bin/sh").is_file() {
        return;
    }
    let workspace = std::env::temp_dir().join(format!(
        "kraai-eval-sandbox-shell-{}",
        ulid::Ulid::generate()
    ));
    fs::create_dir_all(workspace.join(".git")).unwrap();
    let outcome = run_sandboxed(SandboxRequest {
        command: vec![
            git.to_string_lossy().into_owned(),
            String::from("-c"),
            String::from(
                "alias.eval-shell=!/bin/sh -c 'find . -maxdepth 0 -print0 | xargs -0 printf %s'",
            ),
            String::from("eval-shell"),
        ],
        workspace: workspace.clone(),
        timeout: kraai_test_support::HANG_TIMEOUT,
        network: NetworkPolicy::Disabled,
        proxy_bridge: None,
        environment: BTreeMap::new(),
        home_files: Vec::new(),
        extra_programs: ["find", "xargs", "ls"]
            .into_iter()
            .map(|name| find_program(name).ok_or_else(|| color_eyre::eyre::eyre!("missing {name}")))
            .collect::<Result<Vec<_>>>()
            .unwrap(),
        cargo_home: None,
        metrics_output: None,
        transcript_output: None,
        script_output_dir: None,
        resource_limits: None,
    })
    .unwrap();
    fs::remove_dir_all(workspace).unwrap();
    assert!(
        outcome.success() && outcome.stdout == b".",
        "native runner could not use host shell alias: {}",
        String::from_utf8_lossy(&outcome.stderr)
    );
}

#[test]
fn sandbox_runs_requested_programs_from_outside_the_system_directories() {
    use std::os::unix::fs::PermissionsExt;

    let Some(shell) = find_program("sh") else {
        return;
    };
    if find_program("bwrap").is_none() || !Path::new("/bin/sh").is_file() {
        return;
    }
    let root = std::env::temp_dir().join(format!(
        "kraai-eval-sandbox-helper-{}",
        ulid::Ulid::generate()
    ));
    let workspace = root.join("workspace");
    let helper = root.join("tools/eval-helper");
    let renamed = root.join("bin/eval-renamed");
    let shadowed = root.join("bin/eval-helper");
    let other_worker = root.join("other/worker");
    fs::create_dir_all(workspace.join(".git")).unwrap();
    fs::create_dir_all(helper.parent().unwrap()).unwrap();
    fs::create_dir_all(renamed.parent().unwrap()).unwrap();
    fs::create_dir_all(other_worker.parent().unwrap()).unwrap();
    for (program, output) in [
        (&helper, "helped"),
        (&root.join("tools/worker"), "worked"),
        (&other_worker, "other"),
    ] {
        fs::write(program, format!("#!/bin/sh\nprintf {output}")).unwrap();
        fs::set_permissions(program, fs::Permissions::from_mode(0o755)).unwrap();
    }
    for link in [&renamed, &shadowed] {
        std::os::unix::fs::symlink("../tools/worker", link).unwrap();
    }
    let outcome = run_sandboxed(SandboxRequest {
        command: vec![
            shell.to_string_lossy().into_owned(),
            String::from("-c"),
            String::from("eval-helper && eval-renamed && worker"),
        ],
        workspace,
        timeout: kraai_test_support::HANG_TIMEOUT,
        network: NetworkPolicy::Disabled,
        proxy_bridge: None,
        environment: BTreeMap::new(),
        home_files: Vec::new(),
        extra_programs: vec![helper, renamed, shadowed, other_worker],
        cargo_home: None,
        metrics_output: None,
        transcript_output: None,
        script_output_dir: None,
        resource_limits: None,
    })
    .unwrap();
    fs::remove_dir_all(root).unwrap();
    assert!(
        outcome.success() && outcome.stdout == b"helpedworkedother",
        "requested programs did not run by name: {}",
        String::from_utf8_lossy(&outcome.stderr)
    );
}

#[test]
fn sandbox_clears_host_environment_and_passes_only_explicit_values() {
    let Some(shell) = find_program("sh") else {
        return;
    };
    if find_program("bwrap").is_none() {
        return;
    }
    let workspace =
        std::env::temp_dir().join(format!("kraai-eval-sandbox-env-{}", ulid::Ulid::generate()));
    fs::create_dir_all(workspace.join(".git")).unwrap();
    let outcome = run_sandboxed(SandboxRequest {
        command: vec![
            shell.to_string_lossy().into_owned(),
            String::from("-c"),
            String::from("[ \"$EVAL_PROXY_TOKEN\" = short-lived ] && [ -z \"${CARGO_HOME:-}\" ]"),
        ],
        workspace: workspace.clone(),
        timeout: kraai_test_support::HANG_TIMEOUT,
        network: NetworkPolicy::Disabled,
        proxy_bridge: None,
        environment: BTreeMap::from([(
            String::from("EVAL_PROXY_TOKEN"),
            String::from("short-lived"),
        )]),
        home_files: Vec::new(),
        extra_programs: Vec::new(),
        cargo_home: None,
        metrics_output: None,
        transcript_output: None,
        script_output_dir: None,
        resource_limits: None,
    })
    .unwrap();
    assert!(outcome.success(), "sandbox did not isolate environment");
    assert!(
        !outcome.command.iter().any(|item| item == "short-lived"),
        "sandbox credential leaked into recorded command"
    );
    fs::remove_dir_all(workspace).unwrap();
}

#[test]
fn sandbox_mounts_a_readable_resolved_ca_bundle() {
    let Some(shell) = find_program("sh") else {
        return;
    };
    if find_program("bwrap").is_none() || host_ca_bundle().is_none() {
        return;
    }
    let workspace =
        std::env::temp_dir().join(format!("kraai-eval-sandbox-ca-{}", ulid::Ulid::generate()));
    fs::create_dir_all(workspace.join(".git")).unwrap();
    let outcome = run_sandboxed(SandboxRequest {
        command: vec![
            shell.to_string_lossy().into_owned(),
            String::from("-c"),
            String::from(
                "[ \"$SSL_CERT_FILE\" = /run/kraai-eval/ca-bundle.crt ] && [ \"$NIX_SSL_CERT_FILE\" = \"$SSL_CERT_FILE\" ] && [ -r \"$SSL_CERT_FILE\" ]",
            ),
        ],
        workspace: workspace.clone(),
        timeout: kraai_test_support::HANG_TIMEOUT,
        network: NetworkPolicy::Disabled,
        proxy_bridge: None,
        environment: BTreeMap::new(),
        home_files: Vec::new(),
        extra_programs: Vec::new(),
        cargo_home: None,
        metrics_output: None,
        transcript_output: None,
        script_output_dir: None,
        resource_limits: None,
    }).unwrap();
    assert!(outcome.success(), "sandbox CA bundle was not readable");
    fs::remove_dir_all(workspace).unwrap();
}

#[test]
fn sandbox_places_home_files_in_writable_directories() {
    let Some(shell) = find_program("sh") else {
        return;
    };
    if find_program("bwrap").is_none() {
        return;
    }
    let root = std::env::temp_dir().join(format!(
        "kraai-eval-sandbox-home-{}",
        ulid::Ulid::generate()
    ));
    let workspace = root.join("workspace");
    fs::create_dir_all(workspace.join(".git")).unwrap();
    let config = root.join("config.json");
    fs::write(&config, "{\"url\":\"http://proxy\"}\n").unwrap();
    let outcome = run_sandboxed(SandboxRequest {
        command: vec![
            shell.to_string_lossy().into_owned(),
            String::from("-c"),
            String::from(
                "read -r config < \"$HOME/.config/tool/config.json\" && [ \"$config\" = '{\"url\":\"http://proxy\"}' ] && : > \"$HOME/.config/tool/state\"",
            ),
        ],
        workspace,
        timeout: kraai_test_support::HANG_TIMEOUT,
        network: NetworkPolicy::Disabled,
        proxy_bridge: None,
        environment: BTreeMap::new(),
        home_files: vec![(config, String::from(".config/tool/config.json"))],
        extra_programs: Vec::new(),
        cargo_home: None,
        metrics_output: None,
        transcript_output: None,
        script_output_dir: None,
        resource_limits: None,
    })
    .unwrap();
    fs::remove_dir_all(root).unwrap();
    assert!(
        outcome.success(),
        "home file was not usable: {}",
        String::from_utf8_lossy(&outcome.stderr)
    );
}

#[test]
fn sandbox_persists_the_transcript_and_full_script_output() {
    let Some(shell) = find_program("sh") else {
        return;
    };
    if find_program("bwrap").is_none() {
        return;
    }
    let root =
        std::env::temp_dir().join(format!("kraai-eval-transcript-{}", ulid::Ulid::generate()));
    let workspace = root.join("workspace");
    let transcript = root.join("transcript.jsonl");
    let script_output = root.join("script-output");
    fs::create_dir_all(workspace.join(".git")).unwrap();
    fs::File::create(&transcript).unwrap();
    fs::create_dir_all(&script_output).unwrap();
    let outcome = run_sandboxed(SandboxRequest {
        command: vec![
            shell.to_string_lossy().into_owned(),
            String::from("-c"),
            String::from(
                "printf '{}\\n' > \"$KRAAI_EVAL_TRANSCRIPT_PATH\" && printf stdout > \"$HOME/.kraai/data/script-output/stdout\"",
            ),
        ],
        workspace,
        timeout: kraai_test_support::HANG_TIMEOUT,
        network: NetworkPolicy::Disabled,
        proxy_bridge: None,
        environment: BTreeMap::new(),
        home_files: Vec::new(),
        extra_programs: Vec::new(),
        cargo_home: None,
        metrics_output: None,
        transcript_output: Some(transcript.clone()),
        script_output_dir: Some(script_output.clone()),
        resource_limits: None,
    })
    .unwrap();
    assert!(
        outcome.success(),
        "sandbox command failed: exit_code={:?}, timed_out={}, stdout={}, stderr={}",
        outcome.exit_code,
        outcome.timed_out,
        String::from_utf8_lossy(&outcome.stdout),
        String::from_utf8_lossy(&outcome.stderr)
    );
    assert!(
        fs::read(&transcript).unwrap() == b"{}\n",
        "the transcript was not persisted"
    );
    assert!(
        fs::read(script_output.join("stdout")).unwrap() == b"stdout",
        "full script output was not persisted"
    );
    fs::remove_dir_all(root).unwrap();
}

fn runner_args(
    network: NetworkPolicy,
    proxy_bridge: Option<BridgeMount>,
) -> Option<Result<Vec<String>>> {
    let shell = find_program("sh")?;
    find_program("bwrap")?;
    let workspace = std::env::temp_dir().join(format!(
        "kraai-eval-sandbox-network-{}",
        ulid::Ulid::generate()
    ));
    fs::create_dir_all(&workspace).unwrap();
    let args = build_args(&SandboxRequest {
        command: vec![
            shell.to_string_lossy().into_owned(),
            String::from("-c"),
            String::from("true"),
        ],
        workspace: workspace.clone(),
        timeout: kraai_test_support::HANG_TIMEOUT,
        network,
        proxy_bridge,
        environment: BTreeMap::new(),
        home_files: Vec::new(),
        extra_programs: Vec::new(),
        cargo_home: None,
        metrics_output: None,
        transcript_output: None,
        script_output_dir: None,
        resource_limits: None,
    });
    fs::remove_dir_all(workspace).unwrap();
    Some(args)
}

fn mounted_shell() -> PathBuf {
    let shell = find_program("sh").unwrap().canonicalize().unwrap();
    if shell.starts_with("/nix/store") {
        return shell;
    }
    Path::new("/runner").join(shell.file_name().unwrap())
}

fn sandboxed_command(args: &[String]) -> &[String] {
    let separator = args
        .iter()
        .position(|arg| arg == "--")
        .expect("bwrap arguments have no command");
    args.get(separator + 1..).unwrap_or_default()
}

#[test]
fn disabled_network_reaches_only_the_model_proxy_bridge() {
    let Some(shell) = find_program("sh") else {
        return;
    };
    let bridge = ProxyBridge::create(&shell).unwrap();
    let Some(args) = runner_args(NetworkPolicy::Disabled, Some(bridge.mount())) else {
        return;
    };
    let args = args.unwrap();
    let binds = bridge.mount().bind_args().unwrap();
    let prefix = BridgeMount::command_prefix();
    let command = sandboxed_command(&args);
    assert!(
        args.iter().any(|arg| arg == "--unshare-net"),
        "the runner shares the host network"
    );
    assert!(
        !args.iter().any(|arg| arg == "/etc/resolv.conf"),
        "the offline runner received host name resolution"
    );
    assert!(
        args.windows(binds.len()).any(|window| window == binds),
        "the bridge program or proxy socket directory is not mounted"
    );
    assert!(
        command.starts_with(&prefix)
            && command
                .get(prefix.len())
                .is_some_and(|program| Path::new(program) == mounted_shell()),
        "the runner does not start behind the proxy bridge: {command:?}"
    );
}

#[test]
fn enabled_network_runs_the_runner_on_the_host_network() {
    let Some(args) = runner_args(NetworkPolicy::Enabled, None) else {
        return;
    };
    let args = args.unwrap();
    let command = sandboxed_command(&args);
    assert!(
        !args.iter().any(|arg| arg == "--unshare-net"),
        "the networked runner lost host network access"
    );
    assert!(
        command
            .first()
            .is_some_and(|program| Path::new(program) == mounted_shell()),
        "the networked runner was wrapped: {command:?}"
    );
    let Some(shell) = find_program("sh") else {
        return;
    };
    let bridge = ProxyBridge::create(&shell).unwrap();
    let Some(bridged) = runner_args(NetworkPolicy::Enabled, Some(bridge.mount())) else {
        return;
    };
    assert!(
        bridged.is_err(),
        "the proxy bridge was accepted for a networked runner"
    );
}

#[test]
fn sandbox_path_puts_requested_programs_before_the_runner_directory() {
    let root = std::env::temp_dir().join(format!(
        "kraai-eval-sandbox-path-{}",
        ulid::Ulid::generate()
    ));
    let runner = root.join("runner/sh");
    let toolchain_cargo = root.join("toolchain/cargo");
    for program in [&runner, &root.join("runner/cargo"), &toolchain_cargo] {
        fs::create_dir_all(program.parent().unwrap()).unwrap();
        fs::write(program, b"").unwrap();
    }
    fs::create_dir_all(root.join("workspace")).unwrap();
    let runner_directory = root.join("runner").canonicalize().unwrap();
    let toolchain_directory = root.join("toolchain").canonicalize().unwrap();
    let args = build_args(&SandboxRequest {
        command: vec![runner.to_string_lossy().into_owned()],
        workspace: root.join("workspace"),
        timeout: kraai_test_support::HANG_TIMEOUT,
        network: NetworkPolicy::Disabled,
        proxy_bridge: None,
        environment: BTreeMap::new(),
        home_files: Vec::new(),
        extra_programs: vec![toolchain_cargo],
        cargo_home: None,
        metrics_output: None,
        transcript_output: None,
        script_output_dir: None,
        resource_limits: None,
    });
    fs::remove_dir_all(&root).unwrap();
    let args = args.unwrap();
    assert!(sandboxed_command(&args) == ["/runner/sh"]);
    let path = args
        .windows(3)
        .find(|window| window[0] == "--setenv" && window[1] == "PATH")
        .map(|window| window[2].clone())
        .expect("sandbox PATH was not set");
    let position = |directory: &Path| {
        path.split(':')
            .position(|entry| Path::new(entry) == directory)
            .unwrap_or_else(|| panic!("{} is not on the sandbox PATH {path}", directory.display()))
    };
    assert!(
        position(&toolchain_directory) < position(&runner_directory),
        "the runner directory shadows requested programs: {path}"
    );
}
