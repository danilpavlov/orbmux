"""Submit command-worker results and let the test control a live approval."""
import json
import sys
import time
from pathlib import Path


def emit(**fields):
    print(json.dumps(fields), flush=True)


def wait_for(name):
    deadline = time.monotonic() + 10
    while not Path(name).exists():
        if time.monotonic() >= deadline:
            sys.exit(f"Timed out waiting for {name}")
        time.sleep(0.02)


request = json.load(sys.stdin)
prompt = request["input"]["text"]
if request["input"]["source"] == "autopilot":
    prompt = request["autopilot"]["goal"]
if prompt == "Revise the submission":
    emit(event="submitted", key="v1", text="First")
    emit(event="submitted", key="v1", text="First")
    wait_for("revise")
    emit(event="submitted", key="v2", text="Revised")
    emit(event="submitted", key="v1", text="First")
    emit(event="completed")
elif prompt == "Submit during approval":
    emit(event="request", kind="approval", id=7, text="Apply the fix?")
    emit(event="submitted", key="fix", text="Fix is ready")
    wait_for("resolve")
    emit(event="request_resolved", id=7)
    wait_for("finish")
    emit(event="completed")
elif prompt in ("Ask for input", "unit"):
    emit(outcome="needs_human", text="Which suite?" if prompt == "Ask for input" else "Which branch?")
else:
    emit(outcome="done", text=f"Checks passed for {prompt}")
