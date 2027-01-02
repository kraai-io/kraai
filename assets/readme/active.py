import json
import os
import subprocess
import sys
import tempfile
from pathlib import Path

from busy_core import busy_core, check_running
from progress import Progress, cpu_governor, measurement_key
from resources import (
    AGENTS, COLUMNS, HOME, PANES, ROOT, ROWS, SOURCES, environment, installations, pinned, sandbox, seed,
)

RUNS = 10
ACTIVE_SOURCES = [
    *SOURCES, "active.py", "active_session.py", "fixture_tools.py", "fixture_wire.py", "local_provider.py",
]


def trial(agent, program, tools):
    with tempfile.TemporaryDirectory() as directory:
        home = Path(directory)
        env = environment(program, tools)
        bwrap = pinned("bwrap")
        seed(agent, home, sandbox(bwrap, home, program), env)
        (home / ".active-benchmark").touch()
        workspace = HOME / "project"
        (home / "project").mkdir()
        if agent == "claude":
            settings = home / ".claude.json"
            config = json.loads(settings.read_text())
            config["projects"] = {str(workspace): {"hasTrustDialogAccepted": True}}
            settings.write_text(json.dumps(config))
        if agent == "codex":
            (home / ".codex/config.toml").write_text(f'[projects."{workspace}"]\ntrust_level = "trusted"\n')
        command = [
            *sandbox(bwrap, home, Path(sys.executable)), "-B", Path(__file__).with_name("active_session.py"),
            agent, program, pinned("tmux"), workspace, env["PATH"],
        ]
        env["PATH"] = os.environ["PATH"]
        result = subprocess.run(command, env=env, stdout=subprocess.PIPE, check=True, text=True, timeout=360)
        return json.loads(result.stdout)


def main(check):
    agents = sys.argv[1:] or AGENTS
    if not set(agents) <= set(AGENTS):
        raise SystemExit(f"Expected names from {AGENTS}")
    programs, versions, tools = installations()

    def measure_round(label):
        results = {}
        for agent in agents:
            print(f"--- {agent}, {label}", flush=True)
            results[agent] = trial(agent, programs[agent], tools)
            print(json.dumps(results[agent]), flush=True)
        return results

    if sys.argv[1:]:
        measure_round("single run")
    else:
        governor = cpu_governor()
        shared = [pinned("tmux"), pinned("bwrap"), *tools.values()]
        keys = {agent: measurement_key(ACTIVE_SOURCES, [programs[agent], *shared], governor) for agent in agents}
        rounds = Progress("active-resources", keys, governor, check)
        if len(rounds.done) < RUNS:
            measure_round("warm-up")
        for index in range(len(rounds.done), RUNS):
            rounds.add(measure_round(f"run {index + 1} of {RUNS}"))
        runs = {agent: [results[agent] for results in rounds.done] for agent in agents}
        output = {
            "terminal": f"{COLUMNS}x{ROWS}", "terminals": PANES, "network": "loopback only",
            "instructions": "Linux inherited hardware counter, user space only",
            "cpu_governor": governor, "versions": versions, "runs": runs,
        }
        (ROOT / "docs/active-resources.json").write_text(json.dumps(output, indent=2) + "\n")
        rounds.clear()


if __name__ == "__main__":
    with busy_core() as loop:
        main(lambda: check_running(loop))
