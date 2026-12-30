"""Measures the memory and CPU use of each agent's terminal UI and writes the
runs to docs/resources.json, which `python3 assets/readme/charts.py` turns into the
README chart. Linux only. Run it with `just resources`, which uses the flake's `eval`
dev shell. Kraai is built from the checkout, and the other agents and tools are the
ones that shell pins.

Each agent runs in bubblewrap with a fresh home directory, dummy API keys, and
just enough config to reach its prompt. One unmeasured launch per agent comes
first, so first-run setup doesn't count. The last lines of each agent's screen
are printed after each run, to confirm it reached its prompt.
"""

import errno
import json
import os
import pwd
import select
import shutil
import subprocess
import tempfile
import time
from contextlib import contextmanager
from dataclasses import dataclass
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
OUTPUT = ROOT / "docs" / "resources.json"
HOME = Path(pwd.getpwuid(os.getuid()).pw_dir)
PACKAGES = {"codex": "codex", "claude": "claude-code", "pi": "pi-coding-agent", "opencode": "opencode"}
AGENTS = ["kraai", *PACKAGES]
HIDDEN = ["/etc/claude-code", "/etc/codex", "/etc/opencode", "/run/user"]
RUNS = 3
STARTUP_SECONDS = 30
IDLE_MINUTES = 3
COLUMNS = 200
ROWS = 50
PANES = 8
LAUNCH_INTERVAL = 1
KEYS = "abcdefghijklmnopqrstuvwxyz0123" * 2
KEY_INTERVAL = 0.05
SOCKET = ".resources.sock"
TICK = os.sysconf("SC_CLK_TCK")
OPENAI_KEY = "dummy-openai-key"
ANTHROPIC_KEY = "dummy-anthropic-key"


def run(*args: str, **kwargs) -> str:
    return subprocess.run(args, check=True, capture_output=True, text=True, **kwargs).stdout.strip()


def pinned(program: str) -> Path:
    found = shutil.which(program)
    if found is None or not found.startswith("/nix/store/"):
        raise SystemExit(f"{program} is {found or 'missing'}, not from the eval dev shell. Run `just resources`.")
    return Path(found)


def store_version(program: Path, package: str) -> str:
    name = program.parents[1].name.split("-", 1)[1]
    if not name.startswith(f"{package}-"):
        raise SystemExit(f"{program} is not from the {package} package")
    return name.removeprefix(f"{package}-")


def kraai_version() -> str:
    metadata = json.loads(run("nix", "flake", "metadata", str(ROOT), "--json"))
    if "revision" in metadata:
        return metadata["revision"][:8]
    return metadata["dirtyRevision"][:8] + "-dirty"


GIT_DIR = Path(run("git", "rev-parse", "--path-format=absolute", "--git-common-dir", cwd=ROOT))


def read_stat(pid: int) -> tuple[int, int] | None:
    try:
        raw = Path(f"/proc/{pid}/stat").read_text()
    except OSError:
        return None
    fields = raw[raw.rindex(")") + 2 :].split()
    return int(fields[1]), int(fields[13]) + int(fields[14])


def pss_mib(pid: int) -> float:
    try:
        for line in Path(f"/proc/{pid}/smaps_rollup").read_text().splitlines():
            if line.startswith("Pss:"):
                return int(line.split()[1]) / 1024
    except (FileNotFoundError, ProcessLookupError):
        return 0.0
    raise RuntimeError(f"Cannot measure proportional memory for process {pid}")


def process_cpu_ns(pid: int) -> int:
    # Linux MAKE_PROCESS_CPUCLOCK(pid, CPUCLOCK_SCHED) includes exited threads.
    return time.clock_gettime_ns((~pid << 3) | 2)


@dataclass
class Snapshot:
    processes: dict[int, int]
    reaped_ticks: int

    @property
    def cpu_s(self) -> float:
        return sum(self.processes.values()) / 1e9 + self.reaped_ticks / TICK


def snapshot(root: int, excluded: set[str]) -> Snapshot:
    stats = {}
    children: dict[int, list[int]] = {}
    for entry in Path("/proc").iterdir():
        if entry.name.isdigit() and (stat := read_stat(int(entry.name))):
            pid = int(entry.name)
            stats[pid] = stat
            children.setdefault(stat[0], []).append(pid)
    result = Snapshot({}, 0)
    pending = [root]
    while pending:
        pid = pending.pop()
        pending.extend(children.get(pid, []))
        _, reaped_ticks = stats[pid]
        result.reaped_ticks += reaped_ticks
        try:
            if os.readlink(f"/proc/{pid}/exe") not in excluded:
                result.processes[pid] = process_cpu_ns(pid)
        except (FileNotFoundError, ProcessLookupError):
            continue
        except OSError as error:
            if error.errno != errno.EINVAL or Path(f"/proc/{pid}/exe").exists():
                raise
    if not result.processes:
        raise RuntimeError("No agent processes left")
    return result


def sandbox(bwrap: Path, home: Path, program: Path) -> list[str]:
    mounts = ["--ro-bind", "/", "/", "--dev-bind", "/dev", "/dev", "--proc", "/proc", "--tmpfs", "/tmp"]
    mounts += ["--bind", str(home), str(HOME), "--ro-bind", str(ROOT), str(ROOT), "--ro-bind", str(GIT_DIR), str(GIT_DIR)]
    for path in HIDDEN:
        if Path(path).exists():
            mounts += ["--tmpfs", path]
    return [str(bwrap), *mounts, "--unshare-pid", "--unshare-net", "--die-with-parent", "--", str(program)]


def environment(program: Path, tools: dict[str, Path]) -> dict[str, str]:
    return {
        "PATH": ":".join(str(path) for path in [program.parent, *tools.values()]),
        "SHELL": str(tools["bash"] / "bash"),
        "HOME": str(HOME),
        "USER": os.environ["USER"],
        "LANG": "C.UTF-8",
        "GIT_CONFIG_NOSYSTEM": "1",
        "OPENAI_API_KEY": OPENAI_KEY,
        "ANTHROPIC_API_KEY": ANTHROPIC_KEY,
    }


def seed(agent: str, home: Path, command: list[str], env: dict[str, str]) -> None:
    if agent == "kraai":
        (home / ".kraai").mkdir()
        (home / ".kraai" / "providers.toml").write_text(
            '[[provider]]\nid = "openai"\ntype = "openai-responses"\n\n[[model]]\nid = "gpt-5"\nprovider_id = "openai"\n'
        )
    elif agent == "codex":
        (home / ".codex").mkdir()
        (home / ".codex" / "config.toml").write_text(f'[projects."{GIT_DIR.parent}"]\ntrust_level = "trusted"\n')
        run(*command, "login", "--with-api-key", env=env, input=OPENAI_KEY)
    elif agent == "claude":
        settings = {
            "hasCompletedOnboarding": True,
            "theme": "dark",
            "customApiKeyResponses": {"approved": [ANTHROPIC_KEY[-20:]], "rejected": []},
            "projects": {str(ROOT): {"hasTrustDialogAccepted": True}},
        }
        (home / ".claude.json").write_text(json.dumps(settings))


@contextmanager
def terminal(binary: Path, bwrap: Path, home: Path, env: dict[str, str]):
    socket = home / SOCKET
    socket.unlink(missing_ok=True)
    tmux = [str(binary), "-S", str(socket)]
    server = subprocess.Popen(
        [*sandbox(bwrap, home, binary), "-S", str(HOME / SOCKET), "-f", "/dev/null", "-D"], env=env
    )
    try:
        deadline = time.monotonic() + 10
        while not socket.exists():
            if server.poll() is not None or time.monotonic() > deadline:
                raise RuntimeError("tmux failed to start")
            time.sleep(0.01)
        run(*tmux, "set", "-g", "focus-events", "on", ";", "set", "-g", "extended-keys", "on")
        yield tmux, server.pid
    finally:
        subprocess.run([*tmux, "kill-server"], capture_output=True)
        try:
            server.wait(timeout=15)
        finally:
            if server.poll() is None:
                server.kill()
                server.wait()


def launch(tmux: list[str], program: Path, index: int = 0) -> None:
    run(
        *tmux, "new-session", "-d", "-s", f"ui{index}", "-x", str(COLUMNS), "-y", str(ROWS), "-c", str(ROOT),
        f"exec {program}",
    )


def typing(tmux: list[str], root: int, excluded: set[str]) -> dict:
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

    def type_and_wait(index: int, keys: str, expected: str) -> float:
        start = time.monotonic()
        command(f"send-keys -t ui{index} -l {keys}")
        while True:
            screen = command(f"capture-pane -p -t ui{index}")
            elapsed = time.monotonic() - start
            if expected.encode() in screen:
                return elapsed * 1000
            if elapsed > 5:
                raise RuntimeError(f"Input not visible in terminal {index}: {screen.decode(errors='replace')}")
            time.sleep(0.001)

    try:
        command()
        draft = "kjqvx"
        for index in range(PANES):
            type_and_wait(index, draft, draft)
        time.sleep(1)
        before = snapshot(root, excluded).cpu_s
        samples = []
        for key in KEYS:
            time.sleep(KEY_INTERVAL)
            draft += key
            samples.append(type_and_wait(0, key, draft))
        after = snapshot(root, excluded).cpu_s
        return {
            "typing_cpu_s": round(after - before, 6),
            "key_p50_ms": round(sorted(samples)[(len(samples) - 1) // 2], 2),
            "key_p95_ms": round(sorted(samples)[(95 * len(samples) + 99) // 100 - 1], 2),
        }
    finally:
        control.stdin.close()
        control.wait(timeout=5)


def measure(tmux: list[str], program: Path, root: int, excluded: set[str]) -> dict:
    start = time.monotonic()
    launch(tmux, program)
    time.sleep(max(0.0, start + STARTUP_SECONDS - time.monotonic()))
    startup = snapshot(root, excluded)
    idle_start = time.monotonic()
    idle = startup
    minutes = []
    for minute in range(1, IDLE_MINUTES + 1):
        time.sleep(max(0.0, idle_start + minute * 60 - time.monotonic()))
        previous = idle
        idle = snapshot(root, excluded)
        minutes.append(round(1000 * (idle.cpu_s - previous.cpu_s), 3))
    elapsed = time.monotonic() - idle_start
    idle_cpu = idle.cpu_s - startup.cpu_s
    memory = sum(pss_mib(pid) for pid in idle.processes)
    print("\n".join(run(*tmux, "capture-pane", "-p").splitlines()[-5:]), flush=True)
    for index in range(1, PANES):
        time.sleep(LAUNCH_INTERVAL)
        launch(tmux, program, index)
    time.sleep(STARTUP_SECONDS)
    group = snapshot(root, excluded)
    total = sum(pss_mib(pid) for pid in group.processes)
    edits = typing(tmux, root, excluded)
    if min(memory, total) <= 0 or idle_cpu < 0 or edits["typing_cpu_s"] < 0:
        raise RuntimeError("Invalid process measurements")
    return {
        "memory_mib": round(memory, 1),
        "startup_cpu_s": round(startup.cpu_s, 6),
        "idle_cpu_percent": round(100 * idle_cpu / elapsed, 6),
        "idle_cpu_ms": round(idle_cpu * 1000, 3),
        "idle_minute_cpu_ms": minutes,
        "idle_elapsed_s": round(elapsed, 6),
        "idle_reaped_ticks": idle.reaped_ticks - startup.reaped_ticks,
        "total_memory_mib": round(total, 1),
        **edits,
    }


def main() -> None:
    binary = pinned("tmux")
    bwrap = pinned("bwrap")
    tools = {"bash": pinned("bash").parent, "coreutils": pinned("ls").parent, "git": pinned("git").parent}
    programs = {agent: pinned(agent) for agent in PACKAGES}
    versions = {"kraai": kraai_version()}
    versions |= {agent: store_version(programs[agent], package) for agent, package in PACKAGES.items()}
    kraai = run("nix", "build", f"{ROOT}#kraai^out", "--no-link", "--print-out-paths")
    programs["kraai"] = Path(kraai) / "bin" / "kraai"
    runs: dict[str, list[dict]] = {agent: [] for agent in AGENTS}
    excluded = {str(bwrap.resolve()), str(binary.resolve())}
    with tempfile.TemporaryDirectory() as homes:
        for agent in AGENTS:
            home = Path(homes) / agent
            home.mkdir()
            env = environment(programs[agent], tools)
            seed(agent, home, sandbox(bwrap, home, programs[agent]), env)
            print(f"--- {agent}, warm-up", flush=True)
            with terminal(binary, bwrap, home, env) as (tmux, _):
                launch(tmux, programs[agent])
                time.sleep(STARTUP_SECONDS)
        for index in range(RUNS):
            for agent in AGENTS:
                print(f"--- {agent}, run {index + 1} of {RUNS}", flush=True)
                env = environment(programs[agent], tools)
                with terminal(binary, bwrap, Path(homes) / agent, env) as (tmux, root):
                    result = measure(tmux, programs[agent], root, excluded)
                print(result, flush=True)
                runs[agent].append(result)
    OUTPUT.write_text(
        json.dumps(
            {
                "terminal": f"{COLUMNS}x{ROWS}",
                "terminals": PANES,
                "launch_interval_seconds": LAUNCH_INTERVAL,
                "network": "loopback only",
                "keys": len(KEYS),
                "key_interval_seconds": KEY_INTERVAL,
                "startup_seconds": STARTUP_SECONDS,
                "idle_seconds": IDLE_MINUTES * 60,
                "process_cpu_clock": "Linux CPUCLOCK_SCHED",
                "reaped_tick_seconds": 1 / TICK,
                "versions": versions,
                "runs": runs,
            },
            indent=2,
        )
        + "\n",
        encoding="utf-8",
    )
    print(OUTPUT.relative_to(ROOT))


if __name__ == "__main__":
    main()
