import argparse
import json
import shlex
import sys
import tarfile
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace

from fixtures import Fixture
from kraai_harbor.archive import validate_bundle
from kraai_harbor.datasets import TERMINAL_BENCH
from kraai_harbor.metrics import METRICS_LIMIT, codex_usage, populate_context
from kraai_harbor.proxy import TrialProxy
from kraai_harbor.run import build_command, validate_requested_tasks
from kraai_harbor.spec import RunnerSpec


class SpecTests(Fixture):
    def test_prompt_replacement_preserves_literal_placeholders_and_shell_characters(
        self,
    ):
        spec = RunnerSpec.load(self.spec_path)
        instruction = "Keep {model} and {base_url} literally; $(touch /bad)\n'quoted'"
        argv = spec.arguments(
            instruction, "/workspace", "http://proxy", "provider", "/config"
        )
        self.assertEqual(argv[1], instruction)
        self.assertEqual(shlex.split(shlex.join(argv)), argv)

    def test_programs_must_be_file_names_for_bundled_paths(self):
        self.assertEqual(RunnerSpec.load(self.spec_path).programs, {})
        bundled = "/nix/store/example/bin/helper"
        for programs in (
            ["helper"],
            {"../helper": bundled},
            {"bin/helper": bundled},
            {"helper": "/usr/bin/helper"},
            {"helper": "/nix/store/../helper"},
            {"helper": 1},
        ):
            self.spec_data["programs"] = programs
            self.write_spec()
            with self.subTest(programs=programs), self.assertRaises(ValueError):
                RunnerSpec.load(self.spec_path)

    def test_bundle_digest_is_verified(self):
        self.bundle.write_bytes(b"changed")
        with self.assertRaisesRegex(ValueError, "SHA-256"):
            RunnerSpec.load(self.spec_path)

    def test_bundle_cannot_overwrite_task_files(self):
        with tarfile.open(self.bundle, "w") as bundle:
            bundle.addfile(tarfile.TarInfo("app/solution.py"))
        with self.assertRaisesRegex(ValueError, "Unexpected"):
            validate_bundle(self.bundle)

    def test_bundle_symbolic_links_cannot_escape_the_installation(self):
        with tarfile.open(self.bundle, "w") as bundle:
            item = tarfile.TarInfo("nix/store/example/root")
            item.type = tarfile.SYMTYPE
            item.linkname = "/"
            bundle.addfile(item)
        with self.assertRaisesRegex(ValueError, "symbolic link"):
            validate_bundle(self.bundle)


class MetricsTests(Fixture):
    def test_proxy_usage_is_authoritative_and_harbor_input_includes_cached_tokens(self):
        usage = {
            "total_tokens": 150,
            "input_tokens": 70,
            "cache_read_tokens": 50,
            "output_tokens": 20,
            "reasoning_tokens": 10,
        }
        (self.root / "proxy-metrics.json").write_text(
            json.dumps({"requests": 2, "usage": usage})
        )
        (self.root / "kraai-metrics.json").write_text(
            json.dumps({"schema_version": 1, "usage": dict(usage, input_tokens=700)})
        )
        context = SimpleNamespace(
            n_input_tokens=None,
            n_cache_tokens=None,
            n_output_tokens=None,
            metadata=None,
        )
        populate_context(self.root, context, self.root)
        self.assertEqual(
            (context.n_input_tokens, context.n_cache_tokens, context.n_output_tokens),
            (120, 50, 30),
        )
        self.assertEqual(
            context.metadata["kraai_eval"]["usage"], dict(usage, cache_write_tokens=0)
        )
        self.assertEqual(context.metadata["kraai_eval"]["usage_source"], "proxy")

    def test_harbor_never_reports_a_cost_so_kraai_eval_prices_tokens_itself(self):
        accounting = {
            "model_requests": 1,
            "unrecorded_requests": 0,
            "context": {"samples": 1},
            "requests": [],
        }
        (self.root / "proxy-metrics.json").write_text(
            json.dumps({"requests": 1, "accounting": accounting})
        )
        context = SimpleNamespace(cost_usd=999)
        populate_context(self.root, context, self.root)
        self.assertIsNone(context.cost_usd)
        self.assertNotIn("cost_source", context.metadata["kraai_eval"])

    def test_partial_proxy_usage_stays_available_without_becoming_a_complete_total(self):
        usage = {
            "total_tokens": 150,
            "input_tokens": 70,
            "cache_read_tokens": 40,
            "cache_write_tokens": 10,
            "output_tokens": 20,
            "reasoning_tokens": 10,
        }
        for samples, unrecorded, error in ((1, 0, None), (2, 1, None), (2, 0, "failed")):
            with self.subTest(samples=samples, unrecorded=unrecorded, error=error):
                (self.root / "proxy-metrics.json").write_text(
                    json.dumps(
                        {
                            "requests": 2,
                            "usage": usage,
                            "accounting_error": error,
                            "accounting": {
                                "model_requests": 2,
                                "unrecorded_requests": unrecorded,
                                "context": {"samples": samples},
                            },
                        }
                    )
                )
                (self.root / "kraai-metrics.json").write_text(
                    json.dumps({"usage": usage})
                )
                context = SimpleNamespace(n_input_tokens=999, cost_usd=999)
                populate_context(self.root, context, self.root)
                self.assertIsNone(context.n_input_tokens)
                self.assertIsNone(context.n_cache_tokens)
                self.assertIsNone(context.n_output_tokens)
                self.assertIsNone(context.cost_usd)
                self.assertEqual(context.metadata["kraai_eval"]["usage"], usage)
                self.assertFalse(context.metadata["kraai_eval"]["usage_complete"])
                self.assertEqual(context.metadata["kraai_eval"]["usage_source"], "proxy")

    def test_cache_writes_are_input_tokens_and_missing_proxy_usage_ignores_agent_logs(self):
        usage = {
            "total_tokens": 150,
            "input_tokens": 70,
            "cache_read_tokens": 40,
            "cache_write_tokens": 10,
            "output_tokens": 20,
            "reasoning_tokens": 10,
        }
        for proxy_usage, expected in ((usage, 120), (None, None)):
            with self.subTest(proxy_usage=proxy_usage):
                (self.root / "proxy-metrics.json").write_text(
                    json.dumps({"requests": 1, "usage": proxy_usage})
                )
                (self.root / "kraai-metrics.json").write_text(
                    json.dumps({"usage": usage})
                )
                context = SimpleNamespace()
                populate_context(self.root, context, self.root)
                self.assertEqual(context.n_input_tokens, expected)
                self.assertEqual(context.metadata["kraai_eval"]["usage_source"], "proxy")

    def test_codex_usage_is_normalized_without_counting_intermediate_events(self):
        path = self.root / "runner.stdout.jsonl"
        event = {
            "type": "turn.completed",
            "usage": {
                "input_tokens": 120,
                "cached_input_tokens": 50,
                "output_tokens": 30,
                "reasoning_output_tokens": 10,
            },
        }
        path.write_text(
            json.dumps(dict(event, type="item.completed"))
            + "\n"
            + json.dumps(event)
            + "\n"
        )
        self.assertEqual(
            codex_usage(self.root, "runner.stdout.jsonl"),
            (
                {
                    "total_tokens": 150,
                    "input_tokens": 70,
                    "cache_read_tokens": 50,
                    "output_tokens": 20,
                    "reasoning_tokens": 10,
                },
                True,
            ),
        )

    def test_agent_metrics_symlinks_are_rejected_anywhere_in_the_path(self):
        logs = self.root / "logs"
        logs.mkdir()
        secret = self.root / "secret.json"
        secret.write_text(json.dumps({"usage": {"total_tokens": 1}, "secret": "x"}))
        (logs / "kraai-metrics.json").symlink_to(secret)
        with self.assertRaises(OSError):
            populate_context(logs, SimpleNamespace(), self.root / "controller")
        (logs / "kraai-metrics.json").unlink()
        (logs / "kraai-metrics.json").mkdir()
        with self.assertRaisesRegex(ValueError, "regular file"):
            populate_context(logs, SimpleNamespace(), self.root / "controller")
        linked = self.root / "linked-logs"
        linked.symlink_to(self.root)
        with self.assertRaises(OSError):
            populate_context(linked, SimpleNamespace(), self.root / "controller")
        (self.root / "runner.stdout.jsonl").symlink_to(secret)
        with self.assertRaises(OSError):
            codex_usage(self.root, "runner.stdout.jsonl")
        with self.assertRaisesRegex(ValueError, "Invalid artifact path"):
            codex_usage(self.root, "../secret.json")

    def test_agent_metrics_keep_only_known_fields_and_respect_the_size_limit(self):
        usage = {
            "total_tokens": 3,
            "input_tokens": 2,
            "cache_read_tokens": 0,
            "output_tokens": 1,
            "reasoning_tokens": 0,
        }
        (self.root / "kraai-metrics.json").write_text(
            json.dumps(
                {
                    "schema_version": 1,
                    "turns": "many",
                    "request_costs": {"leak": "x" * 1024},
                    "usage": dict(usage, leaked="secret", cache_write_tokens=-1),
                }
            )
        )
        context = SimpleNamespace()
        populate_context(self.root, context, self.root / "controller")
        self.assertEqual(
            context.metadata["kraai_eval"]["harness"],
            {"schema_version": 1, "usage": usage},
        )
        self.assertEqual(context.n_input_tokens, 2)
        with (self.root / "kraai-metrics.json").open("r+b") as stream:
            stream.truncate(64 * 1024 * 1024 * 1024)
        with self.assertRaisesRegex(ValueError, "byte limit"):
            populate_context(self.root, SimpleNamespace(), self.root / "controller")

    def test_codex_usage_skips_oversized_lines_and_reports_incomplete_usage(self):
        event = {
            "type": "turn.completed",
            "usage": {"input_tokens": 3, "output_tokens": 2},
        }
        path = self.root / "runner.stdout.jsonl"
        with path.open("wb") as stream:
            stream.write(b"x" * (METRICS_LIMIT + 10) + b"\n")
            stream.write(json.dumps(event).encode() + b"\n")
        usage, complete = codex_usage(self.root, "runner.stdout.jsonl")
        self.assertEqual(usage["total_tokens"], 5)
        self.assertFalse(complete)
        context = SimpleNamespace(metadata=None)
        populate_context(self.root, context, self.root / "controller")
        self.assertFalse(context.metadata["kraai_eval"]["usage_complete"])

    def test_missing_usage_remains_unknown(self):
        context = SimpleNamespace(
            n_input_tokens=None,
            n_cache_tokens=None,
            n_output_tokens=None,
            metadata=None,
        )
        populate_context(self.root, context, self.root)
        self.assertIsNone(context.n_input_tokens)
        self.assertIsNone(context.n_output_tokens)
        self.assertIsNone(context.cost_usd)


class DriverTests(Fixture):
    def test_every_requested_task_must_exist_even_when_another_task_matches(self):
        validate_requested_tasks(["real-task"], {"real-task", "other-task"})
        with self.assertRaisesRegex(ValueError, "misspelled-task"):
            validate_requested_tasks(
                ["real-task", "misspelled-task"], {"real-task", "other-task"}
            )

    def arguments(self, **changes):
        args = {
            "spec": self.spec_path,
            "oracle": False,
            "dataset": "terminal-bench@2.0",
            "job_dir": self.root / "job",
            "attempts": 2,
            "concurrency": 1,
            "max_reruns": 0,
            "task_name": ["hello-world"],
            "full_dataset": False,
            "model": None,
            "docker_compose": [],
            "allow_agent_host": [],
        }
        return argparse.Namespace(**(args | changes))

    def test_exact_tasks_attempts_and_concurrency_reach_native_harbor_trials(self):
        command = build_command(self.arguments())
        self.assertIn("kraai_harbor.agent:KraaiAgent", command)
        self.assertEqual(command[command.index("--n-concurrent") + 1], "1")
        self.assertEqual(command[command.index("--max-retries") + 1], "0")
        self.assertEqual(command[command.index("--n-attempts") + 1], "2")
        self.assertEqual(
            command[command.index("--include-task-name") + 1], "hello-world"
        )

    def test_terminal_bench_uses_namespaced_harbor_task_names(self):
        command = build_command(self.arguments(dataset=TERMINAL_BENCH, task_name=["session-window-debug"]))
        self.assertEqual(command[command.index("--include-task-name") + 1], "terminal-bench/session-window-debug")

    def test_ordered_config_reaches_harbor_without_dataset_overrides(self):
        from unittest.mock import AsyncMock, patch
        from typer.testing import CliRunner
        from harbor.cli.main import app
        from harbor.models.trial.config import TaskConfig

        tasks = [TaskConfig(name=f"terminal-bench/{name}", ref="4.0.0")
                 for name in ["shadow-relay", "cad-model"]]
        path = self.root / "plan.json"
        path.write_text(json.dumps({"tasks": [task.model_dump(mode="json") for task in tasks]}))
        args = self.arguments(concurrency=3)
        command = build_command(args, path)
        with patch("harbor.job.Job.create", new=AsyncMock(side_effect=RuntimeError("stop before execution"))) as create, patch("harbor.environments.factory.EnvironmentFactory.run_preflight"):
            CliRunner().invoke(app, command[3:])
        create.assert_awaited_once()
        config = create.call_args.args[0]
        self.assertEqual(config.tasks, tasks)
        self.assertEqual(config.datasets, [])
        self.assertEqual(config.n_attempts, 2)
        self.assertEqual(config.n_concurrent_trials, 3)

    def test_task_globs_and_unpinned_datasets_are_rejected(self):
        for changes in (
            {"task_name": ["*"]},
            {"dataset": "terminal-bench"},
            {"task_name": []},
        ):
            with self.subTest(changes=changes), self.assertRaises(ValueError):
                build_command(self.arguments(**changes))

    def test_oracle_does_not_need_spec_or_proxy(self):
        command = build_command(self.arguments(spec=None, oracle=True))
        self.assertEqual(command[command.index("--agent") + 1], "oracle")
        self.assertNotIn("--agent-kwarg", command)


class ProxyTests(unittest.IsolatedAsyncioTestCase):
    async def test_per_trial_proxy_keeps_credentials_out_of_artifacts_and_flushes_usage(
        self,
    ):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            script = root / "controller.py"
            script.write_text(
                "import json,pathlib,sys\n"
                "state=pathlib.Path(sys.argv[sys.argv.index('--state-dir')+1])\n"
                "state.mkdir(mode=0o700)\n"
                "(state/'ready.json').write_text(json.dumps({'schema_version':2,'base_url':'http://proxy','api_key':'private-proxy-token','environment':{'TOKEN':'private-proxy-token'}}))\n"
                "sys.stdin.read()\n"
                "(state/'metrics.json').write_text(json.dumps({'requests':3}))\n"
                "(state/'request-accounting.json').write_text(json.dumps({'model_requests':3}))\n"
                "(state/'identity.json').write_text(json.dumps({'kind':'codex_subscription'}))\n"
                "(state/'proxy.events.jsonl').write_text('{}\\n')\n"
            )
            logs = root / "logs"
            proxy = TrialProxy((sys.executable, str(script)), logs)
            ready = await proxy.start()
            self.assertEqual(ready["environment"]["TOKEN"], "private-proxy-token")
            await proxy.stop()
            self.assertEqual(
                json.loads((logs / "proxy-metrics.json").read_text())["requests"], 3
            )
            self.assertTrue((logs / "proxy-identity.json").is_file())
            self.assertEqual(
                json.loads((logs / "request-accounting.json").read_text()),
                {"model_requests": 3},
            )
            self.assertFalse(proxy.directory.exists())
            self.assertNotIn(
                "private-proxy-token",
                "".join(path.read_text() for path in logs.iterdir()),
            )


if __name__ == "__main__":
    unittest.main()
