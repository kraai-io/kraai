// Clippy only applies its allow-*-in-tests settings to helpers under a `cfg(test)` ancestor.
#![cfg(test)]
#![cfg(any(target_os = "linux", target_os = "macos"))]

use std::path::Path;
use std::process::{Command, Output};

use serde_json::Value;

const SANDBOXED: [&str; 3] = ["nushell-execution", "script-turn", "long-session-scripts"];
const SANDBOX_ERRORS: [&str; 2] = ["sandbox unavailable:", "SandboxUnavailable"];

fn kraai_perf(directory: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_kraai-perf"))
        .args(args)
        .current_dir(directory)
        .env("HOME", directory)
        .output()
        .unwrap()
}

#[test]
fn every_workload_runs_and_verifies() {
    let directory = tempfile::tempdir().unwrap();
    let listed = kraai_perf(directory.path(), &["list"]);
    let catalog: Vec<Value> = serde_json::from_slice(&listed.stdout).unwrap();
    let names: Vec<&str> = catalog
        .iter()
        .filter_map(|workload| workload.get("name")?.as_str())
        .collect();
    assert!(!names.is_empty(), "no workloads are listed");

    std::thread::scope(|scope| {
        for name in names {
            let directory = directory.path();
            scope.spawn(move || {
                let output = kraai_perf(directory, &["sample", name]);
                let error = String::from_utf8_lossy(&output.stderr);
                if cfg!(target_os = "linux")
                    && SANDBOXED.contains(&name)
                    && SANDBOX_ERRORS.iter().any(|text| error.contains(text))
                {
                    return;
                }
                assert!(output.status.success(), "{name} failed: {error}");
                let sample: Value = serde_json::from_slice(&output.stdout).unwrap();
                assert!(
                    sample.get("wall_ns").and_then(Value::as_u64) > Some(0),
                    "{name} recorded no elapsed time"
                );
            });
        }
    });
}
