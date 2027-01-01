import argparse
import json
from pathlib import Path
from unittest.mock import patch

from fixtures import Fixture
from kraai_harbor import datasets
from kraai_harbor.datasets import (
    SOURCE_REPOSITORIES,
    TERMINAL_BENCH,
    eligible_tasks,
    order_tasks,
    select_tasks,
)
from kraai_harbor.state import discard_trials, prepare_run, progress, run_lock


class StateTests(Fixture):
    def setUp(self):
        super().setUp()
        self.args = argparse.Namespace(
            spec=self.spec_path,
            oracle=False,
            dataset="test@1",
            model=None,
            job_dir=self.root / "job",
            attempts=2,
            task_name=["one", "two"],
            full_dataset=False,
            docker_compose=[],
            allow_agent_host=[],
            max_reruns=0,
        )
        self.tasks = ["one", "two"]

    def trial(self, name, task, reward=1, error=None, finished=True, agent_started=True, steps=False):
        execution = {"started_at": "2026-09-20T00:00:00Z"}
        path = self.args.job_dir / name
        path.mkdir(parents=True)
        (path / "config.json").write_text("{}")
        (path / "result.json").write_text(
            json.dumps(
                {
                    "task_name": task,
                    "trial_name": name,
                    "finished_at": "2026-09-20T00:00:00Z" if finished else None,
                    "verifier_result": {"rewards": {"reward": reward}},
                    "exception_info": {"exception_type": error} if error else None,
                    "agent_setup": {"started_at": "2026-09-20T00:00:00Z"},
                    "agent_execution": None if steps or not agent_started else execution,
                    "step_results": [{"agent_execution": execution}] if steps else None,
                }
            )
        )
        return path

    def test_errors_from_failed_model_requests_or_environments_are_discarded(self):
        self.args.max_reruns = 3
        prepare_run(self.args, self.tasks)
        for name, task, error, provider_failed in [
            ("overloaded", "one", "NonZeroAgentExitCodeError", True),
            ("timed-out-waiting", "one", "AgentTimeoutError", True),
            ("agent-bug", "one", "NonZeroAgentExitCodeError", False),
            ("passed-after-retries", "two", None, True),
        ]:
            trial = self.trial(name, task, reward=0 if error else 1, error=error)
            (trial / "kraai-controller").mkdir()
            (trial / "kraai-controller/proxy-metrics.json").write_text(
                json.dumps({"ended_on_provider_failure": provider_failed})
            )
        self.trial("environment-failed", "two", reward=0, error="RuntimeError", agent_started=False)
        self.trial("later-step-failed", "two", reward=0, error="RuntimeError", steps=True)
        self.trial("cancelled", "two", error="CancelledError")
        summary = progress(self.args.job_dir, self.args.dataset, self.tasks, 2, self.args.max_reruns)
        self.assertEqual(summary["tasks"]["one"]["errors"], 1)
        self.assertEqual(summary["tasks"]["one"]["remaining"], 1)
        self.assertEqual(summary["tasks"]["two"]["passed"], 1)
        self.assertEqual(summary["tasks"]["two"]["errors"], 1)
        discard_trials(self.args.job_dir, self.args.max_reruns)
        self.assertEqual(
            sorted(path.name for path in self.args.job_dir.iterdir() if path.is_dir()),
            ["agent-bug", "later-step-failed", "passed-after-retries"],
        )
        self.assertEqual(len(list(self.root.glob("discarded/*"))), 4)
        summary = progress(self.args.job_dir, self.args.dataset, self.tasks, 2, self.args.max_reruns)
        self.assertEqual(summary["tasks"]["one"]["discarded"], 2)
        self.assertEqual(summary["tasks"]["two"]["discarded"], 1)
        self.assertEqual(
            sorted((trial["trial"], trial["reason"]) for trial in summary["discarded"]),
            [
                ("environment-failed", "environment"),
                ("overloaded", "provider"),
                ("timed-out-waiting", "provider"),
            ],
        )

    def test_exceptions_recorded_on_the_last_step_count_as_the_trial_failing(self):
        self.args.max_reruns = 1
        prepare_run(self.args, self.tasks)
        ran = {"agent_execution": {"started_at": "2026-09-20T00:00:00Z"}}
        failed = {**ran, "exception_info": {"exception_type": "NonZeroAgentExitCodeError"}}
        setup_failed = {"exception_info": {"exception_type": "RuntimeError"}}
        for task, steps, provider_failed, outcome in [
            ("provider", [ran, failed], True, "discarded"),
            ("setup", [setup_failed], False, "discarded"),
            ("agent-bug", [ran, failed], False, "errors"),
            ("recovered", [failed, ran], True, "passed"),
        ]:
            with self.subTest(task=task):
                trial = self.trial(task, task, steps=True)
                path = trial / "result.json"
                path.write_text(json.dumps({**json.loads(path.read_text()), "step_results": steps}))
                (trial / "kraai-controller").mkdir()
                (trial / "kraai-controller/proxy-metrics.json").write_text(
                    json.dumps({"ended_on_provider_failure": provider_failed})
                )
                discard_trials(self.args.job_dir, self.args.max_reruns)
                summary = progress(self.args.job_dir, self.args.dataset, [task], 1, self.args.max_reruns)
                self.assertEqual(summary["tasks"][task][outcome], 1)
                self.assertEqual(summary["remaining"], int(outcome == "discarded"))

    def test_discards_stop_at_the_limit_and_later_failures_count_as_errors(self):
        prepare_run(self.args, self.tasks)
        self.trial("first", "one", reward=0, error="RuntimeError", agent_started=False)
        discard_trials(self.args.job_dir, self.args.max_reruns)
        summary = progress(self.args.job_dir, self.args.dataset, self.tasks, 2, self.args.max_reruns)
        self.assertEqual(summary["tasks"]["one"]["errors"], 1)
        self.assertEqual(summary["discarded"], [])
        self.args.max_reruns = 1
        self.trial("second", "one", reward=0, error="RuntimeError", agent_started=False)
        discard_trials(self.args.job_dir, self.args.max_reruns)
        self.trial("third", "one", reward=0, error="RuntimeError", agent_started=False)
        discard_trials(self.args.job_dir, self.args.max_reruns)
        self.assertEqual(
            sorted(path.name for path in self.args.job_dir.iterdir() if path.is_dir()),
            ["second", "third"],
        )
        summary = progress(self.args.job_dir, self.args.dataset, self.tasks, 2, self.args.max_reruns)
        self.assertEqual(summary["tasks"]["one"]["errors"], 2)
        self.assertEqual(summary["tasks"]["one"]["discarded"], 1)
        self.assertEqual([trial["trial"] for trial in summary["discarded"]], ["first"])

    def test_resume_counts_passes_failures_and_errors_but_not_cancellation(self):
        prepare_run(self.args, self.tasks)
        self.trial("one-pass", "one")
        self.trial("one-fail", "one", reward=0)
        self.trial("two-error", "two", error="AgentTimeoutError")
        cancelled = self.trial("two-cancelled", "two", error="CancelledError")
        summary = prepare_run(self.args, self.tasks)
        self.assertEqual(summary["completed"], 3)
        self.assertEqual(summary["remaining"], 1)
        self.assertEqual(summary["tasks"]["one"]["failed"], 1)
        self.assertEqual(summary["tasks"]["two"]["errors"], 1)
        discard_trials(self.args.job_dir, self.args.max_reruns)
        self.assertFalse(cancelled.exists())
        self.assertEqual(len(list(self.root.glob("discarded/*"))), 1)
        self.assertTrue((self.args.job_dir / "one-fail/result.json").exists())

    def test_trials_that_saw_benchmark_sources_are_flagged(self):
        prepare_run(self.args, self.tasks)
        transcripts = {
            "by-name": "see https://github.com/mirror/tasks/one/solution/solve.py\\nnext",
            "by-repo": '{"text":"https://github.com/example/bench/blob/main/README.md'
            ' and https://github.com/example/bench."}',
            "unrelated": "https://docs.example.org/one-two and https://example.org/tasks/oneself"
            " and https://github.com/example/bench-extra/blob/main/README.md",
        }
        for name, text in transcripts.items():
            agent = self.trial(name, "one") / "agent"
            agent.mkdir()
            (agent / "runner.stdout.jsonl").write_text(text)
        with patch.dict(SOURCE_REPOSITORIES, {self.args.dataset: {"github.com/example/bench"}}):
            summary = progress(self.args.job_dir, self.args.dataset, self.tasks, 3, self.args.max_reruns)
        self.assertEqual(summary["tasks"]["one"]["leaked"], 2)
        self.assertEqual(
            summary["leaks"],
            [
                {
                    "trial": "by-name",
                    "task": "one",
                    "urls": ["https://github.com/mirror/tasks/one/solution/solve.py"],
                },
                {
                    "trial": "by-repo",
                    "task": "one",
                    "urls": [
                        "https://github.com/example/bench",
                        "https://github.com/example/bench/blob/main/README.md",
                    ],
                },
            ],
        )

    def test_additional_attempts_preserve_completed_trial_bytes(self):
        prepare_run(self.args, self.tasks)
        saved = self.trial("one-pass", "one") / "result.json"
        before = saved.read_bytes()
        self.args.attempts = 3
        summary = prepare_run(self.args, self.tasks)
        self.assertEqual(summary["remaining"], 5)
        self.assertEqual(saved.read_bytes(), before)
        self.args.attempts = 1
        self.assertEqual(prepare_run(self.args, self.tasks)["remaining"], 1)

    def test_task_selection_extends_and_can_shrink_without_losing_results(self):
        prepare_run(self.args, self.tasks)
        saved = self.trial("one-pass", "one") / "result.json"
        before = saved.read_bytes()
        self.args.task_name = ["one", "two", "three"]
        summary = prepare_run(self.args, self.args.task_name)
        self.assertEqual(summary["remaining"], 5)
        self.args.task_name = ["three"]
        self.assertEqual(prepare_run(self.args, ["three"])["remaining"], 2)
        self.assertEqual(saved.read_bytes(), before)
        manifest = json.loads((self.args.job_dir / "kraai-run.json").read_text())
        self.assertEqual(manifest["tasks"], ["one", "two", "three"])

    def test_changed_configuration_resumes_the_same_job(self):
        prepare_run(self.args, self.tasks)
        saved = self.trial("one-pass", "one") / "result.json"
        self.args.allow_agent_host = ["10.0.0.1"]
        summary = prepare_run(self.args, self.tasks)
        self.assertEqual(summary["completed"], 1)
        manifest = json.loads((self.args.job_dir / "kraai-run.json").read_text())
        self.assertEqual(manifest["identity"]["allow_agent_host"], ["10.0.0.1"])
        self.assertTrue(saved.exists())

    def test_corrupt_results_are_not_silently_rerun(self):
        prepare_run(self.args, self.tasks)
        path = self.trial("one", "one") / "result.json"
        path.write_text("{")
        with self.assertRaisesRegex(ValueError, "refusing to rerun"):
            progress(self.args.job_dir, self.args.dataset, self.tasks, 2, self.args.max_reruns)

    def test_wrong_shaped_results_are_rejected_without_moving_or_changing_them(self):
        from kraai_harbor.plan import attempt_targets

        prepare_run(self.args, self.tasks)
        path = self.trial("one", "one") / "result.json"
        valid = json.loads(path.read_text())
        invalid = [None, [], 1, "result", {}, {"finished_at": "2026-09-20"}]
        phase_fields = {
            "exception_info": [[], "error", False, {"exception_type": []}],
            "agent_execution": [[], "execution", False],
            "verifier_result": [[], "result", False, {"rewards": []}, {"rewards": 0}],
        }
        steps = [[{field: value}] for field, values in phase_fields.items() for value in values]
        for field, values in {
            "task_name": [None, 1, [], "", "tasks/"],
            "finished_at": [False, 1, {}, ""],
            **phase_fields,
            "step_results": [{}, "steps", False, ["step"], *steps],
        }.items():
            invalid.extend({**valid, field: value} for value in values)
        for result in invalid:
            with self.subTest(result=result):
                path.write_text(json.dumps(result))
                before = path.read_bytes()
                for action in (
                    lambda: progress(self.args.job_dir, self.args.dataset, self.tasks, 2, self.args.max_reruns),
                    lambda: attempt_targets(self.args.job_dir, self.tasks, 2, self.args.dataset, self.args.max_reruns),
                    lambda: discard_trials(self.args.job_dir, self.args.max_reruns),
                ):
                    with self.assertRaises(ValueError) as caught:
                        action()
                    self.assertIn(str(path), str(caught.exception))
                    self.assertIn("refusing to rerun", str(caught.exception))
                    self.assertEqual(path.read_bytes(), before)
                self.assertFalse(self.root.joinpath("discarded").exists())

    def test_adapter_initialization_failure_is_archived_without_counting_an_attempt(self):
        prepare_run(self.args, self.tasks)
        trial = self.args.job_dir / "initialization-failed"
        trial.mkdir()
        (trial / "lock.json").write_text("{}")
        (trial / "trial.log").write_text("adapter initialization failed")
        discard_trials(self.args.job_dir, self.args.max_reruns)
        self.assertFalse(trial.exists())
        archived = list(self.root.glob("discarded/*/trial.log"))
        self.assertEqual(len(archived), 1)
        self.assertEqual(archived[0].read_text(), "adapter initialization failed")
        self.assertEqual(progress(self.args.job_dir, self.args.dataset, self.tasks, 2, self.args.max_reruns)["completed"], 0)

    def test_lock_prevents_concurrent_run_and_releases_after_error(self):
        path = self.root / "locks/job.lock"
        with self.assertRaisesRegex(RuntimeError, "interrupted"):
            with run_lock(path):
                with self.assertRaisesRegex(ValueError, "already running"):
                    with run_lock(path):
                        self.fail("second lock acquired")
                raise RuntimeError("interrupted")
        with run_lock(path):
            pass

    def test_task_selection_is_stable_and_extends_by_prefix(self):
        tasks = ["one", "two", "three", "four"]
        first = select_tasks("test@1", tasks, 2)
        self.assertEqual(first, select_tasks("test@1", tasks[::-1], 2))
        self.assertEqual(first, select_tasks("test@1", tasks, 3)[:2])
        for count in [0, 5]:
            with self.assertRaises(ValueError):
                select_tasks("test@1", tasks, count)

    def test_disabled_tasks_are_excluded_and_cannot_be_requested(self):
        available = {"cad-model", "roy-polymorph-cn", "jax-speedrun-gpu"}
        eligible = eligible_tasks(TERMINAL_BENCH, available, [])
        self.assertEqual(eligible, {"cad-model", "roy-polymorph-cn"})
        with self.assertRaisesRegex(ValueError, "temporarily disabled"):
            eligible_tasks(TERMINAL_BENCH, available, ["jax-speedrun-gpu"])

    def test_terminal_bench_tasks_run_cheapest_first_and_must_be_ranked(self):
        path = Path(datasets.__file__).parent / "datasets/terminal-bench-4.1.0-priority.json"
        stats = json.loads(path.read_text())["tasks"]
        tasks = list(stats)
        self.assertEqual(len(tasks), 66)
        self.assertEqual(sum(row["attempts"] for row in stats.values()), 330)
        self.assertEqual(sum(row["passes"] for row in stats.values()), 225)
        for row in stats.values():
            self.assertEqual(row["attempts"], 5)
            self.assertGreater(row["mean_cost_usd"], 0)
            self.assertTrue(0 <= row["passes"] <= row["attempts"])
        eligible = list(eligible_tasks(TERMINAL_BENCH, set(tasks), []))
        first = select_tasks(TERMINAL_BENCH, eligible, 5)
        self.assertEqual(first, [
            "glycan-ms2-elucidation", "roy-polymorph-cn", "mvcc-lsm-compaction",
            "foodstuff-beta-activity", "cad-model",
        ])
        self.assertEqual(first, select_tasks(TERMINAL_BENCH, eligible[::-1], 10)[:5])
        costs = [stats[task]["mean_cost_usd"] for task in order_tasks(TERMINAL_BENCH, tasks)]
        self.assertEqual(costs, sorted(costs))
        with self.assertRaisesRegex(ValueError, "priority.json: unknown-task"):
            order_tasks(TERMINAL_BENCH, tasks + ["unknown-task"])
