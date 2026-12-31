import select
import subprocess
from contextlib import contextmanager


@contextmanager
def control_session(tmux: list[str]):
    control = subprocess.Popen(
        [*tmux, "-C", "attach-session", "-f", "ignore-size,no-output", "-t", "ui0"],
        stdin=subprocess.PIPE, stdout=subprocess.PIPE,
    )

    def command(line: str | None = None) -> bytes:
        if line is not None:
            control.stdin.write((line + "\n").encode())
            control.stdin.flush()
        reply = bytearray()
        while b"\n%end " not in reply:
            if not select.select([control.stdout], [], [], 5)[0]:
                raise RuntimeError(f"tmux timed out: {line}")
            chunk = control.stdout.read1(65536)
            if not chunk or b"%error " in chunk:
                raise RuntimeError(f"tmux command failed: {line}: {chunk!r}")
            reply.extend(chunk)
        return bytes(reply)

    try:
        command()
        yield command
    finally:
        control.stdin.close()
        control.wait(timeout=5)
