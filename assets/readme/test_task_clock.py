import os
import resource
import select
import subprocess
import sys
import time
import unittest
from unittest.mock import Mock, patch

from task_clock import child_switches, child_usage


class TaskClockTest(unittest.TestCase):
    def test_only_counts_descendants_and_keeps_their_cpu_after_exit(self):
        with child_usage(os.getpid()) as usage:
            start = time.process_time()
            while time.process_time() - start < 0.005:
                pass
            self.assertEqual(usage(), (0, 0))
            with subprocess.Popen(
                [sys.executable, "-S", __file__, "child"],
                stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True,
            ) as child:
                try:
                    self.assertTrue(select.select([child.stdout], [], [], 10)[0])
                    reported = float(child.stdout.readline())
                    live = usage()
                    child.communicate("\n", timeout=5)
                finally:
                    if child.poll() is None:
                        child.kill()
            reaped = usage()
            self.assertGreaterEqual(live.seconds, reported * 0.95)
            self.assertGreater(live.instructions, 0)
            for before, after in zip(live, reaped):
                self.assertGreaterEqual(after, before)
                self.assertLess(after, before * 1.5)

    def test_rejects_a_short_interval_that_missed_instructions(self):
        lib = Mock(child_clock=lambda pid: os.dup(0), child_instructions=lambda pid: os.dup(0))
        reads = [(1,), (10, 1000, 1000), (2,), (20, 1100, 1100), (3,), (30, 1105, 1100)]
        with patch.multiple("task_clock", library=lambda: lib, read_values=Mock(side_effect=reads)):
            with child_usage(0) as usage:
                usage()
                usage()
                with self.assertRaisesRegex(RuntimeError, "Another profiler"):
                    usage()

    def test_keeps_detached_grandchild_switches_after_exit_and_excludes_root(self):
        with child_switches(os.getpid()) as switches_until:
            self.assertEqual(switches_until(time.monotonic() + 0.01), (0, 0))
            with subprocess.Popen(
                [sys.executable, "-S", __file__, "detach"],
                stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True,
            ) as child:
                self.assertEqual(child.wait(timeout=5), 0)
                switches_until(time.monotonic())
                output, _ = child.communicate("\n", timeout=5)
            voluntary, _ = switches_until(time.monotonic())
            self.assertGreater(int(output), 0)
            self.assertGreaterEqual(voluntary, int(output))


if __name__ == "__main__":
    if sys.argv[1:] == ["detach"]:
        if os.fork():
            os._exit(0)
        os.setsid()
        input()
        before = resource.getrusage(resource.RUSAGE_SELF).ru_nvcsw
        for _ in range(10):
            time.sleep(0.005)
        print(resource.getrusage(resource.RUSAGE_SELF).ru_nvcsw - before, flush=True)
        os._exit(0)
    if sys.argv[1:] != ["child"]:
        unittest.main()
    while time.process_time() < 0.055:
        pass
    print(time.process_time(), flush=True)
    input()
    os._exit(0)
