// Clippy only applies its allow-*-in-tests settings to helpers under a `cfg(test)` ancestor.
#![cfg(test)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use color_eyre::eyre::{Result, ensure};

fn temporary(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("kraai-{name}-{}", ulid::Ulid::generate()));
    fs::create_dir(&root).unwrap();
    root
}

fn kraai_profile() -> PathBuf {
    std::env::var_os("KRAAI_EVAL_ASSETS")
        .map(PathBuf::from)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../evals"))
        .join("harnesses/kraai-openai-responses.toml")
}

fn dry_run(eval: &Path, runner: &Path, extra: &[&str]) -> Result<serde_json::Value> {
    let output = Command::new(env!("CARGO_BIN_EXE_kraai-eval"))
        .args([
            "run",
            "terminal-bench",
            "--model",
            "gpt-6-astra",
            "--dry-run",
            "--price-input",
            "10",
            "--price-output",
            "50",
        ])
        .arg("--harness")
        .arg(kraai_profile())
        .arg("--eval-dir")
        .arg(eval)
        .arg("--runner")
        .arg(runner)
        .args(extra)
        .env("KRAAI_EVAL_HARBOR", std::env::temp_dir())
        .output()?;
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(serde_json::from_slice(&output.stdout)?)
}

#[test]
fn missing_uv_reports_a_harbor_launch_failure() {
    let root = temporary("benchmark-launch");
    let output = Command::new(env!("CARGO_BIN_EXE_kraai-eval"))
        .args(["check", "terminal-bench", "test", "--eval-dir"])
        .arg(root.join("eval"))
        .env("PATH", &root)
        .env("KRAAI_EVAL_HARBOR", &root)
        .current_dir(&root)
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("launch Harbor"));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn more_tasks_and_attempts_reuse_the_same_results_folder() {
    let root = temporary("benchmark-folder");
    let runner = std::env::current_exe().unwrap();
    let mut folders = Vec::new();
    for (count, attempts, concurrency, reruns) in [
        ("5", "1", "1", "0"),
        ("10", "1", "4", "2"),
        ("10", "2", "8", "3"),
    ] {
        let plan = dry_run(
            &root,
            &runner,
            &[
                "--reasoning",
                "low",
                "--tasks",
                count,
                "--attempts",
                attempts,
                "--concurrency",
                concurrency,
                "--max-reruns",
                reruns,
            ],
        )
        .unwrap();
        assert!(
            plan.get("dataset").and_then(serde_json::Value::as_str)
                == Some("terminal-bench/terminal-bench@4.1.0")
        );
        assert!(
            plan.get("concurrency").and_then(serde_json::Value::as_u64)
                == Some(concurrency.parse().unwrap())
        );
        assert!(
            plan.get("max_reruns").and_then(serde_json::Value::as_u64)
                == Some(reruns.parse().unwrap())
        );
        assert!(
            plan.get("tasks").and_then(serde_json::Value::as_u64) == Some(count.parse().unwrap())
        );
        folders.push(plan.get("results").cloned());
    }
    assert!(
        !root.join("prices.json").exists(),
        "a dry run saved a price"
    );
    assert!(folders.iter().all(|folder| Some(folder) == folders.first()));
    let folder = folders
        .first()
        .and_then(|folder| folder.as_ref())
        .and_then(serde_json::Value::as_str)
        .map(PathBuf::from)
        .unwrap_or_default();
    assert!(
        folder.starts_with(
            root.canonicalize()
                .unwrap()
                .join("terminal-bench-4.1.0/gpt-6-astra-low")
        )
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn terminal_bench_requires_a_task_count() {
    let root = temporary("benchmark-count");
    let result = dry_run(&root, &std::env::current_exe().unwrap(), &[]);
    assert!(
        result
            .as_ref()
            .is_err_and(|error| error.to_string().contains("terminal-bench needs --tasks N")),
        "{result:?}"
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn runner_changes_get_their_own_results_folder() {
    let root = temporary("benchmark-version");
    let runner = root.join("runner");
    let mut folders = Vec::new();
    for contents in ["first version", "second version"] {
        fs::write(&runner, contents).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&runner, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let plan = dry_run(&root.join("eval"), &runner, &["--tasks", "5"]).unwrap();
        folders.push(plan.get("results").cloned());
    }
    assert!(folders.first() != folders.last());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn terminal_bench_needs_a_model_proxy() {
    let root = temporary("benchmark-profile");
    let profile_path = root.join("harness.toml");
    let mut profile = kraai_eval::HarnessProfile::load(&kraai_profile()).unwrap();
    profile.kraai_provider = None;
    profile.args.clear();
    profile.proxy = kraai_eval::ProxyKind::None;
    fs::write(&profile_path, toml::to_string(&profile).unwrap()).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_kraai-eval"))
        .args([
            "run",
            "terminal-bench",
            "--dry-run",
            "--model",
            "test-model",
        ])
        .arg("--harness")
        .arg(&profile_path)
        .arg("--runner")
        .arg(std::env::current_exe().unwrap())
        .arg("--eval-dir")
        .arg(root.join("eval"))
        .env("KRAAI_EVAL_HARBOR", &root)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(
        stderr.contains("needs a harness with a model proxy"),
        "{stderr}"
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn api_key_proxies_need_the_upstream_variables_before_running() {
    let root = temporary("benchmark-upstream");
    let output = Command::new(env!("CARGO_BIN_EXE_kraai-eval"))
        .args(["run", "in-house", "--model", "test-model"])
        .arg("--harness")
        .arg(kraai_profile())
        .arg("--runner")
        .arg(std::env::current_exe().unwrap())
        .arg("--eval-dir")
        .arg(root.join("eval"))
        .env_remove("KRAAI_EVAL_BASE_URL")
        .env("KRAAI_EVAL_API_KEY", "key")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(stderr.contains("set KRAAI_EVAL_BASE_URL;"), "{stderr}");
    assert!(!root.join("eval").exists());
    fs::remove_dir_all(root).unwrap();
}
