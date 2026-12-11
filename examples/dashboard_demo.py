"""Run the interactive first-thread walkthrough with a private orb and a scripted Codex peer."""

import json
from pathlib import Path
import secrets
import socket
import subprocess
import sys
import tempfile
import time
from uuid import uuid4


ROOT = Path(__file__).resolve().parents[1]


def receive():
    line = sys.stdin.readline()
    if not line:
        raise EOFError
    return json.loads(line)


def emit(**frame):
    print(json.dumps(frame), flush=True)


def scripted_provider():
    init = receive()
    emit(id=init["id"], result={"userAgent": "orbmux-demo"})
    receive()  # initialized notification
    opened = receive()
    thread = opened["params"].get("threadId") or str(uuid4())
    emit(id=opened["id"], result={"thread": {"id": thread}, "model": "demo-model", "reasoningEffort": "high"})
    started = receive()
    turn = str(uuid4())
    scope = {"threadId": thread, "turnId": turn}
    emit(id=started["id"], result={"turn": {"id": turn, "status": "inProgress"}})
    emit(method="thread/tokenUsage/updated", params={**scope,
         "tokenUsage": {"last": {"totalTokens": 32000}, "modelContextWindow": 128000}})
    emit(method="item/agentMessage/delta", params={**scope, "itemId": "intro",
         "delta": "I’ll read the callback test report and submit the result."})
    emit(id="read-report", method="item/commandExecution/requestApproval", params={**scope,
         "itemId": "read", "command": "cat callback-report.txt", "reason": "Read the fixture report"})
    reply = receive()
    if reply["result"]["decision"] == "accept":
        emit(method="item/started", params={**scope, "item": {
            "type": "commandExecution", "id": "read", "command": "Read callback-report.txt"}})
        report = Path("callback-report.txt").read_text().strip()
        emit(id="submit", method="item/tool/call", params={**scope, "tool": "orbmux_submit_result",
             "callId": turn, "arguments": {"text": report}})
        receive()  # durable result receipt
    else:
        emit(method="item/agentMessage/delta", params={**scope, "itemId": "finish",
             "delta": "Skipped reading the report."})
    emit(method="turn/completed", params={"threadId": thread, "turn": {"id": turn, "status": "completed"}})


def demo():
    subprocess.run(["cargo", "build", "--locked", "--quiet", "--target-dir", str(ROOT / "target")],
                   cwd=ROOT, check=True)
    binary = ROOT / "target/debug/orbmux"
    with tempfile.TemporaryDirectory(prefix="orbmux-dashboard-") as tmp:
        directory = Path(tmp)
        work = directory / "checkout"
        work.mkdir()
        (work / "callback-report.txt").write_text("All 4 callback tests passed.\n")
        with socket.socket() as listener:
            listener.bind(("127.0.0.1", 0))
            port = listener.getsockname()[1]
        config = directory / "orb.json"
        config.write_text(json.dumps({
            "thread": "devbox/oauth", "workspace": str(work), "listen": f"127.0.0.1:{port}",
            "control_token": secrets.token_hex(32), "provider": "codex",
            "worker": [sys.executable, str(Path(__file__).resolve()), "--scripted-provider"],
        }))
        config.chmod(0o600)
        cli = [str(binary), "--config", str(config)]
        with (directory / "orb.log").open("w") as log:
            server = subprocess.Popen([*cli, "serve"], stdin=subprocess.DEVNULL, stderr=log)
            try:
                deadline = time.monotonic() + 8
                while subprocess.run([*cli, "list"], capture_output=True).returncode:
                    if server.poll() is not None or time.monotonic() > deadline:
                        raise RuntimeError((directory / "orb.log").read_text() or "Orb startup timed out")
                    time.sleep(0.05)
                subprocess.run([*cli, "rename-thread", "Scratch thread"], check=True)
                subprocess.run([*cli, "park", "Read the callback test report.", "--session", "devbox/oauth",
                                "--name", "OAuth callback"], stdout=subprocess.DEVNULL, check=True)
                subprocess.run([*cli, "dashboard"], check=True)
            finally:
                server.terminate()
                server.wait(timeout=5)


if __name__ == "__main__":
    if sys.argv[1:] == ["--scripted-provider"]:
        try:
            scripted_provider()
        except EOFError:
            pass  # the owning orb closed the transport
    else:
        demo()
