"""Measures the memory and CPU use of each agent's idle terminal UI and writes the
runs to docs/resources.json, which `python3 assets/readme/charts.py` turns into the
README chart. Linux only. Run it with `just resources`, which uses the flake's `eval`
dev shell. Kraai is built from the checkout, and the other agents and tools are the
ones that shell pins.

Each agent runs in bubblewrap with a fresh home directory, dummy API keys, and
just enough config to reach its prompt. One unmeasured launch per agent comes
first, so first-run setup doesn't count. The last lines of each agent's screen
are printed after each run, to confirm it reached its prompt.
"""

import json
import os
import pwd
import shutil
import subprocess
import tempfile
import time
from datetime import date
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
OUTPUT = ROOT / "docs" / "resources.json"
HOME = Path(pwd.getpwuid(os.getuid()).pw_dir)
PACKAGES = {"codex": "codex", "claude": "claude-code", "pi": "pi-coding-agent", "opencode": "opencode"}
AGENTS = ["kraai", *PACKAGES]
HIDDEN = ["/etc/claude-code", "/etc/codex", "/etc/opencode", "/run/user"]
RUNS = 3
STARTUP_SECONDS = 30
IDLE_SECONDS = 60
COLUMNS = 200
ROWS = 50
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


def read_stat(pid: int) -> tuple[int, float, float] | None:
    """Returns the parent, the process's own CPU seconds, and the CPU seconds of the children it reaped."""
    try:
        raw = Path(f"/proc/{pid}/stat").read_text()
    except OSError:
        return None
    fields = raw[raw.rindex(")") + 2 :].split()
    return int(fields[1]), (int(fields[11]) + int(fields[12])) / TICK, (int(fields[13]) + int(fields[14])) / TICK


def executable(pid: int) -> str | None:
    try:
        return os.readlink(f"/proc/{pid}/exe")
    except OSError:
        return None


def pss_mb(pid: int) -> float:
    try:
        for line in Path(f"/proc/{pid}/smaps_rollup").read_text().splitlines():
            if line.startswith("Pss:"):
                return int(line.split()[1]) / 1024
    except OSError:
        pass
    return 0.0


def snapshot(root: int, bwrap: str) -> tuple[float, list[int]]:
    """Every process the agent started stays below the pane's bubblewrap, whose PID namespace init reaps
    orphans. So the CPU of everything the agent ever ran is the live processes' own and reaped time, plus
    the time bubblewrap reaped, without bubblewrap's own."""
    stats = {}
    for entry in Path("/proc").iterdir():
        if entry.name.isdigit() and (stat := read_stat(int(entry.name))):
            stats[int(entry.name)] = stat
    children: dict[int, list[int]] = {}
    for pid, (ppid, _, _) in stats.items():
        children.setdefault(ppid, []).append(pid)
    cpu, agent, pending = 0.0, [], [root]
    while pending:
        pid = pending.pop()
        pending += children.get(pid, [])
        if pid not in stats:
            continue
        _, own, reaped = stats[pid]
        if executable(pid) == bwrap:
            cpu += reaped
        else:
            cpu += own + reaped
            agent.append(pid)
    return cpu, agent


def sandbox(bwrap: Path, home: Path, program: Path) -> list[str]:
    mounts = ["--ro-bind", "/", "/", "--dev-bind", "/dev", "/dev", "--proc", "/proc", "--tmpfs", "/tmp"]
    mounts += ["--bind", str(home), str(HOME), "--ro-bind", str(ROOT), str(ROOT), "--ro-bind", str(GIT_DIR), str(GIT_DIR)]
    for path in HIDDEN:
        if Path(path).exists():
            mounts += ["--tmpfs", path]
    return [str(bwrap), *mounts, "--unshare-pid", "--die-with-parent", "--", str(program)]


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


def tmux(binary: Path, *args: str, env: dict[str, str] | None = None) -> str:
    return run(str(binary), "-L", "kraai-resources", *args, env=env)


def launch(binary: Path, command: list[str], env: dict[str, str]) -> int:
    return int(
        tmux(
            binary,
            "-f", "/dev/null", "start-server", ";",
            "set", "-g", "focus-events", "on", ";",
            "set", "-g", "extended-keys", "on", ";",
            "new-session", "-d", "-P", "-F", "#{pane_pid}", "-x", str(COLUMNS), "-y", str(ROWS), "-c", str(ROOT),
            *command,
            env=env,
        )
    )


def stop(binary: Path, root: int) -> list[str]:
    screen = [line.rstrip() for line in tmux(binary, "capture-pane", "-p").splitlines() if line.strip()]
    tmux(binary, "kill-server")
    while Path(f"/proc/{root}").exists():
        time.sleep(0.1)
    return screen


def measure(binary: Path, command: list[str], env: dict[str, str], bwrap: str) -> dict:
    start = time.monotonic()
    root = launch(binary, command, env)
    time.sleep(max(0.0, start + STARTUP_SECONDS - time.monotonic()))
    startup_cpu, _ = snapshot(root, bwrap)
    time.sleep(IDLE_SECONDS)
    end_cpu, agent = snapshot(root, bwrap)
    memory = sum(pss_mb(pid) for pid in agent)
    print("\n".join(stop(binary, root)[-4:]))
    return {
        "memory_mb": round(memory, 1),
        "startup_cpu_s": round(startup_cpu, 2),
        "idle_cpu_percent": round(100 * (end_cpu - startup_cpu) / IDLE_SECONDS, 4),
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
    with tempfile.TemporaryDirectory() as homes:
        try:
            commands, environments = {}, {}
            for agent in AGENTS:
                home = Path(homes) / agent
                home.mkdir()
                commands[agent] = sandbox(bwrap, home, programs[agent])
                environments[agent] = environment(programs[agent], tools)
                seed(agent, home, commands[agent], environments[agent])
                print(f"--- {agent}, warm-up", flush=True)
                root = launch(binary, commands[agent], environments[agent])
                time.sleep(STARTUP_SECONDS)
                stop(binary, root)
            for index in range(RUNS):
                for agent in AGENTS:
                    print(f"--- {agent}, run {index + 1} of {RUNS}", flush=True)
                    result = measure(binary, commands[agent], environments[agent], str(bwrap))
                    print(result, flush=True)
                    runs[agent].append(result)
        finally:
            subprocess.run([binary, "-L", "kraai-resources", "kill-server"], capture_output=True)
    OUTPUT.write_text(
        json.dumps(
            {
                "date": date.today().isoformat(),
                "terminal": f"{COLUMNS}x{ROWS}",
                "startup_seconds": STARTUP_SECONDS,
                "idle_seconds": IDLE_SECONDS,
                "cpu_tick_seconds": 1 / TICK,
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
