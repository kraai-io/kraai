import ctypes
import mmap
import os
import select
import struct
import subprocess
import tempfile
import time
from contextlib import ExitStack, contextmanager
from functools import cache
from pathlib import Path
from typing import NamedTuple

RING_BYTES = 256 * 1024


@cache
def library():
    with tempfile.TemporaryDirectory() as directory:
        dest = Path(directory) / "task_clock.so"
        subprocess.run(["cc", "-fPIC", "-shared", Path(__file__).with_suffix(".c"), "-o", dest], check=True)
        return ctypes.CDLL(str(dest), use_errno=True)


@contextmanager
def counter(fd: int, name: str):
    if fd < 0:
        err = ctypes.get_errno()
        raise OSError(err, f"Cannot measure descendant {name}: {os.strerror(err)}")
    try:
        yield fd
    finally:
        os.close(fd)


class Usage(NamedTuple):
    seconds: float
    instructions: int

    def since(self, before: "Usage") -> "Usage":
        return Usage(self.seconds - before.seconds, self.instructions - before.instructions)


def read_values(fd: int, count: int) -> tuple[int, ...]:
    return struct.unpack(f"={count}Q", os.read(fd, 8 * count))


@contextmanager
def child_usage(pid: int):
    lib = library()
    with (
        counter(lib.child_clock(pid), "task-clock") as clock,
        counter(lib.child_instructions(pid), "instructions") as instructions,
    ):
        scheduled = (0, 0)

        def usage() -> Usage:
            nonlocal scheduled
            nanoseconds, = read_values(clock, 1)
            count, enabled, running = read_values(instructions, 3)
            previous, scheduled = scheduled, (enabled, running)
            if running - previous[1] < (enabled - previous[0]) * 0.99:
                raise RuntimeError("Another profiler is using the instruction counter")
            return Usage(nanoseconds / 1e9, count)

        yield usage


def online_cpus() -> set[int]:
    cpus = set()
    for span in Path("/sys/devices/system/cpu/online").read_text().split(","):
        first, _, last = span.partition("-")
        cpus.update(range(int(first), int(last or first) + 1))
    return cpus


@contextmanager
def child_switches(pid: int):
    lib = library()
    poll = select.poll()
    rings = {}
    cpus = online_cpus()
    with ExitStack() as stack:
        for cpu in cpus:
            event = lib.child_switches(pid, cpu, RING_BYTES // 2)
            fd = stack.enter_context(counter(event, "context switches"))
            rings[fd] = stack.enter_context(mmap.mmap(fd, mmap.PAGESIZE + RING_BYTES))
            poll.register(fd, select.POLLIN)

        def switches_until(deadline: float) -> tuple[int, int]:
            counts = (ctypes.c_uint64 * 2)()

            def drain(fd: int) -> None:
                if lib.read_switches(ctypes.byref(ctypes.c_char.from_buffer(rings[fd])), counts) < 0:
                    raise RuntimeError("Lost or invalid perf context switch records")

            while (remaining := deadline - time.monotonic()) > 0:
                for fd, flags in poll.poll(remaining * 1000):
                    if flags & (select.POLLERR | select.POLLHUP | select.POLLNVAL):
                        raise RuntimeError("Context switch counter disconnected")
                    drain(fd)
            if cpus != online_cpus():
                raise RuntimeError("Online CPUs changed during measurement")
            for fd in rings:
                drain(fd)
            return counts[0], counts[1]

        yield switches_until
