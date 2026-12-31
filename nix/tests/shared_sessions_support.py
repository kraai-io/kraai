import contextlib
import http.server
import json
import os
import queue
import select
import signal
import sqlite3
import subprocess
import threading
import time

HANG_TIMEOUT = 120


def wait_for(description, predicate, timeout=HANG_TIMEOUT):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        value = predicate()
        if value:
            return value
        time.sleep(0.05)
    raise AssertionError(f"Timed out waiting for {description}")


class Reply:
    def __init__(self, text=None, script=None, held=False):
        self.text = text
        self.script = script
        self.release = threading.Event()
        if not held:
            self.release.set()


class Provider:
    def __init__(self):
        self.replies = queue.Queue()
        self.all_replies = []
        self.requests = []
        self.errors = []
        provider = self

        class Handler(http.server.BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, *_args):
                pass

            def do_GET(self):
                body = json.dumps({"data": [{"id": "mock-model"}]}).encode()
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def do_POST(self):
                size = int(self.headers["Content-Length"])
                provider.requests.append(json.loads(self.rfile.read(size)))
                try:
                    reply = provider.replies.get(timeout=5)
                except queue.Empty:
                    provider.errors.append("Unexpected model request")
                    self.send_error(500)
                    return
                self.send_response(200)
                self.send_header("Content-Type", "text/event-stream")
                self.send_header("Connection", "close")
                self.end_headers()
                self.close_connection = True

                def emit(delta, finish=None):
                    chunk = {
                        "choices": [
                            {"index": 0, "delta": delta, "finish_reason": finish}
                        ]
                    }
                    self.wfile.write(f"data: {json.dumps(chunk)}\n\n".encode())
                    self.wfile.flush()

                with contextlib.suppress(BrokenPipeError, ConnectionResetError):
                    if reply.script is not None:
                        emit(
                            {
                                "tool_calls": [
                                    {
                                        "index": 0,
                                        "id": "call-script",
                                        "type": "function",
                                        "function": {
                                            "name": "kraai_nushell",
                                            "arguments": json.dumps(
                                                {"input": reply.script}
                                            ),
                                        },
                                    }
                                ]
                            },
                            "tool_calls",
                        )
                    else:
                        emit({"content": reply.text})
                    reply.release.wait()
                    if reply.script is None:
                        emit({}, "stop")
                    self.wfile.write(b"data: [DONE]\n\n")
                    self.wfile.flush()

        self.server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        self.thread.start()

    def add(self, **kwargs):
        reply = Reply(**kwargs)
        self.all_replies.append(reply)
        self.replies.put(reply)
        return reply

    def close(self):
        for reply in self.all_replies:
            reply.release.set()
        self.server.shutdown()
        self.server.server_close()
        self.thread.join(timeout=5)


class Client:
    def __init__(self, binary, root, name, prefix):
        self.root = root
        self.name = name
        self.log_path = root / f"{name}.log"
        self.log = self.log_path.open("w")
        self.process = subprocess.Popen(
            [
                *prefix,
                binary,
                "--provider",
                "mock",
                "--model",
                "mock-model",
                "--agent-profile",
                "workspace-test",
                "--storage-root",
                str(root / "state"),
                "--provider-config",
                str(root / "providers.toml"),
            ],
            cwd=root,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=self.log,
            text=True,
            start_new_session=True,
        )
        self.messages = queue.Queue()
        self.next_id = 0
        self.reader = threading.Thread(target=self.read, daemon=True)
        self.reader.start()
        try:
            response = self.request(
                "initialize", {"protocolVersion": 1, "clientCapabilities": {}}
            )
            assert "result" in response, response
        except BaseException:
            self.close()
            raise

    def read(self):
        try:
            for line in self.process.stdout:
                self.messages.put(json.loads(line))
        except (OSError, json.JSONDecodeError) as error:
            self.messages.put(error)
        finally:
            self.messages.put(None)

    def send(self, value):
        self.process.stdin.write(json.dumps(value) + "\n")
        self.process.stdin.flush()

    def start(self, method, params):
        self.next_id += 1
        self.send(
            {"jsonrpc": "2.0", "id": self.next_id, "method": method, "params": params}
        )
        return self.next_id

    def until(self, predicate, timeout=HANG_TIMEOUT):
        deadline = time.monotonic() + timeout
        while True:
            try:
                value = self.messages.get(timeout=max(0, deadline - time.monotonic()))
            except queue.Empty:
                raise AssertionError(
                    f"{self.name}: timed out waiting for ACP output"
                ) from None
            assert isinstance(value, dict), f"{self.name}: ACP output closed: {value}"
            if predicate(value):
                return value

    def response(self, request_id, timeout=HANG_TIMEOUT):
        return self.until(
            lambda value: value.get("id") == request_id and "method" not in value,
            timeout,
        )

    def request(self, method, params):
        return self.response(self.start(method, params))

    def session(self):
        response = self.request(
            "session/new", {"cwd": str(self.root), "mcpServers": []}
        )
        assert "result" in response, response
        return response["result"]["sessionId"]

    def load(self, session):
        response = self.request(
            "session/load",
            {"sessionId": session, "cwd": str(self.root), "mcpServers": []},
        )
        assert "result" in response, response

    def prompt(self, session, text):
        return self.start(
            "session/prompt",
            {"sessionId": session, "prompt": [{"type": "text", "text": text}]},
        )

    def streamed(self, session, text):
        def matches(value):
            params = value.get("params", {})
            update = params.get("update", {})
            return (
                value.get("method") == "session/update"
                and params.get("sessionId") == session
                and update.get("sessionUpdate") == "agent_message_chunk"
                and update["content"].get("text") == text
            )

        self.until(matches)

    def approve(self):
        request = self.until(
            lambda value: value.get("method") == "session/request_permission"
        )
        self.send(
            {
                "jsonrpc": "2.0",
                "id": request["id"],
                "result": {"outcome": {"outcome": "selected", "optionId": "allow"}},
            }
        )

    def close(self):
        if self.log.closed:
            return
        if self.process.poll() is None:
            self.process.send_signal(signal.SIGCONT)
        with contextlib.suppress(BrokenPipeError):
            self.process.stdin.close()
        try:
            self.process.wait(timeout=10)
        except subprocess.TimeoutExpired:
            self.process.kill()
            self.process.wait(timeout=HANG_TIMEOUT)
        self.reader.join(timeout=2)
        self.process.stdout.close()
        self.log.close()


class Fixture:
    def __init__(self, binary, root):
        self.binary = binary
        self.root = root
        root.mkdir()
        (root / ".kraai").mkdir()
        (root / ".kraai/agents.toml").write_text("""[[profiles]]
id = "workspace-test"
display_name = "Workspace Test"
description = "VM test profile"
system_prompt = "VM test"
commands = []
capabilities = ["workspace-read"]
escalation_policy = "prompt"
environment = "minimal"
nushell_startup = "clean"
path = "inherit"
""")
        self.provider = Provider()
        port = self.provider.server.server_port
        (root / "providers.toml").write_text(f"""[[provider]]
id = "mock"
type = "openai-chat-completions"
base_url = "http://127.0.0.1:{port}/v1"
api_key = "test-key"
only_listed_models = true

[[model]]
id = "mock-model"
provider_id = "mock"
supports_images = true
""")
        self.clients = []
        self.database = root / "state/data/kraai.sqlite3"
        self.pid_file = root / "state/shared-runtime/pid"
        self.server_pid = None
        self.server_fd = None

    def client(self, name, prefix=()):
        client = Client(self.binary, self.root, name, prefix)
        self.clients.append(client)
        if self.server_pid is None:
            self.server_pid = int(self.pid_file.read_text())
            self.server_fd = os.pidfd_open(self.server_pid)
        self.assert_server()
        return client

    def kill_server(self):
        self.assert_server()
        signal.pidfd_send_signal(self.server_fd, signal.SIGKILL)
        assert select.select([self.server_fd], [], [], HANG_TIMEOUT)[0]
        os.close(self.server_fd)
        self.server_fd = None
        self.server_pid = None

    def assert_server(self):
        assert self.server_pid not in [client.process.pid for client in self.clients]
        assert int(self.pid_file.read_text()) == self.server_pid
        assert not select.select([self.server_fd], [], [], 0)[0], "Server exited"

    def query(self, sql, params=()):
        with contextlib.closing(
            sqlite3.connect(self.database, timeout=HANG_TIMEOUT)
        ) as connection:
            return connection.execute(sql, params).fetchall()

    def unfinished(self, session):
        rows = self.query(
            "SELECT lease_active, lease_expires_at FROM sessions WHERE id = ?",
            (session,),
        )
        assert len(rows) == 1, rows
        active, expires_at = rows[0]
        assert expires_at == 0, rows
        return bool(active)

    def idle(self, session):
        wait_for("turn to finish", lambda: not self.unfinished(session))

    def records(self, session, kind="message"):
        return {
            record_id: json.loads(data)
            for record_id, data in self.query(
                "SELECT id, data FROM records WHERE session_id = ? AND kind = ?",
                (session, kind),
            )
        }

    def close(self):
        try:
            for client in self.clients:
                client.close()
            if self.server_fd is not None:
                if not select.select([self.server_fd], [], [], HANG_TIMEOUT)[0]:
                    signal.pidfd_send_signal(self.server_fd, signal.SIGKILL)
                    raise AssertionError("Server outlived its last client")
                assert not self.pid_file.exists(), "Server left its PID file behind"
        finally:
            if self.server_fd is not None:
                os.close(self.server_fd)
            self.provider.close()

    def logs(self):
        for path in self.root.glob("*.log"):
            print(f"{path}:\n{path.read_text()[-12000:]}", flush=True)
        for index, request in enumerate(self.provider.requests):
            last = request.get("messages", [{}])[-1]
            print(
                f"model request {index}: {last.get('role')}: {str(last.get('content'))[:200]}",
                flush=True,
            )
        print(f"provider errors: {self.provider.errors}", flush=True)
