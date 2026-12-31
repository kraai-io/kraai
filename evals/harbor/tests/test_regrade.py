import json
import sys
from contextlib import nullcontext
from unittest.mock import AsyncMock, patch

from fixtures import Fixture
from kraai_harbor import regrade, run
from kraai_harbor.regrade import save_grading
from kraai_harbor.state import progress, ungraded_trials, write_json


class RegradeTests(Fixture):
    def setUp(self):
        super().setUp()
        self.job = self.root / "job"

    def trial(self, name, completed=True, error=None, reward=None):
        trial = self.job / name
        (trial / "kraai-controller").mkdir(parents=True)
        (trial / "verifier").mkdir()
        (trial / "verifier/partial").write_text("cut off")
        write_json(trial / "kraai-controller/runner-metrics.json", {"completed": completed})
        write_json(
            trial / "result.json",
            {
                "task_name": "one",
                "trial_name": name,
                "finished_at": "2026-12-01T00:00:00Z",
                "agent_execution": {"started_at": "2026-12-01T00:00:00Z"},
                "agent_result": {"n_input_tokens": 5},
                "exception_info": {"exception_type": error} if error else None,
                "verifier_result": None if reward is None else {"rewards": {"reward": reward}},
            },
        )
        return trial

    def grading(self, name="graded", **fields):
        graded = self.root / name
        (graded / "verifier").mkdir(parents=True)
        (graded / "verifier/report").write_text("complete")
        write_json(
            graded / "result.json",
            {
                "finished_at": "2026-12-02T00:00:00Z",
                "verifier": {"started_at": "2026-12-02T00:00:00Z"},
                "verifier_result": None,
                "exception_info": None,
                **fields,
            },
        )
        return graded

    def test_only_attempts_whose_agent_completed_can_be_graded_again(self):
        self.trial("silent")
        self.trial("cancelled", error="CancelledError")
        self.trial("agent-cut-off", completed=False)
        self.trial("agent-cancelled", completed=False, error="CancelledError")
        self.trial("agent-failed", completed=False, error="NonZeroAgentExitCodeError")
        self.trial("graded", reward=0)
        self.assertEqual(
            [trial.name for trial in ungraded_trials(self.job)], ["cancelled", "silent"]
        )
        count = progress(self.job, "test@1", ["one"], 6, 0)["tasks"]["one"]
        self.assertEqual((count["failed"], count["errors"], count["remaining"]), (1, 1, 4))

    def test_new_grading_replaces_only_the_grading_of_the_saved_attempt(self):
        trial = self.trial("cancelled", error="CancelledError")
        (trial / "exception.txt").write_text("cancelled")
        self.assertTrue(
            save_grading(trial, self.grading(verifier_result={"rewards": {"reward": 1}}))
        )
        result = json.loads((trial / "result.json").read_text())
        self.assertEqual(result["agent_result"], {"n_input_tokens": 5})
        self.assertEqual(result["trial_name"], "cancelled")
        self.assertEqual([path.name for path in (trial / "verifier").iterdir()], ["report"])
        self.assertFalse((trial / "exception.txt").exists())
        self.assertEqual(progress(self.job, "test@1", ["one"], 1, 0)["tasks"]["one"]["passed"], 1)

    def test_grading_that_never_started_or_was_cut_off_leaves_the_attempt_unchanged(self):
        trial = self.trial("silent")
        before = (trial / "result.json").read_bytes()
        for name, fields in {
            "not-started": {"verifier": None, "exception_info": {"exception_type": "RegradeError"}},
            "cancelled": {"exception_info": {"exception_type": "CancelledError"}},
            "cut-off": {},
        }.items():
            with self.subTest(name):
                self.assertFalse(save_grading(trial, self.grading(name, **fields)))
                self.assertEqual((trial / "result.json").read_bytes(), before)
                self.assertTrue((trial / "verifier/partial").exists())

    def run_main(self, harbor, commands=1):
        arguments = [
            "run", "--oracle", "--dataset", "test@1", "--job-dir", str(self.job),
            "--lock-file", str(self.root / "lock"), "--task-name", "one",
        ]
        write_json(self.job / "kraai-run.json", {"tasks": ["one"], "attempts": 1})
        write_json(self.job / "config.json", {})
        with (
            patch.object(sys, "argv", arguments),
            patch.object(run, "preflight_tasks", AsyncMock(return_value=["one"])),
            patch.object(run, "reconcile_job", AsyncMock()),
            patch.object(run, "run_harbor", side_effect=harbor) as calls,
            self.assertRaises(SystemExit) as exit,
        ):
            run.main()
        self.assertIn("kraai_harbor.regrade", calls.call_args_list[0].args[0])
        self.assertEqual(calls.call_count, commands)
        return exit.exception.code

    def test_resuming_grades_a_finished_attempt_without_running_the_agent_again(self):
        trial = self.trial("silent")

        def harbor(command, _lock):
            if "kraai_harbor.regrade" in command:
                save_grading(trial, self.grading(verifier_result={"rewards": {"reward": 1}}))
            else:
                self.assertEqual(ungraded_trials(self.job), [])
                self.assertIn("resume", command)
            return 0, False

        self.assertEqual(self.run_main(harbor, commands=2), 0)
        summary = json.loads((self.root / "summary.json").read_text())
        self.assertEqual((summary["completed"], summary["remaining"]), (1, 0))

    def test_regrading_deletes_only_its_own_temporary_directory(self):
        self.job = self.root / "regrading"
        trial = self.trial("silent")
        arguments = ["regrade", "--job-dir", str(self.job), "--concurrency", "1"]
        with (
            patch.object(sys, "argv", arguments),
            patch.object(regrade, "patch_harbor", nullcontext),
            patch.object(regrade, "regrade", AsyncMock()) as grade,
        ):
            regrade.main()
        self.assertEqual(grade.call_args.args[0], [trial])
        self.assertEqual([path.name for path in self.root.glob("regrading*")], ["regrading"])

    def test_an_attempt_is_kept_when_grading_it_again_fails_or_is_stopped(self):
        trial = self.trial("silent")
        for outcome in [(1, False), (0, True)]:
            with self.subTest(outcome):
                self.assertEqual(self.run_main(lambda *_: outcome), outcome[0])
                self.assertTrue(trial.exists())
                self.assertFalse((self.root / "discarded").exists())
