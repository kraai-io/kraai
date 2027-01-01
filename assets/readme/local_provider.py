import json
import re
import threading
import time
from dataclasses import dataclass, field
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

from fixture_tools import FIXTURE_NAME, declared_tools, has_tool_result, read_tool
from fixture_wire import Frames, frames

MODEL = "gpt-5"
TIMEOUT = 30
CHUNK = "def summarize(rows):\n    return sum(row.value for row in rows)\n\n"
PROMPT = re.compile(r"BenchQ[0-9]{3}")


@dataclass
class Turn:
    number: int
    repeats: int = 0
    interval: float = 0
    tools: int = 0
    history: tuple["Turn", ...] = ()
    prepared: Frames | None = None
    fixture_seconds: list[float] = field(default_factory=list)
    arrivals: list[float] = field(default_factory=list)
    sent: int = 0
    done: threading.Event = field(default_factory=threading.Event)

    @property
    def prompt(self):
        return f"BenchQ{self.number:03}"

    @property
    def first(self):
        return f"Visible{self.number:03}"

    @property
    def last(self):
        return f"Finished{self.number:03}"

    def chunks(self):
        return [self.first + "\n", *([CHUNK] * self.repeats), self.last]

    def tool_marker(self, index):
        return f"Result{self.number:03}File{index}"


def transcript(request):
    items = request.get("input", request.get("messages", []))
    if isinstance(items, str):
        items = [{"role": "user", "content": items}]
    for item in items:
        role = item.get("role")
        content = item.get("content", [])
        if not isinstance(content, str):
            content = "".join(
                part["text"] for part in content
                if part.get("type") in ("input_text", "output_text", "text")
            )
        if role == "user":
            yield from PROMPT.findall(content)
        elif role == "assistant" and content:
            yield content


class Provider(ThreadingHTTPServer):
    request_queue_size = 32

    def __init__(self, agent: str, workspace: Path):
        super().__init__(("127.0.0.1", 0), Handler)
        self.url = f"http://127.0.0.1:{self.server_port}"
        self.agent = agent
        self.workspace = workspace
        self.turns = {}
        self.errors = []
        self.barrier = None
        self.titles = set()
        self.lock = threading.Lock()
        self.protocol = None

    def plan(self, history=(), **kwargs):
        turn = Turn(len(self.turns), history=tuple(history), **kwargs)
        if self.protocol:
            reply = f"fixture{turn.number}step{turn.tools + 1}"
            turn.prepared = frames(self.protocol, reply, turn.chunks())
        for index in range(turn.tools):
            directory = self.workspace / f"sample{index}"
            directory.mkdir()
            (directory / FIXTURE_NAME).write_text(turn.tool_marker(index))
        self.turns[turn.prompt] = turn
        return turn

    def check(self):
        if self.errors:
            raise RuntimeError(self.errors[0])

    def route(self, request, at):
        actual = list(transcript(request))
        prompts = [text for text in actual if PROMPT.fullmatch(text)]
        if not prompts:
            raise ValueError("Request has no fixture prompt")
        with self.lock:
            turn = self.turns[prompts[-1]]
            if not declared_tools(request):
                output = request.get("text", {}).get("format", {})
                if ("input" not in request or output.get("type") != "json_schema"
                        or output.get("schema", {}).get("required") != ["title"]):
                    raise ValueError("Unexpected auxiliary request")
                if turn.prompt in self.titles:
                    raise ValueError(f"Repeated title request for {turn.prompt}")
                self.titles.add(turn.prompt)
                return None, None
            index = len(turn.arrivals)
            if index > turn.tools:
                raise ValueError(f"Unexpected extra request for {turn.prompt}")
            expected = [text for previous in turn.history for text in (previous.prompt, "".join(previous.chunks()))]
            if actual != [*expected, turn.prompt]:
                raise ValueError(f"Wrong conversation history for {turn.prompt}")
            protocol = {"model": request["model"], "input" if "input" in request else "messages": []}
            if self.protocol and protocol != self.protocol:
                raise ValueError("Fixture model or protocol changed")
            self.protocol = protocol
            if index and not has_tool_result(request, turn.tool_marker(index - 1)):
                raise ValueError(f"Missing tool result for {turn.prompt}, step {index}")
            turn.arrivals.append(at)
        tool = None
        if index < turn.tools:
            tool = read_tool(self.agent, request, self.workspace / f"sample{index}" / FIXTURE_NAME)
        return turn, tool


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def respond(self, value):
        body = json.dumps(value).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        self.respond({"object": "list", "data": [{"id": MODEL, "object": "model", "owned_by": "openai"}]})

    def body(self):
        if self.headers.get("Transfer-Encoding", "").lower() == "chunked":
            parts = []
            while size := int(self.rfile.readline().split(b";")[0], 16):
                parts.append(self.rfile.read(size))
                self.rfile.read(2)
            return b"".join(parts)
        return self.rfile.read(int(self.headers["Content-Length"]))

    def begin_stream(self):
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Cache-Control", "no-cache")
        self.end_headers()

    def do_POST(self):
        at = time.monotonic()
        try:
            if "count_tokens" in self.path:
                self.respond({"input_tokens": 128})
                return
            if self.path.split("?")[0].rstrip("/").split("/")[-1] not in ("messages", "responses"):
                self.send_error(404)
                return
            body = self.body()
            processing = time.monotonic()
            request = json.loads(body)
            if not request.get("stream"):
                raise ValueError("Expected streaming request")
            turn, tool = self.server.route(request, at)
            if turn is None:
                self.begin_stream()
                for group in frames(request, "title", ['{"title":"Fixture"}']):
                    for message in group:
                        self.wfile.write(message)
                return
            reply = f"fixture{turn.number}step{len(turn.arrivals)}"
            if tool is None and turn.prepared is not None:
                start, deltas, end = turn.prepared
            else:
                start, deltas, end = frames(request, reply, [] if tool else turn.chunks(), tool)
            turn.fixture_seconds.append(time.monotonic() - processing)
            if self.server.barrier is not None:
                self.server.barrier.wait(TIMEOUT)
            self.begin_stream()
            for message in start:
                self.wfile.write(message)
            began = time.monotonic()
            for index, message in enumerate(deltas):
                if turn.interval:
                    time.sleep(max(0.0, began + index * turn.interval - time.monotonic()))
                self.wfile.write(message)
                turn.sent += 1
            for message in end:
                self.wfile.write(message)
            if tool is None:
                turn.done.set()
        except Exception as error:
            self.server.errors.append(f"{self.path}: {error!r}")
            self.close_connection = True
