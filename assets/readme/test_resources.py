import json
import unittest
from contextlib import nullcontext
from itertools import count
from pathlib import Path
from unittest.mock import Mock, call, patch

from resources import main, measure_idle, measure_switches


class IdleTest(unittest.TestCase):
    def test_task_clock_excludes_startup_and_uses_fixed_minute_deadlines(self):
        seconds = Mock(side_effect=[1, 1.01, 1.04, 1.06])
        with patch("resources.time") as clock:
            clock.monotonic.side_effect = [6, 35, 35, 96, 155, 215]
            idle = measure_idle(5, seconds)

        self.assertEqual(clock.sleep.call_args_list, [call(29), call(60), call(59), call(60)])
        self.assertEqual(idle["startup_cpu_s"], 1)
        self.assertEqual(idle["idle_minute_cpu_ms"], [10, 30, 20])
        self.assertEqual(idle["idle_cpu_ms"], 60)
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

    def test_diagnostic_uses_a_separately_warmed_home_and_no_task_clock(self):
        homes = []

        def terminal(binary, bwrap, home, env):
            homes.append(home)
            return nullcontext((["tmux"], len(homes)))

        cpu = Mock(return_value=nullcontext(Mock(side_effect=count(1))))
        switches = Mock(return_value=nullcontext(Mock(return_value=(1, 0))))
        output = Mock()
        clock = Mock()
        clock.monotonic.side_effect = count()
        with patch.multiple(
            "resources",
            AGENTS=["test"],
            OUTPUT=output,
            pinned=Path,
            installations=lambda: ({"test": Path("test")}, {}, {}),
            environment=Mock(return_value={}),
            terminal=terminal,
            server_pid=lambda root, binary: root,
            child_clock=cpu,
            child_switches=switches,
            time=clock,
            run=Mock(return_value="prompt"),
            memory_mib=Mock(return_value=1),
            typing=Mock(return_value={"typing_cpu_s": 1}),
        ), patch("builtins.print"):
            main()

        self.assertEqual(homes[:4], [homes[0]] * 4)
        self.assertEqual(homes[4:], [homes[4]] * 2)
        self.assertNotEqual(homes[0], homes[4])
        self.assertEqual(cpu.call_args_list, [call(2), call(3), call(4)])
        switches.assert_called_once_with(6)
        data = json.loads(output.write_text.call_args.args[0])
        self.assertEqual(len(data["runs"]["test"]), 3)
        for trial in data["runs"]["test"]:
            self.assertIn("idle_cpu_ms", trial)
            self.assertFalse(any("switches" in key for key in trial))
        diagnostic = data["switch_diagnostic"]
        self.assertEqual(diagnostic["startup_seconds"], 30)
        self.assertEqual(diagnostic["idle_seconds"], 180)
        result = diagnostic["results"]["test"]
        self.assertEqual(result["idle_minute_voluntary_switches"], [1, 1, 1])
        self.assertFalse(any("cpu" in key for key in result))


if __name__ == "__main__":
    unittest.main()
