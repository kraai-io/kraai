use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::MetadataExt;

use color_eyre::eyre::{OptionExt, Result, WrapErr, ensure};
use rustix::fs::{major, minor};
use serde::Serialize;
use serde_json::{Value, json};

use super::proc_value;

pub(super) fn snapshot(frontends: &[u32], server_pid: Option<u32>) -> Value {
    let mut threads = BTreeMap::new();
    let mut launcher_pid = None;
    for pid in frontends.iter().copied().chain(server_pid) {
        let status = fs::read_to_string(format!("/proc/{pid}/status")).ok();
        let field = |name| proc_value(status.as_deref()?, name).ok();
        threads.insert(pid, field("Threads:"));
        if Some(pid) == server_pid {
            launcher_pid = field("PPid:").and_then(|value| u32::try_from(value).ok());
        }
    }
    let frontend_pid = frontends
        .iter()
        .find(|&&pid| Some(pid) != launcher_pid)
        .or_else(|| frontends.first());
    let (mappings, error) = match frontend_pid.copied().map(smaps).transpose() {
        Ok(mappings) => (mappings, None),
        Err(error) => (None, Some(format!("{error:#}"))),
    };
    json!({
        "threads_by_pid": threads,
        "launcher_pid": launcher_pid,
        "frontend_pid": frontend_pid,
        "frontend_mappings": mappings,
        "smaps_error": error,
    })
}

#[derive(Default, Serialize)]
struct Memory {
    private_dirty_kib: u64,
    pss_kib: u64,
}

#[derive(Default, Serialize)]
struct Mappings {
    executable: Memory,
    heap: Memory,
    stack: Memory,
    anonymous: Memory,
    other: Memory,
}

fn smaps(pid: u32) -> Result<Mappings> {
    let exe = fs::metadata(format!("/proc/{pid}/exe")).wrap_err("Reading executable metadata")?;
    let device = format!("{:02x}:{:02x}", major(exe.dev()), minor(exe.dev()));
    let inode = exe.ino().to_string();
    let data = fs::read(format!("/proc/{pid}/smaps")).wrap_err("Reading smaps")?;
    let mut mappings = Mappings::default();
    let mut found_executable = false;
    let mut current = &mut mappings.other;
    for line in String::from_utf8_lossy(&data).lines() {
        let mut fields = line.split_ascii_whitespace();
        let Some(key) = fields.next() else {
            continue;
        };
        match key {
            "Pss:" => current.pss_kib += proc_value(line, key)?,
            "Private_Dirty:" => current.private_dirty_kib += proc_value(line, key)?,
            range if range.contains('-') => {
                let dev = fields.nth(2).ok_or_eyre("Missing mapping device")?;
                let ino = fields.next().ok_or_eyre("Missing mapping inode")?;
                current = if dev == device && ino == inode {
                    found_executable = true;
                    &mut mappings.executable
                } else {
                    match fields.next() {
                        Some("[heap]") => &mut mappings.heap,
                        Some("[stack]") => &mut mappings.stack,
                        Some(name) if name.starts_with("[anon:") => &mut mappings.anonymous,
                        None if ino == "0" => &mut mappings.anonymous,
                        _ => &mut mappings.other,
                    }
                };
            }
            _ => {}
        }
    }
    ensure!(found_executable, "No executable mappings in smaps");
    Ok(mappings)
}
