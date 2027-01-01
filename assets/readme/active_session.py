import json
import math
import os
import sys
import threading
import time
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
from pathlib import Path

from local_provider import CHUNK, MODEL, TIMEOUT, Provider
from resources import COLUMNS, HOME, KEY_INTERVAL, KEYS, PANES, ROWS, processes, pss_mib, run, tmux_server
from task_clock import child_usage
from terminal_control import control_session


def configure(agent, url, path):
    env = dict(os.environ, PATH=path)
    base = f"{url}/v1"
    if agent == "kraai":
        (HOME / ".kraai/providers.toml").write_text(
            '[[provider]]\nid = "fixture"\ntype = "openai-responses"\n'
            f'base_url = "{base}"\napi_key = "fixture"\nonly_listed_models = true\n'
            f'[[model]]\nid = "{MODEL}"\nprovider_id = "fixture"\n'
        )
    elif agent == "codex":
        config = HOME / ".codex/config.toml"
        config.write_text(
            f'model = "{MODEL}"\nmodel_provider = "fixture"\nweb_search = "disabled"\n'
            f'[model_providers.fixture]\nname = "Fixture"\nbase_url = "{base}"\n'
            'env_key = "OPENAI_API_KEY"\nwire_api = "responses"\n' + config.read_text()
        )
    elif agent == "pi":
        config = HOME / ".pi/agent/models.json"
        config.parent.mkdir(parents=True, exist_ok=True)
        config.write_text(json.dumps({"providers": {"openai": {"baseUrl": base}}}))
    elif agent == "opencode":
        config = HOME / ".config/opencode/opencode.json"
        config.parent.mkdir(parents=True, exist_ok=True)
        config.write_text(json.dumps({
            "autoupdate": False, "share": "disabled", "enabled_providers": ["openai"],
            "model": "openai/gpt-5.4", "small_model": "openai/gpt-5.4",
            "provider": {"openai": {"options": {"baseURL": base, "transport": "http"}}},
            "agent": {"title": {"disable": True}},
        }))
    elif agent == "claude":
        env.update(ANTHROPIC_BASE_URL=url, CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC="1")
    return env


def launch(tmux, server, program, index=0, resume=False):
    args = [str(program)]
    if server.agent == "pi":
        args += ["--offline", "--model", f"openai/{MODEL}"]
    if resume:
        if server.agent == "codex":
            args += ["resume", "--last"]
        elif server.agent != "kraai":
            args += ["--continue"]
    run(*tmux, "new-session", "-d", "-s", f"ui{index}", "-x", str(COLUMNS), "-y", str(ROWS),
        "-c", str(server.workspace), *args)


class Terminal:
    def __init__(self, command, server, usage):
        self.usage = usage
        self.command = command
        self.server = server

    def send(self, keys, index=0):
        self.command(f"send-keys -t ui{index} {keys}")

    def wait(self, marker, index=0):
        deadline = time.monotonic() + TIMEOUT
        while True:
            self.server.check()
            screen = self.command(f"capture-pane -p -t ui{index}").decode(errors="replace")
            if marker in screen:
                return time.monotonic()
            if time.monotonic() > deadline:
                raise RuntimeError(f"{self.server.agent}: missing {marker} in ui{index}: {screen.strip()[-1600:]}")
            time.sleep(0.001)

    def draft(self, turn, index=0):
        self.send(f"-l {turn.prompt}", index)
        self.wait(turn.prompt, index)
        time.sleep(0.15)

    def verify(self, turn):
        if not turn.done.wait(TIMEOUT) or turn.sent != len(turn.chunks()) or len(turn.arrivals) != 1 + turn.tools:
            raise RuntimeError(f"Incomplete turn {turn.prompt}")

    def prompt(self, turn):
        self.draft(turn)
        before = self.usage()
        start = time.monotonic()
        self.send("Enter")
        first = self.wait(turn.first) if not turn.repeats else None
        end = self.wait(turn.last)
        spent = self.usage().since(before)
        self.verify(turn)
        result = {"request_ms": ms(turn.arrivals[0] - start), "last_ms": ms(end - start),
                  "cpu_ms": ms(spent.seconds), "instructions": spent.instructions,
                  "fixture_ms": ms(sum(turn.fixture_seconds))}
        if first is not None:
            result["first_ms"] = ms(first - start)
        return result


def ms(seconds):
    return round(seconds * 1000, 3)


def memory():
    return round(sum(pss_mib(pid) for pid, exe in processes(1).items()
                     if pid != os.getpid() and Path(exe).name not in {"tmux", "bwrap"}), 1)


@contextmanager
def measure(result, usage):
    before = usage()
    start = time.monotonic()
    yield
    spent = usage().since(before)
    result.update(cpu_ms=ms(spent.seconds), instructions=spent.instructions, wall_ms=ms(time.monotonic() - start))


def conversation(ui):
    provider = ui.server
    result = {}
    first = provider.plan()
    result["first"] = ui.prompt(first)
    history = [first]
    large = provider.plan(repeats=512, history=history)
    result["stream"] = {"bytes": sum(map(len, large.chunks())), **ui.prompt(large)}
    history.append(large)
    tools = provider.plan(tools=3, history=history)
    result["tools"] = {"reads": tools.tools, **ui.prompt(tools)}
    history.append(tools)
    turns = []
    for _ in range(12):
        turn = provider.plan(repeats=128, history=history)
        turns.append(ui.prompt(turn))
        history.append(turn)
    result["history"] = {"turns": len(turns), "bytes_per_turn": sum(map(len, turn.chunks())),
                         "wall_ms": round(sum(row["last_ms"] for row in turns), 3),
                         "cpu_ms": round(sum(row["cpu_ms"] for row in turns), 3),
                         "instructions": sum(row["instructions"] for row in turns),
                         "fixture_ms": round(sum(row["fixture_ms"] for row in turns), 3)}
    after = provider.plan(history=history)
    result["after_history"] = ui.prompt(after)
    history.append(after)
    result["history_mib"] = memory()
    return result, history


def typing(ui, history):
    turn = ui.server.plan(repeats=256, interval=0.025, history=history)
    ui.draft(turn)
    ui.send("Enter")
    ui.wait(turn.first)
    draft = "kjqvx"
    ui.send(f"-l {draft}")
    ui.wait(draft)
    sent = turn.sent
    samples = []
    result = {}
    with measure(result, ui.usage):
        for key in KEYS:
            time.sleep(KEY_INTERVAL)
            draft += key
            start = time.monotonic()
            ui.send(f"-l {key}")
            samples.append(ms(ui.wait(draft) - start))
    if turn.done.is_set() or turn.sent == sent:
        raise RuntimeError("Streaming did not overlap typing")
    result.update(key_p95_ms=sorted(samples)[math.ceil(len(samples) * 0.95) - 1], keys=len(samples), streamed_chunks=turn.sent - sent)
    ui.wait(turn.last)
    ui.verify(turn)
    return result


def stream_memory(turns, stop):
    samples = []
    while not stop.is_set() and not all(turn.done.is_set() for turn in turns):
        sample = memory()
        if not all(turn.done.is_set() for turn in turns):
            samples.append(sample)
        stop.wait(0.1)
    if not samples:
        raise RuntimeError("No memory samples during overlapping replies")
    return samples


def concurrent(ui):
    turns = [ui.server.plan(repeats=128, interval=0.025) for _ in range(PANES)]
    for index, turn in enumerate(turns):
        ui.draft(turn, index)
    ui.server.barrier = threading.Barrier(PANES)
    result = {"before_mib": memory()}
    stop = threading.Event()
    with ThreadPoolExecutor(max_workers=1) as pool:
        try:
            with measure(result, ui.usage):
                for index in range(PANES):
                    ui.send("Enter", index)
                for index in range(PANES):
                    ui.wait(CHUNK.splitlines()[0], index)
                if any(turn.done.is_set() for turn in turns):
                    raise RuntimeError("Not all terminals displayed the stream concurrently")
                sampling = pool.submit(stream_memory, turns, stop)
                for index, turn in enumerate(turns):
                    ui.wait(turn.last, index)
            finished = time.monotonic()
        finally:
            stop.set()
        samples = sampling.result()
    for turn in turns:
        ui.verify(turn)
    time.sleep(max(0, finished + 2 - time.monotonic()))
    result.update(samples=len(samples), peak_sampled_mib=max(samples), settled_mib=memory())
    return result


def exercise(tmux, server, program, usage):
    launch(tmux, server, program)
    time.sleep(10)
    with control_session(tmux) as command:
        result, history = conversation(Terminal(command, server, usage))
    run(*tmux, "kill-session", "-t", "ui0")
    time.sleep(2)
    start = time.monotonic()
    launch(tmux, server, program, resume=True)
    with control_session(tmux) as command:
        ui = Terminal(command, server, usage)
        if server.agent == "kraai":
            ui.wait(MODEL)
            ui.send("-l /sessions")
            ui.send("Enter")
            ui.wait("BenchQ000")
            ui.send("Down Enter")
        result["reopen_ms"] = ms(ui.wait(history[-1].last) - start)
        result["typing"] = typing(ui, history)
    run(*tmux, "kill-session", "-t", "ui0")
    time.sleep(2)
    for index in range(PANES):
        launch(tmux, server, program, index)
        time.sleep(1)
    time.sleep(10)
    with control_session(tmux) as command:
        result["parallel"] = concurrent(Terminal(command, server, usage))
    server.check()
    result["auxiliary_requests"] = len(server.titles)
    return result


def main(agent, program, binary, workspace, path):
    if not (HOME / ".active-benchmark").exists() or any(line.split(":")[0].strip() != "lo" for line in Path("/proc/net/dev").read_text().splitlines()[2:]):
        raise RuntimeError("Run through the isolated active benchmark launcher")
    os.chdir(workspace)
    with Provider(agent, Path(workspace)) as server:
        env = configure(agent, server.url, path)
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        socket = HOME / ".tmux.sock"
        try:
            with tmux_server(Path(binary), socket, [binary], socket, env) as (tmux, pid):
                with child_usage(pid) as usage:
                    print(json.dumps(exercise(tmux, server, program, usage)))
        finally:
            server.shutdown()
            thread.join()


if __name__ == "__main__":
    main(*sys.argv[1:])
