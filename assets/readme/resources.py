"""Measures the memory and CPU use of each agent's terminal UI and writes the
runs to docs/resources.json, which `python3 assets/readme/charts.py` turns into the
README chart. Linux only. Run it with `just resources`, which uses the flake's `eval`
dev shell. Kraai is built from the checkout, and the other agents and tools are the
ones that shell pins.

Each agent runs in bubblewrap with a fresh home directory, dummy API keys, and
just enough config to reach its prompt. One unmeasured launch per agent comes
first, so first-run setup doesn't count. The last lines of each agent's screen
are printed after each run, to confirm it reached its prompt.

A cancelled measurement continues from its last complete round. An agent whose
program and measuring setup haven't changed keeps its one-terminal results. Typing
latency depends on what else the machine is doing, so every agent's is measured again.
"""

import json
import os
import pwd
import shutil
import subprocess
import tempfile
import time
from collections.abc import Callable
from contextlib import contextmanager
from pathlib import Path

from busy_core import busy_core, check_running
from progress import Progress, cpu_governor, measurement_key
from task_clock import Usage, child_switches, child_usage
from terminal_control import control_session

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
SOURCES = ["busy_core.py", "resources.py", "task_clock.c", "task_clock.py", "terminal_control.py"]
ONE_TERMINAL = [
    "memory_mib", "startup_cpu_s", "startup_instructions", "idle_cpu_percent", "idle_cpu_ms", "idle_instructions",
    "idle_minute_cpu_ms", "idle_elapsed_s",
]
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


def pss_mib(pid: int) -> float:
    try:
        for line in Path(f"/proc/{pid}/smaps_rollup").read_text().splitlines():
            if line.startswith("Pss:"):
                return int(line.split()[1]) / 1024
    except (FileNotFoundError, ProcessLookupError):
        return 0.0
    raise RuntimeError(f"Cannot measure proportional memory for process {pid}")


def processes(root: int) -> dict[int, str]:
    children: dict[int, list[int]] = {}
    for entry in Path("/proc").iterdir():
        if not entry.name.isdigit():
            continue
        try:
            raw = (entry / "stat").read_text()
        except OSError:
            continue
        parent = int(raw[raw.rindex(")") + 2 :].split()[1])
        children.setdefault(parent, []).append(int(entry.name))
    result = {}
    pending = [root]
    while pending:
        pid = pending.pop()
        pending.extend(children.get(pid, []))
        try:
            result[pid] = os.readlink(f"/proc/{pid}/exe")
        except (FileNotFoundError, ProcessLookupError):
            continue
    return result


def memory_mib(root: int, excluded: set[str]) -> float:
    return sum(pss_mib(pid) for pid, exe in processes(root).items() if exe not in excluded)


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
    with tmux_server(binary, socket, sandbox(bwrap, home, binary), HOME / SOCKET, env) as session:
        yield session


@contextmanager
def tmux_server(binary: Path, socket: Path, start: list[str], address: Path, env: dict[str, str]):
    tmux = [str(binary), "-S", str(socket)]
    server = subprocess.Popen([*start, "-S", str(address), "-f", "/dev/null", "-D"], env=env)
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


def typing(tmux: list[str], usage: Callable[[], Usage]) -> dict:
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

    with control_session(tmux) as command:
        draft = "kjqvx"
        for index in range(PANES):
            type_and_wait(index, draft, draft)
        time.sleep(1)
        before = usage()
        samples = []
        for key in KEYS:
            time.sleep(KEY_INTERVAL)
            draft += key
            samples.append(type_and_wait(0, key, draft))
        spent = usage().since(before)
        return {
            "typing_cpu_s": round(spent.seconds, 6),
            "typing_instructions": spent.instructions,
            "key_p50_ms": round(sorted(samples)[(len(samples) - 1) // 2], 2),
            "key_p95_ms": round(sorted(samples)[(95 * len(samples) + 99) // 100 - 1], 2),
        }


def measure_idle(start: float, usage: Callable[[], Usage]) -> dict:
    time.sleep(max(0.0, start + STARTUP_SECONDS - time.monotonic()))
    startup = usage()
    idle_start = time.monotonic()
    idle = startup
    minutes = []
    for minute in range(1, IDLE_MINUTES + 1):
        time.sleep(max(0.0, idle_start + minute * 60 - time.monotonic()))
        previous = idle
        idle = usage()
        minute_usage = idle.since(previous)
        if min(minute_usage) < 0:
            raise RuntimeError("CPU counters decreased during idle")
        minutes.append(round(1000 * minute_usage.seconds, 3))
    elapsed = time.monotonic() - idle_start
    spent = idle.since(startup)
    return {
        "startup_cpu_s": round(startup.seconds, 6),
        "startup_instructions": startup.instructions,
        "idle_cpu_percent": round(100 * spent.seconds / elapsed, 6),
        "idle_cpu_ms": round(spent.seconds * 1000, 3),
        "idle_instructions": spent.instructions,
        "idle_minute_cpu_ms": minutes,
        "idle_elapsed_s": round(elapsed, 6),
    }


def measure_switches(start: float, switches_until: Callable[[float], tuple[int, int]]) -> dict:
    if not any(switches_until(start + STARTUP_SECONDS)):
        raise RuntimeError("No descendant context switches recorded during startup")
    idle_start = time.monotonic()
    voluntary = []
    involuntary = []
    for minute in range(1, IDLE_MINUTES + 1):
        blocked, preempted = switches_until(idle_start + minute * 60)
        voluntary.append(blocked)
        involuntary.append(preempted)
    return {
        "idle_voluntary_switches": sum(voluntary),
        "idle_minute_voluntary_switches": voluntary,
        "idle_involuntary_switches": sum(involuntary),
        "idle_minute_involuntary_switches": involuntary,
        "idle_elapsed_s": round(time.monotonic() - idle_start, 6),
    }


def show_prompt(tmux: list[str]) -> None:
    print("\n".join(run(*tmux, "capture-pane", "-p").splitlines()[-5:]), flush=True)


def measure_one(tmux: list[str], program: Path, root: int, excluded: set[str], usage: Callable[[], Usage]) -> dict:
    start = time.monotonic()
    launch(tmux, program)
    idle = measure_idle(start, usage)
    memory = memory_mib(root, excluded)
    show_prompt(tmux)
    if min(memory, idle["startup_cpu_s"], idle["startup_instructions"]) <= 0:
        raise RuntimeError("Invalid process measurements")
    return {"memory_mib": round(memory, 1), **idle}


def measure_many(tmux: list[str], program: Path, root: int, excluded: set[str], usage: Callable[[], Usage]) -> dict:
    for index in range(PANES):
        launch(tmux, program, index)
        time.sleep(LAUNCH_INTERVAL)
    time.sleep(STARTUP_SECONDS)
    memory = memory_mib(root, excluded)
    edits = typing(tmux, usage)
    if min(memory, edits["typing_cpu_s"], edits["typing_instructions"]) <= 0:
        raise RuntimeError("Invalid process measurements")
    return {"total_memory_mib": round(memory, 1), **edits}


def installations():
    tools = {"bash": pinned("bash").parent, "coreutils": pinned("ls").parent, "git": pinned("git").parent}
    programs = {agent: pinned(agent) for agent in PACKAGES}
    versions = {"kraai": kraai_version()}
    versions |= {agent: store_version(programs[agent], package) for agent, package in PACKAGES.items()}
    kraai = run("nix", "build", f"{ROOT}#kraai^out", "--no-link", "--print-out-paths")
    programs["kraai"] = Path(kraai) / "bin" / "kraai"
    return programs, versions, tools


@contextmanager
def warmed_homes(
    binary: Path, bwrap: Path, programs: dict[str, Path], envs: dict[str, dict[str, str]], agents: list[str]
):
    with tempfile.TemporaryDirectory() as homes:
        for agent in agents:
            home = Path(homes) / agent
            home.mkdir()
            env = envs[agent]
            seed(agent, home, sandbox(bwrap, home, programs[agent]), env)
            print(f"--- {agent}, warm-up", flush=True)
            with terminal(binary, bwrap, home, env) as (tmux, _):
                launch(tmux, programs[agent])
                time.sleep(STARTUP_SECONDS)
        yield Path(homes)


def server_pid(root: int, binary: Path) -> int:
    executable = str(binary.resolve())
    server, = (pid for pid, exe in processes(root).items() if exe == executable)
    return server


def reusable(keys: dict[str, str]) -> dict[str, dict]:
    if not OUTPUT.exists():
        return {}
    saved = json.loads(OUTPUT.read_text(encoding="utf-8"))
    return {
        agent: {
            "runs": [{field: run[field] for field in ONE_TERMINAL} for run in saved["runs"][agent]],
            "switches": saved["switch_diagnostic"]["results"][agent],
        }
        for agent, key in keys.items()
        if saved.get("measurement_keys", {}).get(agent) == key
    }


def main(check: Callable[[], None]) -> None:
    binary = pinned("tmux")
    bwrap = pinned("bwrap")
    programs, versions, tools = installations()
    envs = {agent: environment(programs[agent], tools) for agent in AGENTS}
    excluded = {str(bwrap.resolve()), str(binary.resolve())}
    governor = cpu_governor()
    shared = [binary, bwrap, *tools.values()]
    keys = {agent: measurement_key(SOURCES, [programs[agent], *shared], governor) for agent in AGENTS}
    reused = reusable(keys)
    for agent in reused:
        print(f"--- {agent}, unchanged, reusing its one-terminal results", flush=True)

    def measured(agent: str, homes: Path, measure: Callable[..., dict]) -> dict:
        with terminal(binary, bwrap, homes / agent, envs[agent]) as (tmux, root):
            with child_usage(server_pid(root, binary)) as usage:
                result = measure(tmux, programs[agent], root, excluded, usage)
        print(result, flush=True)
        return result

    rounds = Progress("resources", keys, governor, check)
    with warmed_homes(binary, bwrap, programs, envs, AGENTS if len(rounds.done) < RUNS else []) as homes:
        for index in range(len(rounds.done), RUNS):
            results = {}
            for agent in AGENTS:
                print(f"--- {agent}, run {index + 1} of {RUNS}", flush=True)
                one = reused[agent]["runs"][index] if agent in reused else measured(agent, homes, measure_one)
                results[agent] = {**one, **measured(agent, homes, measure_many)}
            rounds.add(results)
    runs = {agent: [results[agent] for results in rounds.done] for agent in AGENTS}

    diagnostics = Progress("resource-switches", keys, governor, check)
    switches = {agent: reused[agent]["switches"] for agent in reused}
    for result in diagnostics.done:
        switches |= result
    pending = [agent for agent in AGENTS if agent not in switches]
    with warmed_homes(binary, bwrap, programs, envs, pending) as homes:
        for agent in pending:
            print(f"--- {agent}, context switch diagnostic", flush=True)
            with terminal(binary, bwrap, homes / agent, envs[agent]) as (tmux, root):
                with child_switches(server_pid(root, binary)) as switches_until:
                    start = time.monotonic()
                    launch(tmux, programs[agent])
                    switches[agent] = measure_switches(start, switches_until)
                show_prompt(tmux)
            print(switches[agent], flush=True)
            diagnostics.add({agent: switches[agent]})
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
                "process_cpu_clock": "Linux inherited task-clock",
                "instructions": "Linux inherited hardware counter, user space only",
                "cpu_governor": governor,
                "versions": versions,
                "measurement_keys": keys,
                "runs": runs,
                "switch_diagnostic": {
                    "process_context_switches": (
                        "Linux inherited PERF_RECORD_SWITCH switch-outs per CPU, PREEMPT counted as involuntary"
                    ),
                    "windows_per_agent": 1,
                    "fresh_home": True,
                    "terminals": 1,
                    "warmup_launches": 1,
                    "startup_seconds": STARTUP_SECONDS,
                    "idle_seconds": IDLE_MINUTES * 60,
                    "results": switches,
                },
            },
            indent=2,
        )
        + "\n",
        encoding="utf-8",
    )
    rounds.clear()
    diagnostics.clear()
    print(OUTPUT.relative_to(ROOT))


if __name__ == "__main__":
    with busy_core() as loop:
        main(lambda: check_running(loop))
