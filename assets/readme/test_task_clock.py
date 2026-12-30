import os
import select
import subprocess
import sys
import time
import unittest

from task_clock import child_clock


class TaskClockTest(unittest.TestCase):
    def test_only_counts_descendants_and_keeps_their_cpu_after_exit(self):
        with child_clock(os.getpid()) as seconds:
            start = time.process_time()
            while time.process_time() - start < 0.005:
                pass
            self.assertEqual(seconds(), 0)
            with subprocess.Popen(
                [sys.executable, "-S", __file__, "child"],
                stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True,
            ) as child:
                try:
                    self.assertTrue(select.select([child.stdout], [], [], 10)[0])
                    reported = float(child.stdout.readline())
                    live = seconds()
                    child.communicate("\n", timeout=5)
                finally:
                    if child.poll() is None:
                        child.kill()
            reaped = seconds()
            self.assertGreaterEqual(live, reported * 0.95)
            self.assertGreaterEqual(reaped, live)
            self.assertLess(reaped, live * 1.5)


if __name__ == "__main__":
    if sys.argv[1:] != ["child"]:
        unittest.main()
    while time.process_time() < 0.055:
        pass
    print(time.process_time(), flush=True)
    input()
    os._exit(0)
