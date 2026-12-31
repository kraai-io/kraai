import json
import os
import subprocess
import sys
import tempfile
from pathlib import Path

from resources import AGENTS, COLUMNS, HOME, PANES, ROOT, ROWS, RUNS, environment, installations, pinned, sandbox, seed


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


def main():
    agents = sys.argv[1:] or AGENTS
    if not set(agents) <= set(AGENTS):
        raise SystemExit(f"Expected names from {AGENTS}")
    programs, versions, tools = installations()
    runs = {agent: [] for agent in agents}
    for index in range(1 if sys.argv[1:] else RUNS):
        for agent in agents:
            print(f"--- {agent}, run {index + 1}", flush=True)
            result = trial(agent, programs[agent], tools)
            print(json.dumps(result), flush=True)
            runs[agent].append(result)
    if not sys.argv[1:]:
        output = {
            "terminal": f"{COLUMNS}x{ROWS}", "terminals": PANES, "network": "loopback only",
            "versions": versions, "runs": runs,
        }
        (ROOT / "docs/active-resources.json").write_text(json.dumps(output, indent=2) + "\n")


if __name__ == "__main__":
    main()
