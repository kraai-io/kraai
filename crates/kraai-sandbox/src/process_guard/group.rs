use std::time::Duration;

use nix::sys::signal::{Signal, kill};
use nix::unistd::{Pid, getpgrp, getpid};

const ROUNDS: usize = 100;
const ROUND_INTERVAL: Duration = Duration::from_millis(10);

pub(super) fn kill_other_members() {
    let own = getpid();
    if getpgrp() != own {
        return;
    }
    for _ in 0..ROUNDS {
        let others: Vec<Pid> = live_members(own)
            .into_iter()
            .filter(|pid| *pid != own)
            .collect();
        if others.is_empty() {
            return;
        }
        for pid in others {
            let _ = kill(pid, Signal::SIGKILL);
        }
        std::thread::sleep(ROUND_INTERVAL);
    }
}

#[cfg(target_os = "linux")]
fn live_members(group: Pid) -> Vec<Pid> {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    entries
        .filter_map(|entry| {
            let pid = entry.ok()?.file_name().to_str()?.parse::<i32>().ok()?;
            let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
            let (_, fields) = stat.rsplit_once(')')?;
            let mut fields = fields.split_whitespace();
            let state = fields.next()?;
            let pgrp = fields.nth(1)?.parse::<i32>().ok()?;
            (!matches!(state, "Z" | "X") && pgrp == group.as_raw()).then(|| Pid::from_raw(pid))
        })
        .collect()
}

#[cfg(target_os = "macos")]
fn live_members(group: Pid) -> Vec<Pid> {
    crate::platform::macos::members::live_group_members(group.as_raw())
        .unwrap_or_default()
        .into_iter()
        .map(Pid::from_raw)
        .collect()
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn live_members(_group: Pid) -> Vec<Pid> {
    Vec::new()
}
