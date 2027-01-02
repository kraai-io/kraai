use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use color_eyre::eyre::{Result, bail};

use crate::NetworkPolicy;
use crate::command::CommandOutcome;
#[cfg(target_os = "linux")]
use crate::command::run_trusted;

mod bridge;
#[cfg(target_os = "linux")]
mod closure;

pub(crate) use bridge::{BridgeMount, ProxyBridge};
pub use bridge::{PROXY_BRIDGE_COMMAND, ProxyBridgeRequest, run_proxy_bridge};

pub(crate) const NIX_STORE: &str = "/nix/store";

#[cfg_attr(
    not(target_os = "linux"),
    expect(dead_code, reason = "only the Linux sandbox reads these fields")
)]
pub(crate) struct SandboxRequest {
    pub command: Vec<String>,
    pub workspace: PathBuf,
    pub timeout: Duration,
    pub network: NetworkPolicy,
    pub proxy_bridge: Option<BridgeMount>,
    pub environment: BTreeMap<String, String>,
    pub home_files: Vec<(PathBuf, String)>,
    pub extra_programs: Vec<PathBuf>,
    pub cargo_home: Option<PathBuf>,
    pub metrics_output: Option<PathBuf>,
    pub transcript_output: Option<PathBuf>,
    pub script_output_dir: Option<PathBuf>,
    pub resource_limits: Option<ResourceLimits>,
}

#[derive(Debug, Clone)]
#[cfg_attr(
    not(target_os = "linux"),
    expect(dead_code, reason = "only the Linux sandbox applies resource limits")
)]
pub(crate) struct ResourceLimits {
    pub max_memory_bytes: u64,
    pub max_processes: u64,
    pub cpu_quota_percent: u64,
}

pub(crate) struct RustEnvironment {
    pub cargo: PathBuf,
    pub programs: Vec<PathBuf>,
}

impl RustEnvironment {
    pub fn program_identity(&self) -> Result<Vec<String>> {
        let mut programs = self
            .programs
            .iter()
            .map(|program| {
                program
                    .canonicalize()
                    .map(|path| path.to_string_lossy().into_owned())
            })
            .collect::<std::io::Result<Vec<_>>>()?;
        programs.sort();
        programs.dedup();
        Ok(programs)
    }
}

pub(crate) fn rust_environment() -> Result<RustEnvironment> {
    let toolchain = rust_toolchain();
    let cargo = rust_program("cargo", toolchain.as_deref())?;
    let required_program = |name: &str| {
        find_program(name).ok_or_else(|| {
            color_eyre::eyre::eyre!(
                "task requires a Rust development environment, but {name} was not found on PATH"
            )
        })
    };
    let mut programs = vec![
        cargo.clone(),
        rust_program("rustc", toolchain.as_deref())?,
        required_program("cc")?,
        required_program("git")?,
        required_program("rg")?,
        required_program("sed")?,
        required_program("ls")?,
        required_program("find")?,
        required_program("xargs")?,
    ];
    if let Some(pkg_config) = find_program("pkg-config") {
        programs.push(pkg_config);
    }
    Ok(RustEnvironment { cargo, programs })
}

pub(crate) fn rust_toolchain() -> Option<PathBuf> {
    std::env::var_os("KRAAI_EVAL_RUST_TOOLCHAIN")
        .map(PathBuf::from)
        .map(|toolchain| std::path::absolute(&toolchain).unwrap_or(toolchain))
}

pub(crate) fn rust_program(name: &str, toolchain: Option<&Path>) -> Result<PathBuf> {
    match toolchain {
        Some(toolchain) => {
            let program = toolchain
                .join("bin")
                .join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
            if !program.is_file() {
                bail!(
                    "{name} was not found in KRAAI_EVAL_RUST_TOOLCHAIN ({})",
                    toolchain.display()
                );
            }
            Ok(program)
        }
        None => find_program(name).ok_or_else(|| {
            color_eyre::eyre::eyre!(
                "task requires a Rust toolchain, but {name} was not found on PATH"
            )
        }),
    }
}

pub(crate) fn run_sandboxed(request: SandboxRequest) -> Result<CommandOutcome> {
    #[cfg(not(target_os = "linux"))]
    {
        let _ = request;
        bail!("the evaluation sandbox is currently only supported on Linux");
    }
    #[cfg(target_os = "linux")]
    {
        let bwrap = find_program("bwrap").ok_or_else(|| {
            color_eyre::eyre::eyre!(
                "bubblewrap is required; refusing to run evaluation unsandboxed"
            )
        })?;
        let args = build_args(&request)?;
        let mut command = if let Some(limits) = &request.resource_limits {
            let systemd_run = find_program("systemd-run").ok_or_else(|| {
                color_eyre::eyre::eyre!(
                    "systemd-run is required to enforce evaluation cgroup limits"
                )
            })?;
            vec![
                systemd_run.to_string_lossy().into_owned(),
                String::from("--user"),
                String::from("--scope"),
                String::from("--quiet"),
                String::from("--collect"),
                String::from("--property"),
                format!("MemoryMax={}", limits.max_memory_bytes),
                String::from("--property"),
                format!("TasksMax={}", limits.max_processes),
                String::from("--property"),
                format!("CPUQuota={}%", limits.cpu_quota_percent),
                bwrap.to_string_lossy().into_owned(),
            ]
        } else {
            vec![bwrap.to_string_lossy().into_owned()]
        };
        command.extend(args);
        let mut outcome = run_trusted(&command, &request.workspace, request.timeout)?;
        outcome.command = request.command;
        Ok(outcome)
    }
}

#[cfg(target_os = "linux")]
fn build_args(request: &SandboxRequest) -> Result<Vec<String>> {
    if request.command.is_empty() {
        bail!("sandbox command must not be empty");
    }
    let workspace = request.workspace.canonicalize()?;
    let program = request
        .command
        .first()
        .ok_or_else(|| color_eyre::eyre::eyre!("sandbox command must not be empty"))?;
    let runner = if Path::new(program).components().count() > 1 {
        PathBuf::from(program)
    } else {
        find_program(program).ok_or_else(|| {
            color_eyre::eyre::eyre!("sandbox program not found on PATH: {program}")
        })?
    }
    .canonicalize()?;
    let mut args = vec![
        "--new-session",
        "--die-with-parent",
        "--unshare-user",
        "--unshare-pid",
        "--proc",
        "/proc",
        "--dev",
        "/dev",
        "--tmpfs",
        "/tmp",
        "--dir",
        "/home",
        "--dir",
        "/home/eval",
        "--dir",
        "/home/eval/.cargo",
        "--dir",
        "/home/eval/.kraai",
        "--dir",
        "/home/eval/.kraai/data",
        "--dir",
        "/runner",
        "--dir",
        "/run",
        "--dir",
        "/run/kraai-eval",
        "--dir",
        "/nix",
        "--dir",
        "/nix/store",
        "--clearenv",
        "--setenv",
        "HOME",
        "/home/eval",
        "--setenv",
        "TMPDIR",
        "/tmp",
    ]
    .into_iter()
    .map(String::from)
    .collect::<Vec<_>>();
    let extra_programs = request
        .extra_programs
        .iter()
        .map(|program| program.canonicalize())
        .collect::<std::io::Result<Vec<_>>>()?;
    let mut executable_roots = extra_programs.clone();
    executable_roots.push(runner.clone());
    let mut path_entries = executable_roots
        .iter()
        .filter_map(|program| program.parent())
        .map(|path| path.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    path_entries.extend([String::from("/usr/bin"), String::from("/bin")]);
    let links = program_links(&request.extra_programs, &extra_programs, &path_entries);
    if !links.is_empty() {
        let directory = "/run/kraai-eval/programs";
        path_entries.insert(0, String::from(directory));
        args.extend([String::from("--dir"), String::from(directory)]);
        for (name, target) in links {
            args.extend([
                String::from("--symlink"),
                target.to_string_lossy().into_owned(),
                format!("{directory}/{}", name.to_string_lossy()),
            ]);
        }
    }
    let runner_name = runner
        .file_name()
        .ok_or_else(|| color_eyre::eyre::eyre!("sandbox program has no file name"))?;
    let runner_in_store = runner.starts_with(NIX_STORE);
    let mounted_runner = if runner_in_store {
        runner.clone()
    } else {
        Path::new("/runner").join(runner_name)
    }
    .to_string_lossy()
    .into_owned();
    args.extend([
        String::from("--setenv"),
        String::from("PATH"),
        path_entries.join(":"),
    ]);
    if let Some(cargo_home) = &request.cargo_home {
        let cargo_home = cargo_home.canonicalize()?;
        for directory in ["registry", "git"] {
            let source = cargo_home.join(directory);
            if source.is_dir() {
                args.extend([
                    String::from("--ro-bind"),
                    source.to_string_lossy().into_owned(),
                    format!("/home/eval/.cargo/{directory}"),
                ]);
            }
        }
        args.extend([
            String::from("--setenv"),
            String::from("CARGO_HOME"),
            String::from("/home/eval/.cargo"),
            String::from("--setenv"),
            String::from("CARGO_NET_OFFLINE"),
            String::from("true"),
        ]);
    }
    for (name, value) in &request.environment {
        if name.is_empty() || name.contains('=') || name.contains('\0') || value.contains('\0') {
            bail!("sandbox environment contains an invalid name or value");
        }
        args.extend([String::from("--setenv"), name.clone(), value.clone()]);
    }
    if let Some(metrics_output) = &request.metrics_output {
        let metrics_output = metrics_output.canonicalize()?;
        let sandbox_metrics_path = "/run/kraai-eval/harness-metrics.json";
        args.extend([
            String::from("--bind"),
            metrics_output.to_string_lossy().into_owned(),
            String::from(sandbox_metrics_path),
            String::from("--setenv"),
            String::from("KRAAI_EVAL_METRICS_PATH"),
            String::from(sandbox_metrics_path),
        ]);
    }
    if let Some(transcript_output) = &request.transcript_output {
        let transcript_output = transcript_output.canonicalize()?;
        let sandbox_transcript_path = "/run/kraai-eval/transcript.jsonl";
        args.extend([
            String::from("--bind"),
            transcript_output.to_string_lossy().into_owned(),
            String::from(sandbox_transcript_path),
            String::from("--setenv"),
            String::from("KRAAI_EVAL_TRANSCRIPT_PATH"),
            String::from(sandbox_transcript_path),
        ]);
    }
    if let Some(script_output_dir) = &request.script_output_dir {
        args.extend([
            String::from("--bind"),
            script_output_dir
                .canonicalize()?
                .to_string_lossy()
                .into_owned(),
            String::from("/home/eval/.kraai/data/script-output"),
        ]);
    }
    for (source, path) in &request.home_files {
        args.extend([
            String::from("--bind"),
            source.canonicalize()?.to_string_lossy().into_owned(),
            format!("/home/eval/{path}"),
        ]);
    }
    for root in ["/usr", "/bin", "/lib", "/lib64", "/etc/ssl/certs"] {
        if Path::new(root).exists() {
            args.extend([
                String::from("--ro-bind"),
                String::from(root),
                String::from(root),
            ]);
        }
    }
    if let Some(ca_bundle) = host_ca_bundle() {
        let sandbox_ca_bundle = "/run/kraai-eval/ca-bundle.crt";
        args.extend([
            String::from("--ro-bind"),
            ca_bundle.to_string_lossy().into_owned(),
            String::from(sandbox_ca_bundle),
            String::from("--setenv"),
            String::from("SSL_CERT_FILE"),
            String::from(sandbox_ca_bundle),
            String::from("--setenv"),
            String::from("NIX_SSL_CERT_FILE"),
            String::from(sandbox_ca_bundle),
        ]);
    }
    for interpreter in [
        "/bin/sh",
        "/bin/bash",
        "/bin/env",
        "/usr/bin/sh",
        "/usr/bin/bash",
        "/usr/bin/env",
    ] {
        let interpreter = Path::new(interpreter);
        if interpreter.is_file() {
            executable_roots.push(interpreter.canonicalize()?);
        }
    }
    executable_roots.sort();
    executable_roots.dedup();
    let mut closure_roots = Vec::new();
    for program in &executable_roots {
        closure_roots.extend(closure::runtime_roots(program)?);
    }
    if let Some(bridge) = &request.proxy_bridge {
        if request.network != NetworkPolicy::Disabled {
            bail!("the model proxy bridge only runs in a sandbox without network access");
        }
        closure_roots.extend(closure::linked_roots(&bridge.program)?);
        args.extend(bridge.bind_args()?);
    }
    closure_roots.sort();
    closure_roots.dedup();
    closure_roots.extend(
        extra_programs
            .into_iter()
            .filter(|program| !program.starts_with(NIX_STORE)),
    );
    for root in closure_roots {
        args.extend([
            String::from("--ro-bind"),
            root.to_string_lossy().into_owned(),
            root.to_string_lossy().into_owned(),
        ]);
    }
    args.extend([
        String::from("--bind"),
        workspace.to_string_lossy().into_owned(),
        String::from("/workspace"),
        String::from("--ro-bind"),
        workspace.join(".git").to_string_lossy().into_owned(),
        String::from("/workspace/.git"),
    ]);
    if !runner_in_store {
        args.extend([
            String::from("--ro-bind"),
            runner.to_string_lossy().into_owned(),
            mounted_runner.clone(),
        ]);
    }
    if request.network == NetworkPolicy::Disabled {
        args.push(String::from("--unshare-net"));
    } else {
        for file in ["/etc/resolv.conf", "/etc/hosts", "/etc/nsswitch.conf"] {
            if Path::new(file).exists() {
                args.extend([
                    String::from("--ro-bind"),
                    String::from(file),
                    String::from(file),
                ]);
            }
        }
    }
    args.extend([
        String::from("--chdir"),
        String::from("/workspace"),
        String::from("--"),
    ]);
    if request.proxy_bridge.is_some() {
        args.extend(BridgeMount::command_prefix());
    }
    args.push(mounted_runner);
    args.extend(
        request
            .command
            .iter()
            .skip(1)
            .map(|arg| arg.replace(&workspace.to_string_lossy().to_string(), "/workspace")),
    );
    Ok(args)
}

#[cfg(target_os = "linux")]
fn program_links<'a>(
    programs: &'a [PathBuf],
    targets: &'a [PathBuf],
    path_entries: &[String],
) -> BTreeMap<&'a std::ffi::OsStr, &'a Path> {
    let mut links = BTreeMap::new();
    for (program, target) in programs.iter().zip(targets) {
        if let Some(name) = program.file_name() {
            links.entry(name).or_insert(target.as_path());
        }
    }
    links.retain(|name, target| {
        path_entries
            .iter()
            .map(|directory| Path::new(directory).join(name))
            .find(|candidate| candidate.is_file())
            .as_deref()
            != Some(*target)
    });
    links
}

#[cfg(target_os = "linux")]
fn host_ca_bundle() -> Option<PathBuf> {
    std::env::var_os("SSL_CERT_FILE")
        .map(PathBuf::from)
        .into_iter()
        .chain([
            PathBuf::from("/etc/ssl/certs/ca-certificates.crt"),
            PathBuf::from("/etc/ssl/certs/ca-bundle.crt"),
        ])
        .find_map(|candidate| candidate.canonicalize().ok().filter(|path| path.is_file()))
}

fn find_program(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    #[cfg(windows)]
    let extensions = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into());
    #[cfg(not(windows))]
    let extensions = String::new();
    find_program_in(name, &path, &extensions)
}

fn find_program_in(name: &str, path: &std::ffi::OsStr, extensions: &str) -> Option<PathBuf> {
    std::env::split_paths(path).find_map(|directory| {
        let candidate = directory.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
        if std::path::Path::new(name).extension().is_some() {
            return None;
        }
        extensions
            .split(';')
            .map(str::trim)
            .filter(|extension| extension.starts_with('.') && !extension.contains(['/', '\\']))
            .map(|extension| directory.join(format!("{name}{extension}")))
            .find(|candidate| candidate.is_file())
    })
}

#[cfg(test)]
mod tests;
