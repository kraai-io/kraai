import os
import signal
import subprocess
import sys
import time
import unittest
from pathlib import Path

from busy_core import busy_core


def running(pid: int) -> bool:
    try:
        return Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()[0] != "Z"
    except (FileNotFoundError, ProcessLookupError):
        return False


def wait_until(condition) -> bool:
    deadline = time.monotonic() + 10
    while not condition():
        if time.monotonic() > deadline:
            return False
        time.sleep(0.01)
    return True


class BusyCoreTest(unittest.TestCase):
    def test_the_loop_only_takes_idle_time_and_ends_with_the_measurement(self):
        with busy_core() as pid:
            self.assertTrue(wait_until(lambda: os.sched_getscheduler(pid) == os.SCHED_IDLE))
        self.assertFalse(running(pid))

    def test_a_loop_that_stops_early_fails_the_measurement(self):
        with self.assertRaisesRegex(RuntimeError, "stopped early"):
            with busy_core() as pid:
                os.kill(pid, signal.SIGKILL)
                self.assertTrue(wait_until(lambda: not running(pid)))

    def test_the_loop_ends_when_the_measuring_script_is_killed(self):
        script = "import time\nfrom busy_core import busy_core\nwith busy_core() as pid:\n print(pid, flush=True)\n time.sleep(60)"
        with subprocess.Popen(
            [sys.executable, "-c", script], cwd=Path(__file__).parent, stdout=subprocess.PIPE, text=True
        ) as parent:
            pid = int(parent.stdout.readline())
            self.assertTrue(wait_until(lambda: os.sched_getscheduler(pid) == os.SCHED_IDLE))
            parent.kill()
        self.assertTrue(wait_until(lambda: not running(pid)))


if __name__ == "__main__":
    unittest.main()
