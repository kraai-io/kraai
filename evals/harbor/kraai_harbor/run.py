import argparse
import asyncio
import json
import subprocess
import signal
import copy
import sys
from pathlib import Path

from kraai_harbor.spec import RunnerSpec
from kraai_harbor.plan import prepare_initial_config, reconcile_job
from kraai_harbor.datasets import (
    eligible_tasks,
    harbor_task_name,
    local_task_name,
    order_tasks,
    select_tasks,
)
from kraai_harbor.state import (
    discard_trials,
    prepare_run,
    progress,
    run_lock,
    sort_trials,
    ungraded_trials,
    write_json,
)


def validate_requested_tasks(requested: list[str], available: set[str]) -> None:
    missing = sorted(set(requested) - available)
    if missing:
        raise ValueError(
            "Task names not found in the selected dataset: " + ", ".join(missing)
        )


async def preflight_tasks(dataset: str, requested: list[str]) -> list[str]:
    from harbor.models.job.config import DatasetConfig

    name, version = dataset.rsplit("@", 1)
    try:
        async with asyncio.timeout(60):
            resolved = await DatasetConfig(
                name=name,
                ref=version if "/" in name else None,
                version=version if "/" not in name else None,
            ).get_task_configs()
    except TimeoutError as error:
        raise ValueError("Timed out resolving the selected public dataset") from error
    available = eligible_tasks(
        dataset, {local_task_name(dataset, task.get_task_id().get_name()) for task in resolved}, requested
    )
    validate_requested_tasks(requested, available)
    return order_tasks(dataset, sorted(requested or available))


def build_command(
    args: argparse.Namespace, task_config: Path | None = None
) -> list[str]:
    if args.attempts < 1:
        raise ValueError("Attempts must be positive")
    if args.concurrency < 1:
        raise ValueError("Concurrency must be positive")
    if args.max_reruns < 0:
        raise ValueError("Max reruns must not be negative")
    count = getattr(args, "task_count", None)
    if count is not None and count < 1:
        raise ValueError("Task count must be positive")
    if not args.task_name and not args.full_dataset and count is None:
        raise ValueError("Select --task-name, --task-count, or --full-dataset")
    if sum((bool(args.task_name), args.full_dataset, count is not None)) > 1:
        raise ValueError("Use exactly one task selection mode")
    if len(set(args.task_name)) != len(args.task_name):
        raise ValueError("Duplicate task names")
    if any(any(character in name for character in "*?[") for name in args.task_name):
        raise ValueError("Task names must be exact names, not glob patterns")
    if "@" not in args.dataset or not args.dataset.rsplit("@", 1)[1]:
        raise ValueError("Public datasets must include an explicit @version")
    if args.oracle == (args.spec is not None):
        raise ValueError(
            "Select --spec for a harness or --oracle for reference solutions"
        )
    spec = RunnerSpec.load(args.spec) if args.spec is not None else None
    if spec is not None and args.model is not None and args.model != spec.model:
        raise ValueError("Requested model must match the runner spec")
    job_dir = args.job_dir.resolve()
    command = [
        sys.executable,
        "-m",
        "kraai_harbor.cli",
        "run",
        *(["--config", str(task_config)] if task_config else ["--dataset", args.dataset]),
        "--jobs-dir",
        str(job_dir.parent),
        "--job-name",
        job_dir.name,
        "--n-attempts",
        str(args.attempts),
        "--n-concurrent",
        str(args.concurrency),
        "--max-retries",
        "0",
        "--env",
        "docker",
    ]
    if spec is None:
        command.extend(("--agent", "oracle"))
    else:
        command.extend(
            (
                "--agent",
                "kraai_harbor.agent:KraaiAgent"
                if spec.harness == "kraai"
                else "kraai_harbor.agent:ProfileAgent",
                "--model",
                spec.model,
                "--agent-kwarg",
                f"spec_path={job_dir / 'kraai-eval-spec.json'}",
            )
        )
    for name in ([] if task_config else args.task_name):
        command.extend(("--include-task-name", harbor_task_name(args.dataset, name)))
    for path in args.docker_compose:
        command.extend(("--extra-docker-compose", str(path.resolve(strict=True))))
    for host in args.allow_agent_host:
        command.extend(("--allow-agent-host", host))
    return command


def regrade_command(args: argparse.Namespace) -> list[str]:
    return [
        sys.executable,
        "-m",
        "kraai_harbor.regrade",
        "--job-dir",
        str(args.job_dir.resolve()),
        "--concurrency",
        str(args.concurrency),
    ]


def run_harbor(command: list[str], lock) -> tuple[int, bool]:
    child = subprocess.Popen(command, pass_fds=(lock.fileno(),), start_new_session=True)
    stopped = []

    def stop(*_):
        stopped.append(True)
        child.send_signal(signal.SIGINT)

    previous = {event: signal.signal(event, stop) for event in (signal.SIGINT, signal.SIGTERM)}
    try:
        return child.wait(), bool(stopped)
    finally:
        for event, handler in previous.items():
            signal.signal(event, handler)


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--spec", type=Path)
    parser.add_argument("--oracle", action="store_true")
    parser.add_argument("--dataset", required=True)
    parser.add_argument("--job-dir", required=True, type=Path)
    parser.add_argument("--lock-file", required=True, type=Path)
    parser.add_argument("--task-name", action="append", default=[])
    parser.add_argument("--full-dataset", action="store_true")
    parser.add_argument("--attempts", type=int, default=1)
    parser.add_argument("--concurrency", type=int, default=1)
    parser.add_argument("--max-reruns", type=int, default=0)
    parser.add_argument("--model")
    parser.add_argument("--task-count", type=int)
    parser.add_argument("--docker-compose", action="append", type=Path, default=[])
    parser.add_argument("--allow-agent-host", action="append", default=[])
    parser.add_argument("--print-command", "--dry-run", action="store_true")
    args = parser.parse_args()
    try:
        command = build_command(args)
    except (ValueError, OSError) as error:
        parser.error(str(error))
    if args.print_command:
        tasks = asyncio.run(preflight_tasks(args.dataset, args.task_name))
        args.task_name = (
            select_tasks(args.dataset, tasks, args.task_count)
            if args.task_count
            else tasks
        )
        args.task_count = None
        args.full_dataset = False
        print("Preview selects the same tasks but Harbor may execute them in dataset order, not Kraai priority order.", file=sys.stderr)
        command = build_command(args)
        print(json.dumps(command, indent=2))
        return
    try:
        with run_lock(args.lock_file.resolve()) as lock:
            tasks = asyncio.run(preflight_tasks(args.dataset, args.task_name))
            if args.task_count is not None:
                tasks = select_tasks(args.dataset, tasks, args.task_count)
            summary = prepare_run(args, tasks)
            write_json(args.job_dir.parent / "summary.json", summary)
            selected = copy.copy(args)
            selected.task_count = None
            selected.full_dataset = False
            selected.task_name = tasks
            command = build_command(selected)
            if not summary["remaining"]:
                return
            try:
                while True:
                    if ungraded_trials(args.job_dir):
                        code, stopped = run_harbor(regrade_command(args), lock)
                        if code or stopped:
                            break
                    discard_trials(args.job_dir, args.max_reruns)
                    if not progress(
                        args.job_dir, args.dataset, tasks, args.attempts, args.max_reruns
                    )["remaining"]:
                        break
                    if (args.job_dir / "config.json").exists():
                        asyncio.run(reconcile_job(args, tasks))
                        command = [
                            sys.executable,
                            "-m",
                            "kraai_harbor.cli",
                            "jobs",
                            "resume",
                            "--job-path",
                            str(args.job_dir.resolve()),
                        ]
                    else:
                        task_config = asyncio.run(prepare_initial_config(selected, tasks))
                        command = build_command(selected, task_config)
                    code, stopped = run_harbor(command, lock)
                    if code or stopped or not sort_trials(args.job_dir, args.max_reruns)[2]:
                        break
            finally:
                summary = progress(args.job_dir, args.dataset, tasks, args.attempts, args.max_reruns)
                write_json(args.job_dir.parent / "summary.json", summary)
            raise SystemExit(code)
    except (ValueError, OSError) as error:
        parser.error(str(error))


if __name__ == "__main__":
    main()
