"""A command worker whose streaming and exit are controlled by the test."""
import json
import subprocess
import sys
import time
from pathlib import Path

root = Path(sys.argv[1])
if sys.argv[2:] == ["hold-pipes"]:
    deadline = time.monotonic() + 12
    while root.exists() and time.monotonic() < deadline:
        if (root / "release-pipes").exists():
            (root / "pipes-released").touch()
            break
        time.sleep(0.01)
    sys.exit(0)

request = json.load(sys.stdin)
with (root / "launches").open("a") as launches:
    print(json.dumps([request["thread"], request["input"]["text"], str(Path.cwd())]), file=launches)


def emit(event, **fields):
    print(json.dumps({"event": event, **fields}), flush=True)


if request["input"]["text"] in ("Open command session", "Resume command session"):
    identity = "command-session-id"
    if request["input"]["text"] == "Open command session":
        assert "provider_thread_id" not in request
        emit("started", provider="Scripted", provider_thread_id=identity)
    else:
        assert request["provider_thread_id"] == identity
    emit("completed")
    sys.exit(0)

if request["input"]["text"] == "Stall after completion":
    emit("text_delta", text="Done")
    emit("completed")
    emit("readings", context_used=89)
    time.sleep(30)
    sys.exit(0)

if request["input"]["text"] == "Leave inherited pipes open":
    subprocess.Popen([sys.executable, __file__, str(root), "hold-pipes"], start_new_session=True)
    emit("text_delta", text="Last reply")
    emit("completed")
    emit("readings", context_used=19)
    sys.exit(0)

if request["input"]["text"] in ("Crash mid-turn", "Close mid-turn"):
    emit("text_delta", text="Before exit")
    emit("request", kind="approval", id=12, text="Continue?")
    print("Transport closed while reading reply", file=sys.stderr)
    # This tool inherits our stdout/stderr. The orb must still observe the
    # provider exit promptly, drain the last frames, and finish the turn.
    subprocess.Popen([sys.executable, "-c", "import time; time.sleep(30)"])
    sys.exit(1 if request["input"]["text"] == "Crash mid-turn" else 0)

emit("started", provider="Scripted")
emit("readings", model="model-A", effort="high", context_used=32000, context_limit=128000, context_percent=25)
emit("text_delta", text="First ")
emit("request", kind="approval", id=7, text="Proceed?")
emit("request", kind="question", id="7", text="Which fixture?")
emit("text_delta", text="part")
emit("activity", text="Checking fixtures")
for _ in range(500):
    if (root / "finish").exists():
        break
    time.sleep(0.02)
else:
    sys.exit("fixture timed out")

emit("request_resolved", id=7)
emit("readings", context_used=0, context_percent=0)
emit("failed", error={"message": "Provider disconnected", "code": 503, "data": {"retry": False}})
