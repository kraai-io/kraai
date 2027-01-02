import json
import tempfile
import unittest
from contextlib import nullcontext
from itertools import repeat
from pathlib import Path
from unittest.mock import Mock, call, patch

from progress import Progress
from resources import KEYS, ONE_TERMINAL, main, measure_idle, measure_switches
from task_clock import Usage


class IdleTest(unittest.TestCase):
    def test_task_clock_excludes_startup_and_uses_fixed_minute_deadlines(self):
        usage = Mock(side_effect=[Usage(1, 100), Usage(1.01, 110), Usage(1.04, 140), Usage(1.06, 160)])
        with patch("resources.time") as clock:
            clock.monotonic.side_effect = [6, 35, 35, 96, 155, 215]
            idle = measure_idle(5, usage)

        self.assertEqual(clock.sleep.call_args_list, [call(29), call(60), call(59), call(60)])
        self.assertEqual({"memory_mib", *idle}, set(ONE_TERMINAL))
        self.assertEqual(idle["startup_cpu_s"], 1)
        self.assertEqual(idle["idle_minute_cpu_ms"], [10, 30, 20])
        self.assertEqual(idle["idle_cpu_ms"], 60)
        self.assertEqual(idle["startup_instructions"], 100)
        self.assertEqual(idle["idle_instructions"], 60)
        self.assertEqual(idle["idle_elapsed_s"], 180)
        self.assertEqual(idle["idle_cpu_percent"], 0.033333)

    def test_switches_exclude_startup_and_count_each_idle_minute(self):
        switches = Mock(side_effect=[(100, 40), (1, 0), (2, 1), (3, 1)])
        with patch("resources.time.monotonic", side_effect=[35, 215]):
            idle = measure_switches(5, switches)

        self.assertEqual(switches.call_args_list, [call(35), call(95), call(155), call(215)])
        self.assertEqual(idle["idle_minute_voluntary_switches"], [1, 2, 3])
        self.assertEqual(idle["idle_minute_involuntary_switches"], [0, 1, 1])
        self.assertEqual(idle["idle_voluntary_switches"], 6)
        self.assertEqual(idle["idle_involuntary_switches"], 2)
        self.assertEqual(idle["idle_elapsed_s"], 180)

    def test_missing_startup_switches_fail_the_diagnostic(self):
        with self.assertRaisesRegex(RuntimeError, "No descendant context switches"):
            measure_switches(5, lambda deadline: (0, 0))


class MainTest(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.output = self.root / "resources.json"
        self.measured = []

    def measure(self, programs=None, stop_after=None, check=lambda: None, governors=repeat("powersave")):
        programs = programs or {"old": "old-1", "new": "new-1"}
        self.measured = []
        homes = self.homes = []
        self.usage = Mock(return_value=nullcontext(Mock()))
        governor = Mock(side_effect=governors)

        def record(kind, result):
            def run(tmux, program, *_):
                if len(self.measured) == stop_after:
                    raise KeyboardInterrupt
                self.measured.append((kind, str(program)))
                return result(len(self.measured))
            return run

        def terminal(binary, bwrap, home, env):
            homes.append(home)
            return nullcontext((["tmux"], len(homes)))

        with patch.multiple(
            "resources",
            AGENTS=list(programs), ROOT=self.root, OUTPUT=self.output,
            pinned=Path,
            cpu_governor=governor,
            installations=lambda: ({agent: Path(program) for agent, program in programs.items()}, {}, {}),
            environment=Mock(return_value={}),
            terminal=terminal, launch=Mock(), show_prompt=Mock(),
            server_pid=lambda root, binary: root,
            child_usage=self.usage,
            child_switches=Mock(return_value=nullcontext(Mock())),
            time=Mock(),
            measure_one=record("one", lambda n: dict.fromkeys(ONE_TERMINAL, n)),
            measure_many=record("many", lambda n: {"key_p50_ms": n}),
            measure_switches=lambda start, until: {"home": str(homes[-1])},
        ), patch.multiple("progress", ROOT=self.root, cpu_governor=governor), patch("builtins.print"):
            main(check)
        return json.loads(self.output.read_text())

    def test_measures_every_agent_in_turn_and_the_diagnostic_in_a_separate_home(self):
        data = self.measure()
        self.assertEqual(self.measured, 3 * [("one", "old-1"), ("many", "old-1"), ("one", "new-1"), ("many", "new-1")])
        self.assertEqual([len(runs) for runs in data["runs"].values()], [3, 3])
        self.assertEqual(data["switch_diagnostic"]["results"].keys(), {"old", "new"})
        measured, diagnosed = set(self.homes[:-4]), set(self.homes[-4:])
        self.assertEqual((len(measured), len(diagnosed)), (2, 2))
        self.assertTrue(measured.isdisjoint(diagnosed))
        self.assertEqual(self.usage.call_count, len(self.measured))
        self.assertEqual(list((self.root / "target" / "readme").iterdir()), [])

    def test_a_cancelled_measurement_keeps_its_complete_rounds(self):
        with self.assertRaises(KeyboardInterrupt):
            self.measure(stop_after=6)
        data = self.measure()
        self.assertEqual(len(self.measured), 8)
        self.assertEqual([run["key_p50_ms"] for run in data["runs"]["old"]], [2, 2, 6])

    def test_a_round_that_fails_its_check_is_measured_again(self):
        with self.assertRaisesRegex(RuntimeError, "loop"):
            self.measure(check=Mock(side_effect=[None, RuntimeError("loop")]))
        self.assertFalse(self.output.exists())
        self.measure()
        self.assertEqual(len(self.measured), 8)

    def test_a_cancelled_measurement_starts_over_when_a_program_changes(self):
        with self.assertRaises(KeyboardInterrupt):
            self.measure(stop_after=6)
        self.measure({"old": "old-1", "new": "new-2"})
        self.assertEqual(len(self.measured), 12)

    def test_an_unchanged_agent_keeps_its_one_terminal_results_but_not_its_latency(self):
        before = self.measure()
        after = self.measure({"old": "old-1", "new": "new-2"})
        self.assertEqual([kind for kind, program in self.measured if program == "old-1"], ["many"] * 3)
        self.assertEqual([kind for kind, program in self.measured if program == "new-2"], ["one", "many"] * 3)
        for old, new in zip(before["runs"]["old"], after["runs"]["old"]):
            self.assertEqual([old[field] for field in ONE_TERMINAL], [new[field] for field in ONE_TERMINAL])
            self.assertNotEqual(old["key_p50_ms"], new["key_p50_ms"])
        switches = [data["switch_diagnostic"]["results"] for data in (before, after)]
        self.assertEqual(switches[0]["old"], switches[1]["old"])
        self.assertNotEqual(switches[0]["new"], switches[1]["new"])

    def test_results_from_another_cpu_governor_are_measured_again(self):
        for governor in ("powersave", "performance"):
            data = self.measure(governors=repeat(governor))
            self.assertEqual(len(self.measured), 12)
            self.assertEqual(data["cpu_governor"], governor)

    def test_a_round_during_which_the_governor_changes_is_measured_again(self):
        with self.assertRaisesRegex(RuntimeError, "governor changed from powersave"):
            self.measure(governors=["powersave", "powersave", "performance"])
        self.assertFalse(self.output.exists())
        data = self.measure()
        self.assertEqual(len(self.measured), 8)
        self.assertEqual(data["cpu_governor"], "powersave")

    def test_results_without_measurement_keys_are_measured_again(self):
        self.output.write_text(json.dumps({"keys": len(KEYS), "runs": {}}))
        data = self.measure()
        self.assertEqual(len(self.measured), 12)
        self.assertEqual(data["keys"], len(KEYS))

    def test_progress_from_another_setup_is_ignored(self):
        with patch.multiple("progress", ROOT=self.root, cpu_governor=lambda: "powersave"):
            Progress("round", {"a": "1"}, "powersave", Mock()).add({"a": 1})
            self.assertEqual(Progress("round", {"a": "1"}, "powersave", Mock()).done, [{"a": 1}])
            self.assertEqual(Progress("round", {"a": "2"}, "powersave", Mock()).done, [])


if __name__ == "__main__":
    unittest.main()
