import ctypes
import os
import subprocess
import sys
import tempfile
from contextlib import contextmanager
from functools import cache
from pathlib import Path


@cache
def library():
    with tempfile.TemporaryDirectory() as directory:
        dest = Path(directory) / "task_clock.so"
        subprocess.run(["cc", "-fPIC", "-shared", Path(__file__).with_suffix(".c"), "-o", dest], check=True)
        return ctypes.CDLL(str(dest), use_errno=True)


@contextmanager
def child_clock(pid: int):
    fd = library().child_clock(pid)
    if fd < 0:
        err = ctypes.get_errno()
        raise OSError(err, f"Cannot measure descendant task-clock: {os.strerror(err)}")
    try:
        def seconds() -> float:
            value = os.read(fd, 8)
            if len(value) != 8:
                raise RuntimeError("Incomplete task-clock read")
            return int.from_bytes(value, sys.byteorder) / 1e9

        yield seconds
    finally:
        os.close(fd)
