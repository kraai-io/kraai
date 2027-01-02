import os
import subprocess
import sys
from contextlib import contextmanager


def check_running(loop: subprocess.Popen) -> None:
    if loop.poll() is not None:
        raise RuntimeError("The loop that keeps the CPU clock up stopped early")


@contextmanager
def busy_core():
    loop = subprocess.Popen([sys.executable, __file__, str(os.getpid())], start_new_session=True)
    try:
        yield loop
        check_running(loop)
    finally:
        loop.kill()
        loop.wait()


def spin(parent: int) -> None:
    os.sched_setscheduler(0, os.SCHED_IDLE, os.sched_param(0))
    while os.getppid() == parent:
        for _ in range(1_000_000):
            pass


if __name__ == "__main__":
    spin(int(sys.argv[1]))
