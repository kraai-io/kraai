import fcntl
import hashlib
import json
import os
import uuid
from collections import Counter
from contextlib import contextmanager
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
        steps = result.get("step_results")
        if steps is not None and (
            not isinstance(steps, list) or not all(isinstance(step, dict) for step in steps)
        ):
            raise ValueError("expected a list of objects or null for step_results")
        for phase in [result, *(steps or [])]:
            for field in ("exception_info", "agent_execution", "verifier_result"):
                value = phase.get(field)
                if value is not None and not isinstance(value, dict):
                    raise ValueError(f"expected an object or null for {field}")
            exception_type = (phase.get("exception_info") or {}).get("exception_type")
            if exception_type is not None and not isinstance(exception_type, str):
                raise ValueError("expected a string for exception_type")
            rewards = (phase.get("verifier_result") or {}).get("rewards")
            if rewards is not None and not isinstance(rewards, dict):
                raise ValueError("expected an object or null for rewards")
        return result
    except (ValueError, OSError) as error:
        raise ValueError(
            f"Cannot read saved trial {path}; refusing to rerun it: {error}"
        ) from error


def provider_failed(trial: Path) -> bool:
    try:
        metrics = json.loads((trial / "kraai-controller" / "proxy-metrics.json").read_text())
    except (OSError, ValueError):
        return False
    return isinstance(metrics, dict) and metrics.get("ended_on_provider_failure") is True


def phases(result: dict) -> list[dict]:
    return [result, *(result.get("step_results") or [])]


def interrupted(result: dict) -> bool:
    exception = result.get("exception_info") or {}
    return (
        not result.get("finished_at")
        or exception.get("exception_type") == "CancelledError"
        or not any(
            phase.get(field) is not None
            for phase in phases(result)
            for field in ("exception_info", "verifier_result")
        )
    )


def agent_completed(trial: Path) -> bool:
    try:
        metrics = json.loads((trial / "kraai-controller" / "runner-metrics.json").read_text())
    except (OSError, ValueError):
        return False
    return isinstance(metrics, dict) and metrics.get("completed") is True


def agent_ran(result: dict) -> bool:
    return any(phase.get("agent_execution") for phase in phases(result))


def ended_with_exception(result: dict) -> bool:
    last_step = (result.get("step_results") or [])[-1:]
    return any(phase.get("exception_info") for phase in [result, *last_step])


def failed_outside_agent(trial: Path, result: dict) -> bool:
    return ended_with_exception(result) and (not agent_ran(result) or provider_failed(trial))


def discarded_trials(job: Path) -> list[dict]:
    discarded = []
    for path in sorted((job.parent / "discarded").glob("*/result.json")):
        try:
            result = load_saved_result(path)
        except ValueError:
            continue
        if interrupted(result):
            continue
        discarded.append(
            {
                "trial": result.get("trial_name"),
                "task": result["task_name"],
                "reason": "provider" if agent_ran(result) else "environment",
            }
        )
    return discarded


def sort_trials(job: Path, max_reruns: int) -> tuple[list[dict], list[Path], list[Path]]:
    used = Counter(trial["task"] for trial in discarded_trials(job))
    completed, unfinished, discarded = [], [], []
    for trial in sorted(job.iterdir()) if job.is_dir() else []:
        if not trial.is_dir() or not any(
            (trial / name).exists() for name in ("config.json", "lock.json", "result.json")
        ):
            continue
        path = trial / "result.json"
        result = load_saved_result(path) if path.exists() else None
        if result is None or interrupted(result):
            unfinished.append(trial)
        elif failed_outside_agent(trial, result) and used[result["task_name"]] < max_reruns:
            used[result["task_name"]] += 1
            discarded.append(trial)
        else:
            completed.append(result)
    return completed, unfinished, discarded


def ungraded_trials(job: Path) -> list[Path]:
    return [
        trial
        for trial in sort_trials(job, 0)[1]
        if (trial / "result.json").exists() and agent_completed(trial)
    ]


def completed_trials(job: Path, max_reruns: int) -> list[dict]:
    return sort_trials(job, max_reruns)[0]


def progress(job: Path, dataset: str, tasks: list[str], attempts: int, max_reruns: int) -> dict:
    counts = {
        task: {"completed": 0, "passed": 0, "failed": 0, "errors": 0, "leaked": 0, "discarded": 0}
        for task in tasks
    }
    known = source_repositories(dataset)
    leaks = []
    for result in completed_trials(job, max_reruns):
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
        if ended_with_exception(result):
            count["errors"] += 1
        elif reward.get("reward") == 1:
            count["passed"] += 1
        else:
            count["failed"] += 1
    discarded = [
        {**trial, "task": local_task_name(dataset, trial["task"])} for trial in discarded_trials(job)
    ]
    for trial in discarded:
        if trial["task"] in counts:
            counts[trial["task"]]["discarded"] += 1
    for count in counts.values():
        count["remaining"] = max(0, attempts - count["completed"])
    return {
        "attempts_per_task": attempts,
        "completed": sum(count["completed"] for count in counts.values()),
        "remaining": sum(count["remaining"] for count in counts.values()),
        "tasks": counts,
        "leaks": leaks,
        "discarded": discarded,
    }


def discard_trials(job: Path, max_reruns: int) -> None:
    _, unfinished, discarded = sort_trials(job, max_reruns)
    archive = job.parent / "discarded"
    for trial in unfinished + discarded:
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
    summary = progress(job, args.dataset, tasks, args.attempts, args.max_reruns)
    write_json(manifest_path, manifest)
    return summary
