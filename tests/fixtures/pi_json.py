#!/usr/bin/env python3
"""Pi print and RPC modes used by the terminal tests."""
import argparse
import json
from pathlib import Path
import sys
import uuid


args = argparse.ArgumentParser()
args.add_argument("--mode", choices=["json", "rpc"], required=True)
args.add_argument("--print", action="store_true")
args.add_argument("--no-session", action="store_true")
args.add_argument("--session")
args.add_argument("--model")
options = args.parse_args()
session = options.session or str(uuid.uuid4())


def emit(kind, **fields):
    print(json.dumps({"type": kind, **fields}), flush=True)


if options.mode == "rpc":
    for line in sys.stdin:
        request = json.loads(line)
        kind = request["type"]
        if kind == "get_state":
            data = {"sessionId": session, "sessionFile": str(Path(session + ".jsonl").resolve()),
                    "model": {"id": "pi-default"},
                    "thinkingLevel": "medium", "isStreaming": False}
        elif kind == "get_commands":
            if options.no_session:
                with Path("pi-lookups").open("a") as log:
                    print(options.model or "default", file=log)
                if Path("pi-discovery-fails").exists():
                    emit("response", id=request["id"], command=kind, success=False, error="Discovery failed")
                    continue
            data = {"commands": [{"name": "workspace-check", "description": "Check the workspace",
                                  "source": "extension"},
                                 {"name": "skill:report", "description": "Write a report",
                                  "source": "skill"}]}
            if Path("pi-extra-command").exists():
                data["commands"].append({"name": "extra-command", "description": "New workspace extension"})
        elif kind == "prompt" and request["message"] == "/skill:report":
            assert not options.no_session
            Path(session + ".jsonl").touch()
            emit("agent_start")
            emit("message_update", assistantMessageEvent={"type": "text_delta", "delta": "Skill output"})
            emit("agent_end", willRetry=False)
            emit("agent_settled", aborted=False)
            data = {"disposition": "started"}
        elif kind == "compact":
            assert not options.no_session and request["customInstructions"] == "keep notes"
            data = {"summary": "Kept notes"}
        elif kind == "prompt":
            assert not options.no_session
            assert request["message"] == "/workspace-check release notes"
            emit("extension_ui_request", id="pick", method="select", title="Choose a branch",
                 options=["main", "/dev"])
            assert json.loads(sys.stdin.readline()) == {
                "type": "extension_ui_response", "id": "pick", "value": "/dev"}
            emit("extension_ui_request", id="note", method="notify",
                 message=f"Checked /dev in {session}")
            data = {"disposition": "handled"}
        else:
            raise AssertionError(request)
        emit("response", id=request["id"], command=kind, success=True, data=data)
    sys.exit(0)

assert options.print
prompt = sys.stdin.read()
with Path("pi-calls").open("a") as log:
    print(json.dumps({"prompt": prompt, "resume": options.session, "model": options.model}), file=log)

emit("session", id=session)
emit("agent_start")
emit("message_update", assistantMessageEvent={"type": "text_delta", "delta": "Pi reply"})
emit("message_end", message={
    "role": "assistant", "content": [{"type": "text", "text": "Pi reply to " + prompt}],
    "model": options.model or "pi-default", "usage": {"totalTokens": 27}, "stopReason": "stop",
})
emit("agent_end", willRetry=False)
emit("agent_settled", aborted=False)
