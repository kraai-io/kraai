use std::io;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use super::Launcher;

pub(super) fn command(program: &Path, root: &Path, oom_policy: Option<&str>) -> Command {
    let mut command = Command::new("systemd-run");
    command.args([
        "--user",
        "--scope",
        "--slice-inherit",
        "--quiet",
        "--collect",
        "--no-ask-password",
    ]);
    if let Some(policy) = oom_policy {
        command.arg(format!("--property=OOMPolicy={policy}"));
    }
    if [program, root]
        .iter()
        .any(|path| path.as_os_str().as_encoded_bytes().contains(&b'$'))
    {
        command.arg("--expand-environment=no");
    }
    command.arg("--").arg(program);
    command
}

pub(super) async fn prepare() -> Option<Launcher> {
    let groups = std::fs::read_to_string("/proc/self/cgroup").ok()?;
    let manager = format!("/user@{}.service/", nix::unistd::geteuid());
    let group = groups.lines().find_map(|line| line.strip_prefix("0::/"))?;
    if !group.contains(&manager) || !group.ends_with(".scope") {
        return None;
    }
    prepare_scope(&Path::new("/sys/fs/cgroup").join(group), property).await
}

async fn prepare_scope(
    path: &Path,
    lookup: impl AsyncFn(&str, Option<&str>) -> Option<String>,
) -> Option<Launcher> {
    if !path.join("cgroup.procs").exists() {
        return None;
    }
    for name in [
        "memory.max",
        "memory.high",
        "memory.swap.high",
        "memory.swap.max",
        "memory.zswap.max",
        "cpu.max",
        "io.max",
        "cpuset.cpus",
        "cpuset.mems",
    ] {
        if limit(path, name).ok()?.is_some() {
            return None;
        }
    }
    let unit = path.file_name()?.to_str()?;
    if let Some(tasks) = limit(path, "pids.max").ok()?
        && tasks != lookup("DefaultTasksMax", None).await?
    {
        return None;
    }
    let policy = lookup("OOMPolicy", Some(unit)).await?;
    let oom_policy = match policy.as_str() {
        "" => None,
        "continue" | "stop" | "kill" => Some(policy),
        _ => return None,
    };
    Some(Launcher::Scoped { oom_policy })
}

fn limit(path: &Path, name: &str) -> io::Result<Option<String>> {
    match std::fs::read_to_string(path.join(name)) {
        Ok(value) => Ok(value
            .split_whitespace()
            .next()
            .filter(|value| *value != "max")
            .map(str::to_owned)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

async fn property(name: &str, unit: Option<&str>) -> Option<String> {
    let mut command = tokio::process::Command::new("systemctl");
    command
        .args(["--user", "show", "--value", "--property", name, "--"])
        .args(unit)
        .stdin(Stdio::null())
        .kill_on_drop(true);
    let output = tokio::time::timeout(Duration::from_secs(2), command.output())
        .await
        .ok()?
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

#[cfg(test)]
mod tests;
