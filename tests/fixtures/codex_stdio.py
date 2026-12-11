"""Scripted Codex App Server. All I/O uses the app-server stdio envelope."""

import json
import os
from pathlib import Path
import subprocess
import sys
import time


def receive():
    line = sys.stdin.readline()
    if not line:
        raise EOFError
    return json.loads(line)


def turn_response(thread, turn):
    frame = receive()
    while frame.get("method") == "turn/steer":
        params = frame["params"]
        assert params["threadId"] == thread and params["expectedTurnId"] == turn
        assert params["input"] and all(item["type"] == "text" for item in params["input"])
        result(frame, {"turnId": turn})
        frame = receive()
    return frame


def send(frame):
    print(json.dumps(frame), flush=True)


def result(request, payload):
    send({"id": request["id"], "result": payload})


def notify(method, **params):
    send({"method": method, "params": params})


def handshake():
    request = receive()
    assert request["method"] == "initialize"
    assert request["params"]["clientInfo"]["name"] == "orbmux"
    assert request["params"]["capabilities"]["experimentalApi"]
    assert request["params"]["capabilities"]["requiredHumanApproval"]
    result(request, {"userAgent": "scripted"})
    assert receive()["method"] == "initialized"


def transport():
    first, second = receive(), receive()
    assert first["method"] == "thread/start" and first["params"]["cwd"] == os.getcwd()
    assert second["method"] == "thread/resume"
    frame = json.dumps({"method": "item/agentMessage/delta", "params": {"delta": "split ✓"}},
                       ensure_ascii=False).encode() + b"\n"
    cut = frame.index("✓".encode()) + 1
    sys.stdout.buffer.write(frame[:cut])
    sys.stdout.buffer.flush()
    time.sleep(0.02)
    sys.stdout.buffer.write(frame[cut:])
    sys.stdout.buffer.flush()
    send({"method": "item/commandExecution/requestApproval", "id": first["id"], "params": {}})
    result(second, {"thread": {"id": "saved"}})
    assert receive() == {"id": first["id"], "result": {"decision": "decline"}}
    result(first, {"thread": {"id": "new"}})
    start = receive()
    assert start["method"] == "turn/start" and start["params"]["threadId"] == "new"
    result(start, {"turn": {"id": "turn-one"}})
    send({"id": "not-supported", "method": "unknown/request", "params": {}})
    assert receive()["error"]["code"] == -32601
    notify("turn/completed", threadId="new", turn={"id": "turn-one", "status": "completed"})
    follow_up = receive()
    assert follow_up["method"] == "turn/start" and follow_up["params"]["threadId"] == "new"
    result(follow_up, {"turn": {"id": "turn-two"}})
    notify("turn/completed", threadId="new", turn={"id": "turn-two", "status": "failed"})
    bad = receive()
    send({"id": bad["id"], "error": {"code": -32601, "message": "unknown method"}})
    assert [receive()["method"], receive()["method"]] == ["exit-a", "exit-b"]


THREAD = "codex-thread-id"


def log(method):
    with Path("calls").open("a") as out:
        print(method, file=out)


def usage(turn, **counts):
    notify("thread/tokenUsage/updated", threadId=THREAD, turnId=turn,
           tokenUsage={"total": {"totalTokens": 950000}, **counts})


def wait_step(n, timeout=8):
    deadline = time.monotonic() + timeout
    while not Path(f"step-{n}").exists():
        assert time.monotonic() < deadline, f"timed out at reading {n}"
        time.sleep(0.01)


def run_turn(request):
    log("turn/start")
    params = request["params"]
    assert params["threadId"] == THREAD and params["input"]
    prompt = params["input"][0]["text"]
    turn = "codex-" + prompt
    scope = {"threadId": THREAD, "turnId": turn}

    def delta(text):
        notify("item/agentMessage/delta", **scope, itemId="message", delta=text)

    def ask(method, request_id, **kwargs):
        send({"method": method, "id": request_id, "params": {**scope, **kwargs}})

    def complete(status="completed", error=None, items=()):
        notify("turn/completed", threadId=THREAD,
               turn={"id": turn, "status": status, "error": error, "items": items})

    notify("turn/started", threadId=THREAD, turn={"id": turn, "status": "inProgress"})
    delta("First ")
    result(request, {"turn": {"id": turn, "status": "inProgress"}})
    if prompt == "Interactions":
        notify("item/started", **scope, item={"type": "commandExecution", "id": "cmd", "command": "pwd"})
        ask("item/tool/requestUserInput", "7", itemId="questions", questions=[
            {"id": "branch", "question": "Which branch?", "options": [{"label": "main", "description": "Default"}]},
            {"id": "suite", "question": "Which suite?", "options": None}])
        for _ in range(2):  # Pending human approvals can be replayed by the server.
            ask("item/commandExecution/requestApproval", 7, kind="humanCommand", itemId="cmd",
                command="pwd", reason="Check directory", startedAtMs=42,
                availableDecisions=["accept", "decline"])
        ask("item/fileChange/requestApproval", "file", itemId="patch", reason="Apply docs change")
        ask("item/fileChange/requestApproval", "stale", turnId="old", reason="Stale approval")
        stale = turn_response(THREAD, turn)
        assert stale["id"] == "stale" and stale["error"]["code"] == -32602
        delta("stream")
        notify("item/agentMessage/delta", threadId=THREAD, turnId="old", itemId="other", delta="WRONG")
        notify("turn/completed", threadId="another-thread", turn={"id": turn, "status": "failed"})
        for expected in [
            {"id": 7, "result": {"decision": "accept"}},
            {"id": "7", "result": {"answers": {"branch": {"answers": ["main"]}, "suite": {"answers": ["unit"]}}}},
            {"id": "file", "result": {"decision": "decline"}},
        ]:
            assert turn_response(THREAD, turn) == expected
            notify("serverRequest/resolved", threadId=THREAD, requestId=expected["id"])
        ask("item/commandExecution/requestApproval", 7, itemId="different", command="date")
        replay = turn_response(THREAD, turn)
        assert replay["id"] == 7 and replay["error"]["code"] == -32602
        ask("unsupported/method", "unknown", itemId="unknown")
        rejected = turn_response(THREAD, turn)
        assert rejected["id"] == "unknown" and rejected["error"]["code"] == -32601
        complete()
    elif prompt == "Report effort":
        delta("Running with " + params["effort"] + " effort")
        complete()
    elif prompt == "Plan this change":
        settings = params["collaborationMode"]
        assert settings["mode"] == "plan" and settings["settings"]["model"] == "model-A"
        assert settings["settings"]["developer_instructions"] is None
        assert params["serviceTier"] == "priority"
        item = {"type": "plan", "id": "plan", "text": "Test the change first"}
        notify("item/plan/delta", **scope, itemId="plan", delta="Test the ")
        notify("item/completed", **scope, item=item)
        complete(items=[item])
    elif prompt == "$lint check this":
        assert params["input"][-1] == {"type": "skill", "name": "lint", "path": "/skills/lint/SKILL.md"}
        assert params["collaborationMode"]["mode"] == "default"
        assert "serviceTier" in params and params["serviceTier"] is None
        delta("Used the lint skill")
        complete()
    elif prompt == "Follow up":
        complete("failed", {"message": "Fixture failure", "additionalDetails": "provider details"})
    elif prompt == "Inspect the callback":
        delta("Tracing the callback")
        usage(turn, last={"totalTokens": 32000}, modelContextWindow=128000)
        wait_step("inspection", timeout=30)
        notify("item/completed", **scope, item={"type": "contextCompaction", "id": "compact"})
        usage(turn, last={"totalTokens": 16000}, modelContextWindow=128000)
        delta("\nCallback route found")
        complete()
    elif prompt == "Run the callback check":
        delta("Preparing the check")
        wait_step("approval", timeout=30)
        ask("item/commandExecution/requestApproval", "callback-check", itemId="check",
            command="test -f callback", reason="Run the callback check")
        assert turn_response(THREAD, turn) == {"id": "callback-check", "result": {"decision": "accept"}}
        delta("\nStarted the callback check")
        wait_step("failure", timeout=30)
        complete("failed", {"message": "Callback check failed"})
    elif prompt == "Message snapshots":
        first = {"type": "agentMessage", "id": "message", "text": "First reply ✓."}
        notify("item/completed", **scope, item=first)
        notify("item/completed", **scope, item=first)
        delta("late replay")
        final = {"type": "agentMessage", "id": "final", "text": "Final reply."}
        notify("item/agentMessage/delta", **scope, itemId="final", delta="Draft reply.")
        snapshot_only = {"type": "agentMessage", "id": "unstreamed", "text": "One more."}
        notify("turn/completed", threadId=THREAD, turn={"id": "older", "status": "completed",
               "items": [{"type": "agentMessage", "id": "foreign", "text": "Wrong turn"}]})
        complete(items=[first, final, snapshot_only])
    elif prompt == "Interrupted snapshot":
        complete("interrupted", {"message": "Stopped"}, items=[
            {"type": "agentMessage", "id": "message", "text": "First fragment"}])
    elif prompt.startswith("Ask from an older session\n"):
        marker = next(line for line in prompt.splitlines() if line.startswith('{') and '"orbmux_send_peer"' in line)
        envelope = json.loads(marker)
        envelope["message"] = {"to":"devbox/main","kind":"question","text":"Which test failed?"}
        complete(items=[{"type":"agentMessage","id":"final","phase":"final_answer","text":json.dumps(envelope)}])
    elif prompt.startswith("Ask the paired tester\n"):
        assert "devbox/main" in prompt
        for rpc_id in [41, 42]:
            ask("item/tool/call", rpc_id, tool="orbmux_send_peer", callId="ask-once",
                arguments={"to":"devbox/main","kind":"question","text":"Which test failed?"})
            response = turn_response(THREAD, turn)["result"]
            assert response["success"], response
            if rpc_id == 41:
                original = response
            else:
                assert response == original
        ask("item/commandExecution/requestApproval", "publish", command="publish")
        assert turn_response(THREAD, turn) == {"id":"publish","result":{"decision":"accept"}}
        complete()
    elif prompt.startswith("Finding from paired thread devbox/main:\nThe callback test failed."):
        delta("Finding recorded.")
        complete()
    elif prompt == "Permission scope":
        ask("item/tool/requestUserInput", -4, questions=[{"id": "suite", "question": "Which suite?"}])
        ask("item/commandExecution/requestApproval", "withdrawn", command="pwd")
        notify("serverRequest/resolved", threadId=THREAD, requestId="withdrawn")
        permissions = {"network": {"enabled": True}, "fileSystem": None}
        for grant in ["allow", "deny"]:
            ask("item/permissions/requestApproval", grant, permissions=permissions)
        ask("item/commandExecution/requestApproval", "decline-only", itemId="cmd", command="pwd",
            availableDecisions=["decline"])
        delta("ready")
        assert turn_response(THREAD, turn) == {"id": -4, "result": {"answers": {"suite": {"answers": ["unit"]}}}}
        assert turn_response(THREAD, turn) == {"id": "allow", "result": {"permissions": {"network": {"enabled": True}}, "scope": "turn"}}
        assert turn_response(THREAD, turn) == {"id": "deny", "result": {"permissions": {}, "scope": "turn"}}
        assert turn_response(THREAD, turn) == {"id": "decline-only", "result": {"decision": "decline"}}
        complete()
    elif prompt == "Stream and review":
        delta("\n" + "\n".join(f"Stream line {i:02}" for i in range(60)))
        wait_step("stream")
        delta("\n" + "\n".join(f"More output {i:02}" for i in range(60)))
        usage(turn, last={"totalTokens": 32000}, modelContextWindow=128000)
        wait_step("review")
        for version in (1, 2):
            ask("item/tool/call", version, tool="orbmux_submit_result",
                callId=f"version-{version}", arguments={"text": f"Review version {version}"})
            assert turn_response(THREAD, turn)["result"]["success"]
        ask("item/commandExecution/requestApproval", "review-check", command="pwd")
        assert turn_response(THREAD, turn) == {"id": "review-check", "result": {"decision": "accept"}}
        delta("\n" + "\n".join(f"After submission {i:02}" for i in range(60)))
        complete()
    elif prompt == "Readings":
        usage(turn, last={"totalTokens": 32000}, modelContextWindow=128000)
        wait_step(1)
        notify("item/completed", **scope, item={"type": "contextCompaction", "id": "compact"})
        wait_step("compacted")
        usage(turn, last={"totalTokens": 8000})
        wait_step(2)
        notify("model/rerouted", **scope, fromModel="model-A", toModel="model-B", reason="highRiskCyberActivity")
        wait_step(3)
        notify("thread/settings/updated", threadId=THREAD, threadSettings={"effort": "medium"})
        usage(turn, last={"totalTokens": 0}, modelContextWindow=None)
        wait_step(4)
        usage(turn, modelContextWindow=64000)
        complete()
        usage(turn, last={"totalTokens": 1})
    elif prompt in ("Submit", "Submit the callback report"):
        if prompt == "Submit the callback report":
            delta("Preparing the report")
            wait_step("submission", timeout=30)

        def submit(request_id, call_id, text):
            ask("item/tool/call", request_id, tool="orbmux_submit_result", namespace=None,
                callId=call_id, arguments={"text": text})
            reply = turn_response(THREAD, turn)
            assert reply["id"] == request_id
            return reply["result"]

        first = submit("tool-1", "stable-call", "Tested result")
        assert first["success"] and submit(17, "stable-call", "Tested result") == first
        assert not submit("conflict", "stable-call", "Different result")["success"]
        revised = submit("tool-2", "revision", "Revised result")
        assert revised["success"] and submit("replay", "stable-call", "Tested result") == first
        receipts = [reply["contentItems"][0]["text"] for reply in [first, revised]]
        Path("receipts").write_text(json.dumps(receipts))
        complete()
    elif prompt == "Interrupt":
        complete("interrupted", {"message": "Operator stopped turn"})
    elif prompt == "Crash":
        ask("item/fileChange/requestApproval", 1, itemId="edit", reason="Edit file")
        sys.exit(13)
    elif prompt == "Crash with orphaned stdout":
        # The helper keeps stdout open until the orb disconnects its stdin.
        subprocess.Popen([sys.executable, "-c", "import sys; sys.stdin.read()"], start_new_session=True)
        sys.exit(13)
    elif prompt == "Retry and recover":
        notify("error", **scope, willRetry=True, error={"message": "Connection retry"})
        delta("recovered")
        complete()
    elif prompt == "Flush on shutdown":
        complete()
        assert not sys.stdin.read()
        os.close(1)
        time.sleep(0.3)
        Path("flushed").write_text(THREAD)
        sys.exit(0)
    elif prompt == "Fatal disconnect":
        notify("error", **scope, willRetry=False,
               error={"message": "Provider stopped", "additionalDetails": "terminal diagnostic"})
        notify("error", threadId=THREAD, turnId="old", willRetry=False,
               error={"message": "Wrong turn"})
        sys.exit(13)
    else:
        raise AssertionError(prompt)


def provider():
    with Path("processes").open("a") as out:
        print(os.getpid(), file=out)
    request = receive()
    log(request["method"])
    if request["method"] == "model/list":
        while Path("hold-model-list").exists():
            time.sleep(0.02)
        result(request, {"data": [
            {"id": "model-A", "model": "model-A", "isDefault": True,
             "serviceTiers": [{"id":"priority", "name":"Fast"}],
             "defaultReasoningEffort": "high", "supportedReasoningEfforts": [
                 {"reasoningEffort": v} for v in ["low", "medium", "high"]]},
        ], "nextCursor": "next-model"})
        request = receive()
        assert request["method"] == "model/list" and request["params"]["cursor"] == "next-model"
        result(request, {"data": [
            {"id": "model-B", "model": "model-B", "isDefault": False,
             "defaultReasoningEffort": "low", "supportedReasoningEfforts": [{"reasoningEffort":"low"}]},
        ], "nextCursor": None})
        request = receive()
        assert request["method"] == "config/read"
        log("config/read")
        result(request, {"config": {"model": "model-A"}})
        return
    if request["method"] == "config/read":
        while Path("hold-config-read").exists():
            time.sleep(0.02)
        result(request, {"config": {"model": "model-A"}})
        return
    if request["method"] == "skills/list":
        list_skills(request)
        return
    if request["method"] == "app/installed":
        result(request, {"apps": [{"id": "test-app", "runtimeName": "Test app", "enabled": True, "callable": True}]})
        return
    if request["method"] == "plugin/installed":
        assert request["params"]["cwds"] == [os.getcwd()]
        result(request, {"marketplaces": [{"plugins": [{"name": "Fixture plugin", "installed": True, "enabled": True}]}]})
        return
    if request["method"] == "mcpServerStatus/list":
        result(request, {"data": [{"name": "one", "tools": {"tool-a": {}}}], "nextCursor": "page2"})
        request = receive()
        assert request["method"] == "mcpServerStatus/list" and request["params"]["cursor"] == "page2"
        result(request, {"data": [{"name": "two", "tools": {"tool-b": {}}}], "nextCursor": None})
        return
    assert request["params"]["cwd"] == os.getcwd()
    if request["method"] == "thread/start":
        assert not Path("thread-id").exists()
        tools = request["params"]["dynamicTools"]
        assert any(t["name"] == "orbmux_submit_result" for t in tools)
        Path("thread-id").write_text(THREAD)
    else:
        assert request["method"] == "thread/resume"
        assert request["params"]["threadId"] == Path("thread-id").read_text()
    readings = ({"model": "local-model"} if sys.argv[1:] == ["model-only"]
                else {"model": "model-A", "reasoningEffort": "high"})
    if "model" in request["params"]:
        readings["model"] = request["params"]["model"]
    if "config" in request["params"]:
        readings["reasoningEffort"] = request["params"]["config"]["model_reasoning_effort"]
    result(request, {"thread": {"id": THREAD}, **readings})
    while True:
        request = receive()
        if request["method"] == "turn/steer":
            send({"id": request["id"], "error": {"code": -32602, "message": "Turn completed"}})
            continue
        if request["method"] == "skills/list":
            list_skills(request)
            continue
        if request["method"] in ("review/start", "thread/compact/start"):
            method = request["method"]
            log(method)
            assert request["params"]["threadId"] == THREAD
            turn = {"id": "action", "status": "inProgress"}
            scope = {"threadId": THREAD, "turnId": "action"}
            if method == "review/start":
                assert request["params"]["target"] == {"type": "baseBranch", "branch": "main"}
                assert request["params"]["delivery"] == "inline"
                item = {"type": "exitedReviewMode", "id": "review", "review": "Reviewer findings"}
                result(request, {"turn": turn, "reviewThreadId": THREAD})
            else:
                # Exercise a notification delivered before the acknowledgment.
                notify("turn/started", threadId=THREAD, turn=turn)
                result(request, {})
                item = {"type": "contextCompaction", "id": "context"}
            notify("item/completed", **scope, item=item)
            notify("turn/completed", threadId=THREAD, turn={**turn, "status": "completed", "items": [item]})
            continue
        assert request["method"] == "turn/start"
        run_turn(request)


def list_skills(request):
    assert request["params"]["cwds"] == [os.getcwd()]
    result(request, {"data": [{"skills": [
        {"name": name, "path": f"/skills/{name}/SKILL.md", "description": "Lint a file", "enabled": enabled}
        for name, enabled in [("lint", True), ("disabled", False)]
    ]}]})


if __name__ == "__main__":
    handshake()
    if sys.argv[1:] == ["transport"]:
        transport()
    else:
        try:
            provider()
        except EOFError:
            pass
