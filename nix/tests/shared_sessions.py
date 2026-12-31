import json
import os
import signal
import subprocess
import sys
import tempfile
import time
from pathlib import Path

from shared_sessions_support import HANG_TIMEOUT, Fixture, wait_for

CONTROL_CONFLICT = "Session is controlled by another frontend"


def completed(client, request):
    response = client.response(request)
    assert response.get("result", {}).get("stopReason") == "end_turn", response


def rejected(fixture, client, session, marker):
    before = fixture.records(session)
    calls = len(fixture.provider.requests)
    response = client.response(client.prompt(session, marker))
    assert response.get("error", {}).get("message") == CONTROL_CONFLICT, response
    after = fixture.records(session)
    assert marker not in json.dumps(after), after
    assert before.keys() == after.keys(), (before, after)
    assert len(fixture.provider.requests) == calls, fixture.provider.requests


def running(fixture, session):
    def find_running():
        return next(
            (
                record
                for record in fixture.records(session, "execution").values()
                if record["phase"] == "running"
            ),
            None,
        )

    return wait_for("script Running record", find_running)


def script_output(fixture, execution_id):
    return b"".join(
        row[0]
        for row in fixture.query(
            "SELECT bytes FROM execution_output WHERE execution_id = ? ORDER BY sequence",
            (execution_id,),
        )
    )


def integrity(fixture):
    fixture.assert_server()
    assert fixture.query("PRAGMA integrity_check") == [("ok",)]
    assert fixture.query("PRAGMA foreign_key_check") == []
    messages = {
        record_id: json.loads(data)
        for record_id, data in fixture.query(
            "SELECT id, data FROM records WHERE kind = 'message'"
        )
    }
    for message in messages.values():
        parent = message["parent_id"]
        assert parent is None or parent in messages, message
        assert not isinstance(message["status"], dict), message
    for session, tip, active, expires_at in fixture.query(
        "SELECT id, tip_id, lease_active, lease_expires_at FROM sessions"
    ):
        assert not active and expires_at == 0, session
        seen = set()
        while tip is not None:
            assert tip in messages and tip not in seen, (session, tip)
            seen.add(tip)
            tip = messages[tip]["parent_id"]
    assert not fixture.provider.errors, fixture.provider.errors
    assert fixture.provider.replies.empty(), "Expected model replies were not used"


def scope(name, *properties):
    return [
        "systemd-run", "--user", "--scope", "--quiet", "--collect",
        "--expand-environment=no", f"--unit={name}", *properties, "--",
    ]


def cgroup(pid):
    return Path(f"/proc/{pid}/cgroup").read_text().strip().removeprefix("0::")


def stopped_launcher_scope(fixture):
    unit = f"kraai-launcher-{os.getpid()}.scope"
    budget = "app-fixture.slice"
    prefix = scope(unit, f"--slice={budget}", "--property=Delegate=yes", "--property=OOMPolicy=continue")
    first = fixture.client("launcher", prefix)
    second = fixture.client("peer", scope(f"kraai-peer-{os.getpid()}.scope"))
    launcher = cgroup(first.process.pid)
    server = cgroup(fixture.server_pid)
    assert launcher.endswith("/" + unit), launcher
    assert Path(launcher).parent.name == budget, launcher
    assert Path(server).parent == Path(launcher).parent, server
    group = Path("/sys/fs/cgroup" + server)
    assert (group.parent / "pids.max").read_text().strip() == "512"
    policy = subprocess.check_output(
        ["systemctl", "--user", "show", "--property=OOMPolicy", "--value", group.name],
        text=True, timeout=HANG_TIMEOUT,
    )
    assert policy.strip() == "continue", policy
    assert server.endswith(".scope") and server not in (launcher, cgroup(second.process.pid)), server
    session = second.session()
    reply = fixture.provider.add(text="uninterrupted", held=True)
    prompt = second.prompt(session, "stay-connected")
    second.streamed(session, reply.text)
    assert fixture.unfinished(session)
    subprocess.run(["systemctl", "--user", "stop", unit], check=True, timeout=HANG_TIMEOUT)
    first.process.wait(timeout=HANG_TIMEOUT)
    fixture.assert_server()
    reply.release.set()
    completed(second, prompt)
    fixture.idle(session)
    assert len(fixture.provider.requests) == 1
    integrity(fixture)
    second.close()
    wait_for("server scope to close", lambda: not group.exists())


def constrained_launcher_scope(fixture):
    unit = f"kraai-limited-{os.getpid()}.scope"
    first = fixture.client("limited", scope(unit, "--property=TasksMax=256"))
    launcher = cgroup(first.process.pid)
    assert launcher.endswith("/" + unit), launcher
    assert cgroup(fixture.server_pid) == launcher
    first.session()
    integrity(fixture)


def unavailable_user_manager(fixture):
    unit = f"kraai-offline-{os.getpid()}.scope"
    prefix = scope(unit) + ["env", "-u", "DBUS_SESSION_BUS_ADDRESS", f"XDG_RUNTIME_DIR={fixture.root}/missing"]
    first = fixture.client("launcher", prefix)
    launcher = cgroup(first.process.pid)
    assert launcher.endswith("/" + unit), launcher
    assert cgroup(fixture.server_pid) == launcher
    first.session()
    integrity(fixture)


def concurrent_clients(fixture):
    first = fixture.client("first")
    second = fixture.client("second")
    shared = first.session()
    second.load(shared)
    assert not fixture.unfinished(shared)
    other = second.session()
    first_reply = fixture.provider.add(text="first-process-partial", held=True)
    first_prompt = first.prompt(shared, "first-process-input")
    first.streamed(shared, first_reply.text)
    second.streamed(shared, first_reply.text)
    rejected(fixture, second, shared, "rejected-shared-input")
    second_reply = fixture.provider.add(text="second-process-partial", held=True)
    second_prompt = second.prompt(other, "second-process-input")
    second.streamed(other, second_reply.text)
    assert fixture.unfinished(shared) and fixture.unfinished(other)
    second_reply.release.set()
    completed(second, second_prompt)
    fixture.idle(other)
    assert fixture.unfinished(shared)
    first_reply.release.set()
    completed(first, first_prompt)
    fixture.idle(shared)
    rejected(fixture, second, shared, "rejected-while-idle")
    first.close()
    assert first.process.returncode == 0, first.process.returncode
    fixture.assert_server()
    fixture.provider.add(text="second-owner-finished")
    completed(second, second.prompt(shared, "second-owner-input"))
    fixture.idle(shared)
    history = json.dumps(fixture.records(shared))
    assert "first-process-input" in history and "second-owner-input" in history, history
    integrity(fixture)


def script_ownership(fixture):
    first = fixture.client("owner")
    second = fixture.client("observer")
    session = first.session()
    second.load(session)
    release_file = fixture.root / "script-release"
    fixture.provider.add(
        script="# timeout=10min permissions=no-sandbox\nprint 'script-started'; "
        f"while not ({json.dumps(str(release_file))} | path exists) {{ sleep 100ms }}; "
        "print 'script-completed'"
    )
    fixture.provider.add(text="script-finished")
    prompt = first.prompt(session, "long-script-input")
    first.approve()
    execution = running(fixture, session)
    wait_for(
        "script started executing",
        lambda: b"script-started" in script_output(fixture, execution["id"]),
    )
    assert fixture.unfinished(session)
    rejected(fixture, second, session, "rejected-during-script")
    release_file.touch()
    completed(first, prompt)
    fixture.idle(session)
    record = fixture.records(session, "execution")[execution["id"]]
    assert record["phase"] == "finished" and record["status"] == "completed", record
    output = script_output(fixture, execution["id"])
    assert b"script-completed" in output, output
    integrity(fixture)


def killed_owner(fixture):
    stop_during_script(fixture, kill_server=False)


def killed_server(fixture):
    stop_during_script(fixture, kill_server=True)


def stop_during_script(fixture, kill_server):
    first = fixture.client("owner")
    session = first.session()
    if not kill_server:
        second = fixture.client("replacement")
        second.load(session)
    runs = fixture.root / "runs.txt"
    fixture.provider.add(
        script="# timeout=20min permissions=no-sandbox\n"
        "'started' | save --append runs.txt; sleep 10min"
    )
    first.prompt(session, "crashed-script-input")
    first.approve()
    execution = running(fixture, session)
    wait_for("script side effect", lambda: runs.exists() and runs.read_text())
    assert fixture.unfinished(session)
    if kill_server:
        fixture.kill_server()
        first.close()
        second = fixture.client("fresh")
        second.load(session)
        expected = "interrupted"
    else:
        first.process.kill()
        first.process.wait(timeout=HANG_TIMEOUT)
        expected = "cancelled"
    fixture.idle(session)
    fixture.assert_server()
    assert len(fixture.provider.requests) == 1, fixture.provider.requests
    record = fixture.records(session, "execution")[execution["id"]]
    assert record["phase"] == "finished" and record["status"] == expected, record
    assert record["result_message_id"] in fixture.records(session), record
    fixture.provider.add(text="crash-recovered")

    def take_over():
        request = second.prompt(session, "crash-takeover-input")
        response = second.response(request)
        if response.get("error", {}).get("message") == CONTROL_CONFLICT:
            return False
        assert response.get("result", {}).get("stopReason") == "end_turn", response
        return True

    wait_for("disconnected owner's session", take_over)
    fixture.idle(session)
    fixture.provider.add(text="recovery-remains-usable")
    completed(second, second.prompt(session, "after-crash-recovery-input"))
    fixture.idle(session)
    recovered = fixture.records(session, "execution")
    assert len(recovered) == 1 and recovered[execution["id"]] == record, recovered
    assert runs.read_text().splitlines() == ["started"]
    assert len(fixture.provider.requests) == 3, fixture.provider.requests
    integrity(fixture)


def paused_owner(fixture):
    first = fixture.client("paused-owner")
    second = fixture.client("observer")
    session = first.session()
    second.load(session)
    reply = fixture.provider.add(text="paused-owner-partial", held=True)
    prompt = first.prompt(session, "paused-owner-input")
    first.streamed(session, reply.text)
    first.process.send_signal(signal.SIGSTOP)
    wait_for(
        "owner stopped",
        lambda: "\nState:\tT" in Path(f"/proc/{first.process.pid}/status").read_text(),
    )
    assert fixture.unfinished(session)
    rejected(fixture, second, session, "rejected-during-pause")
    reply.release.set()
    fixture.idle(session)
    rejected(fixture, second, session, "rejected-after-paused-turn")
    first.process.send_signal(signal.SIGCONT)
    completed(first, prompt)
    fixture.provider.add(text="resumed-owner-next-turn")
    completed(first, first.prompt(session, "resumed-owner-next-input"))
    fixture.idle(session)
    history = json.dumps(fixture.records(session))
    assert reply.text in history and "resumed-owner-next-turn" in history, history
    integrity(fixture)


def main():
    binary = os.path.abspath(sys.argv[1])
    root = Path(tempfile.mkdtemp(prefix="kraai-sessions-"))
    print(f"Testing {binary}; logs in {root}", flush=True)
    for test in (
        concurrent_clients, script_ownership, killed_owner, killed_server, paused_owner,
        stopped_launcher_scope, constrained_launcher_scope, unavailable_user_manager,
    ):
        started_at = time.monotonic()
        print(f"Running {test.__name__}", flush=True)
        name = test.__name__ + ('-$$-${HOME}' if test is stopped_launcher_scope else '')
        fixture = Fixture(binary, root / name)
        try:
            test(fixture)
        except BaseException:
            fixture.logs()
            raise
        finally:
            fixture.close()
        print(
            f"Passed {test.__name__} in {time.monotonic() - started_at:.1f}s",
            flush=True,
        )
    print("All shared-session process tests passed", flush=True)


if __name__ == "__main__":
    main()
