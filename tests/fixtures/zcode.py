#!/usr/bin/env python3
"""A ZCode CLI and app-server fixture; each invocation has a fresh process."""
import argparse
import json
import os
from pathlib import Path
import sys


def emit(value):
    print(json.dumps(value), flush=True)


def record(value):
    with Path("zcode-calls").open("a") as log:
        log.write(json.dumps(value) + "\n")


SESSION = "zc-fixture"


def headless():
    parser = argparse.ArgumentParser()
    parser.add_argument("--mode", required=True, choices=["build"])
    parser.add_argument("--output-format", required=True, choices=["stream-json"])
    parser.add_argument("--cwd", required=True)
    parser.add_argument("--prompt", required=True)
    parser.add_argument("--resume")
    args = parser.parse_args()
    assert Path(args.cwd).resolve() == Path.cwd() and not args.prompt.lstrip().startswith("/")
    assert args.resume in (None, SESSION)
    record({"prompt": args.prompt, "resume": args.resume})
    session = "wrong" if args.prompt == "Mismatch" else SESSION

    def event(event_type, **payload):
        emit({"type": event_type, "sessionId": session, "payload": payload})

    event("turn.started", input=args.prompt)
    event("session.updated", providerId="test", modelId="glm")
    event("model.streaming", kind="reasoning_delta", delta="reasoning")
    event("model.streaming", kind="text_delta", delta="Partial")
    if args.prompt == "Crash":
        print("local test provider failed", file=sys.stderr)
        sys.exit(3)
    response = "Partial answer"
    event("turn.completed", resultType="success", response=response)
    emit({"type": "result", "sessionId": session, "response": response,
          "projection": {"status": "idle", "contextUsed": 4, "contextWindow": 1000}})


def native():
    assert sys.argv[1:] == ["app-server", "--stdio"]
    model = {"providerId": "test", "modelId": "default"}
    turn = "provider-turn"
    seq = 4
    workspace = {"workspacePath": os.getcwd(), "workspaceKey": os.getcwd()}

    def read():
        return json.loads(sys.stdin.readline())

    def respond(id_, value):
        emit({"id": id_, "result": value})

    def reverse(id_, method, **params):
        emit({"id": id_, "method": method, "params": params})

    def event(event_type, **payload):
        nonlocal seq
        seq += 1
        emit({"method": "session/event", "params": {"type": event_type, "sessionId": SESSION,
              "turnId": turn, "seq": seq, "payload": payload}})

    def snapshot():
        return {"session": {"sessionId": SESSION, "workspace": workspace},
                "settings": {"model": {"current": model}, "thoughtLevel": {"current": "high"}},
                "runtime": {"contextUsage": {"used": 3, "size": 700}}}

    request = read()
    method = request["method"]
    assert method in ("session/create", "session/resume")
    params = request["params"]
    assert params["workspace"] == workspace
    if method == "session/resume":
        assert params["sessionId"] == SESSION
    record(method)
    reverse(1, "session/requestRuntimePreferences", sessionId=SESSION)
    assert read()["result"]["nativeSearchEnhancementsEnabled"] is True
    respond(request["id"], snapshot())

    request = read()
    assert request["method"] == "session/setModel"
    assert request["params"]["persistAsWorkspaceLastUsed"] is False
    model = request["params"]["model"]
    assert model == {"providerId": "test", "modelId": "selected"}
    respond(request["id"], snapshot())
    request = read()
    assert request["method"] == "session/subscribe" and request["params"]["deliveryKind"] == "desktop-continuous"
    respond(request["id"], {"sessionId": SESSION, "eventSeq": seq, "events": []})
    request = read()
    assert request["method"] == "session/send" and request["params"]["sessionId"] == SESSION
    text = request["params"]["content"]
    input_id = request["params"]["inputId"]
    # A previous turn's terminal record can be visible on a resumed session.
    event("turn.completed", inputId="previous", resultType="success", response="stale")
    event("turn.started", inputId=input_id)
    event("model.streaming", kind="text_delta", delta="Partial")
    respond(request["id"], {"sessionId": SESSION, "accepted": True, "stateRevision": 3})
    if text == "Fail":
        event("turn.failed", error={"message": "provider failure", "code": "native_error"})
    else:
        reverse("7", "interaction/requestPermission", requestId="permission", sessionId=SESSION,
                turnId=turn, toolName="Write", input={"path": "notes"}, reason="Update notes",
                options=[{"kind": "allow_always", "response": {"decision": "allow", "permissionUpdates": [{}]}},
                         {"kind": "allow_once", "response": {"decision": "allow", "reason": "one call"}},
                         {"kind": "deny", "response": {"decision": "deny"}}])
        assert read() == {"id": "7", "result": {"decision": "allow", "reason": "one call"}}
        reverse(7, "interaction/requestUserInput", requestId="question", sessionId=SESSION,
                turnId=turn, questions=[{"question": "Which suite?", "options": [{"label": "unit"}]}])
        assert read() == {"id": 7, "result": {"action": "accept", "content": {"answers": {"Which suite?": "unit"}}}}
        event("turn.completed", resultType="success", inputId=input_id, response="Partial answer")
    request = read()
    assert request["method"] == "session/read" and request["params"]["messageLimit"] == 1
    final = snapshot()
    final["runtime"]["contextUsage"]["used"] = 17
    respond(request["id"], final)
    assert not sys.stdin.read()


if __name__ == "__main__":
    if sys.argv[1:2] == ["app-server"]:
        native()
    else:
        headless()
