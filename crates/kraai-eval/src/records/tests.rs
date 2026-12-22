use super::*;

fn result(status: &str, ended_on_provider_failure: Option<bool>) -> RunResult {
    serde_json::from_value(serde_json::json!({
        "schema_version": 7,
        "experiment_id": "experiment",
        "artifact_path": "harness/task/attempt-1",
        "task_id": "task",
        "harness_name": "harness",
        "model_label": null,
        "attempt": 1,
        "runner_version": "1",
        "runner_artifact_sha256": "runner",
        "task_sha256": "task",
        "grader_sha256": "grader",
        "sandbox": {
            "backend": "sandbox",
            "network": "disabled",
            "environment_cleared": true,
            "max_memory_bytes": 1,
            "max_processes": 1,
            "cpu_quota_percent": 1
        },
        "status": status,
        "runner": null,
        "graders": [],
        "submission_sha256": null,
        "started_at_ms": 0,
        "completed_at_ms": 0,
        "duration_ms": 0,
        "model_proxy": null,
        "metrics": {
            "proxy": ended_on_provider_failure.map(|failed| serde_json::json!({
                "requests": 1,
                "successful_requests": 0,
                "failed_requests": 1,
                "duration_ms": 0,
                "usage": {
                    "total_tokens": 0,
                    "input_tokens": 0,
                    "output_tokens": 0,
                    "reasoning_tokens": 0,
                    "cache_read_tokens": 0
                },
                "ended_on_provider_failure": failed
            }))
        },
        "controller_failure": null,
        "provider_config_sha256": null,
        "rust_environment_programs": null
    }))
    .unwrap()
}

#[test]
fn only_eval_failures_and_runners_killed_by_the_provider_are_discarded() {
    for (status, provider_failed, reason) in [
        ("controller_failed", None, Some("controller")),
        ("runner_failed", Some(true), Some("provider")),
        ("runner_failed", Some(false), None),
        ("runner_failed", None, None),
        ("failed", Some(true), None),
        ("passed", Some(true), None),
    ] {
        assert!(result(status, provider_failed).discard_reason() == reason);
    }
}
