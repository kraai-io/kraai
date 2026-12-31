import argparse
import asyncio
import json
import shutil
import signal
import sys
import tempfile
from pathlib import Path

from harbor.models.trial.config import SourceTrialConfig, TrialConfig
from harbor.trial.trial import Trial

from kraai_harbor.cli import patch_harbor
from kraai_harbor.state import interrupted, ungraded_trials, write_json


def save_grading(source: Path, graded: Path) -> bool:
    grading = json.loads((graded / "result.json").read_text())
    if interrupted(grading) or not grading.get("verifier"):
        return False
    result = json.loads((source / "result.json").read_text())
    for field in ("verifier", "verifier_result", "exception_info", "finished_at"):
        result[field] = grading.get(field)
    shutil.rmtree(source / "verifier", ignore_errors=True)
    if (graded / "verifier").exists():
        (graded / "verifier").rename(source / "verifier")
    (source / "exception.txt").unlink(missing_ok=True)
    if (graded / "exception.txt").exists():
        (graded / "exception.txt").rename(source / "exception.txt")
    write_json(source / "result.json", result)
    return True


async def regrade(sources: list[Path], directory: Path, concurrency: int) -> None:
    asyncio.get_running_loop().add_signal_handler(
        signal.SIGTERM, asyncio.current_task().cancel
    )
    limit = asyncio.Semaphore(concurrency)

    async def grade(source: Path) -> None:
        async with limit:
            saved = TrialConfig.model_validate_json((source / "config.json").read_text())
            config = TrialConfig.model_validate(
                {
                    **saved.model_dump(),
                    "trial_name": "",
                    "trials_dir": directory,
                    "source_trial": SourceTrialConfig(action="regrade", type="local", path=source),
                }
            )
            result = await (await Trial.create(config)).run()
        if save_grading(source, directory / config.trial_name):
            print(f"Finished grading {source.name}")
        else:
            reason = result.exception_info.exception_message if result.exception_info else "no result"
            print(f"Cannot grade {source.name}, so it will run again: {reason}", file=sys.stderr)

    async with asyncio.TaskGroup() as group:
        for source in sources:
            group.create_task(grade(source))


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--job-dir", required=True, type=Path)
    parser.add_argument("--concurrency", required=True, type=int)
    args = parser.parse_args()
    job = args.job_dir.resolve()
    with (
        tempfile.TemporaryDirectory(
            prefix="regrading-", dir=job.parent, ignore_cleanup_errors=True
        ) as directory,
        patch_harbor(),
    ):
        asyncio.run(regrade(ungraded_trials(job), Path(directory), args.concurrency))


if __name__ == "__main__":
    main()
