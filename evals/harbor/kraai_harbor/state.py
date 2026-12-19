import fcntl
import hashlib
import json
import os
import uuid
from contextlib import contextmanager
from datetime import datetime
from pathlib import Path

from kraai_harbor.datasets import local_task_name, source_repositories
from kraai_harbor.sources import source_urls


def write_json(path: Path, value: object) -> None:
    temporary = path.with_suffix(".tmp")
    with temporary.open("w") as stream:
        json.dump(value, stream, indent=2)
        stream.write("\n")
        stream.flush()
        os.fsync(stream.fileno())
    temporary.replace(path)


@contextmanager
def run_lock(path: Path):
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("a") as lock:
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError as error:
            raise ValueError(f"Benchmark is already running: {path}") from error
        yield lock


def file_digest(path: Path) -> str:
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def run_identity(args) -> dict:
    return {
        "schema_version": 2,
        "dataset": args.dataset,
        "oracle": args.oracle,
        "model": args.model,
        "spec": json.loads(args.spec.read_text()) if args.spec else None,
        "docker_compose": [
            {"path": str(path.resolve()), "sha256": file_digest(path)}
            for path in args.docker_compose
        ],
        "allow_agent_host": sorted(args.allow_agent_host),
    }


def load_saved_result(path: Path) -> dict:
    try:
        result = json.loads(path.read_text())
        if not isinstance(result, dict):
            raise ValueError("expected an object")
        name = result.get("task_name")
        if not isinstance(name, str) or not name.split("/")[-1].strip():
            raise ValueError("expected a nonempty task_name")
        finished = result.get("finished_at")
        if finished is not None and (not isinstance(finished, str) or not finished.strip()):
            raise ValueError("expected a timestamp or null for finished_at")
        for field in ("exception_info", "verifier_result"):
            value = result.get(field)
            if value is not None and not isinstance(value, dict):
                raise ValueError(f"expected an object or null for {field}")
        exception_type = (result.get("exception_info") or {}).get("exception_type")
        if exception_type is not None and not isinstance(exception_type, str):
            raise ValueError("expected a string for exception_type")
        rewards = (result.get("verifier_result") or {}).get("rewards")
        if rewards is not None and not isinstance(rewards, dict):
            raise ValueError("expected an object or null for rewards")
        return result
    except (ValueError, OSError) as error:
        raise ValueError(
            f"Cannot read saved trial {path}; refusing to rerun it: {error}"
        ) from error


def proxy_events(trial: Path) -> list[dict]:
    try:
        lines = (trial / "kraai-controller" / "proxy.events.jsonl").read_text().splitlines()
    except OSError:
        return []
    events = []
    for line in lines:
        try:
            event = json.loads(line)
        except ValueError:
            continue
        if isinstance(event, dict):
            events.append(event)
    return events


def failed_request(event: dict) -> bool:
    status = event.get("status")
    if event.get("error") is not None:
        return True
    if status == 429:
        # The proxy answers its own request cap with an empty 429.
        return event.get("response_bytes") != 0
    if status == 200:
        # A streamed response that failed partway ends without usage.
        return event.get("path") == "/v1/responses" and event.get("usage") is None
    return isinstance(status, int) and status >= 500


def milliseconds(value: object) -> float | None:
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        return None
    return float(value)


def timestamp_ms(value: object) -> float | None:
    if not isinstance(value, str):
        return None
    try:
        return datetime.fromisoformat(value).timestamp() * 1000
    except ValueError:
        return None


def provider_delay_ms(events: list[dict], end_ms: float) -> float:
    """Time spent on failed provider requests and waiting before the next request."""
    delay = 0.0
    for event, following in zip(events, [*events[1:], None]):
        finished = milliseconds(event.get("timestamp_ms"))
        if not failed_request(event) or finished is None:
            continue
        delay += milliseconds(event.get("duration_ms")) or 0
        resumed = end_ms
        if following is not None:
            next_finished = milliseconds(following.get("timestamp_ms"))
            if next_finished is None:
                continue
            resumed = next_finished - (milliseconds(following.get("duration_ms")) or 0)
        delay += max(0.0, resumed - finished)
    return delay


def lost_time_to_provider(events: list[dict], result: dict) -> bool:
    execution = result.get("agent_execution") or {}
    started = timestamp_ms(execution.get("started_at"))
    finished = timestamp_ms(execution.get("finished_at"))
    if started is None or finished is None or finished <= started:
        return False
    return provider_delay_ms(events, finished) >= 0.1 * (finished - started)


def needs_rerun(trial: Path, result: dict) -> bool:
    exception = result.get("exception_info") or {}
    events = proxy_events(trial)
    return (
        not result.get("finished_at")
        or exception.get("exception_type") == "CancelledError"
        or (
            bool(exception)
            and (not result.get("agent_setup") or bool(events) and failed_request(events[-1]))
        )
        or (
            exception.get("exception_type") == "AgentTimeoutError"
            and lost_time_to_provider(events, result)
        )
    )


def completed_trials(job: Path) -> list[dict]:
    results = []
    for path in sorted(job.glob("*/result.json")):
        result = load_saved_result(path)
        if not needs_rerun(path.parent, result):
            results.append(result)
    return results


def progress(job: Path, dataset: str, tasks: list[str], attempts: int) -> dict:
    counts = {
        task: {"completed": 0, "passed": 0, "failed": 0, "errors": 0, "leaked": 0}
        for task in tasks
    }
    known = source_repositories(dataset)
    leaks = []
    for result in completed_trials(job):
        task = local_task_name(dataset, result["task_name"])
        if task not in counts:
            continue
        count = counts[task]
        count["completed"] += 1
        trial = result.get("trial_name")
        urls = (
            source_urls(job / trial, task, known)
            if isinstance(trial, str) and trial not in ("", "..") and Path(trial).name == trial
            else []
        )
        if urls:
            count["leaked"] += 1
            leaks.append({"trial": trial, "task": task, "urls": urls})
        reward = (result.get("verifier_result") or {}).get("rewards") or {}
        if result.get("exception_info"):
            count["errors"] += 1
        elif reward.get("reward") == 1:
            count["passed"] += 1
        else:
            count["failed"] += 1
    for count in counts.values():
        count["remaining"] = max(0, attempts - count["completed"])
    return {
        "attempts_per_task": attempts,
        "completed": sum(count["completed"] for count in counts.values()),
        "remaining": sum(count["remaining"] for count in counts.values()),
        "tasks": counts,
        "leaks": leaks,
    }


def archive_interrupted(job: Path) -> None:
    for trial in sorted(job.iterdir()):
        if not trial.is_dir() or not any(
            (trial / name).exists() for name in ("config.json", "lock.json")
        ):
            continue
        path = trial / "result.json"
        result = load_saved_result(path) if path.exists() else None
        if result and not needs_rerun(trial, result):
            continue
        archive = job.parent / "interrupted"
        archive.mkdir(exist_ok=True)
        trial.rename(archive / f"{trial.name}-{uuid.uuid4().hex}")


def prepare_run(args, tasks: list[str]) -> dict:
    job = args.job_dir.resolve()
    identity = run_identity(args)
    manifest_path = job / "kraai-run.json"
    if manifest_path.exists():
        manifest = json.loads(manifest_path.read_text())
        manifest["identity"] = identity
    else:
        if job.exists() and any(job.iterdir()):
            raise ValueError(
                "Existing directory has no Kraai run manifest; use a new output directory"
            )
        job.mkdir(parents=True, exist_ok=True)
        manifest = {"identity": identity, "tasks": tasks, "attempts": args.attempts}
    manifest["tasks"] = list(dict.fromkeys(manifest["tasks"] + tasks))
    manifest["selected_tasks"] = tasks
    manifest["attempts"] = args.attempts
    if args.spec:
        write_json(job / "kraai-eval-spec.json", identity["spec"])
    summary = progress(job, args.dataset, tasks, args.attempts)
    write_json(manifest_path, manifest)
    return summary
