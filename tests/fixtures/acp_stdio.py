"""Strict, line-framed ACP v1 agent. Each invocation handles one prompt turn."""
import json
import os
from pathlib import Path
import sys
import time
import uuid


MODE = sys.argv[1]


def send(**fields):
    print(json.dumps({"jsonrpc": "2.0", **fields}, ensure_ascii=False), flush=True)


def receive():
    line = sys.stdin.readline()
    assert line, "client disconnected"
    frame = json.loads(line)
    assert frame["jsonrpc"] == "2.0", frame
    if MODE != "smoke":
        with Path("acp-in.jsonl").open("a") as out:
            print(line.rstrip(), file=out)
    return frame


def request(method):
    frame = receive()
    assert frame["method"] == method, frame
    return frame


def update(session, kind, **fields):
    send(method="session/update",
         params={"sessionId": session, "update": {"sessionUpdate": kind, **fields}})


def chunk(session, text):
    update(session, "agent_message_chunk", content={"type": "text", "text": text})


def config_options(current):
    return [{"id": "provider-model", "type": "select", "category": "model", "name": "Model",
             "currentValue": current, "options": [
                 {"group": "local", "name": "Local", "options": [
                     {"value": "original", "name": "Original"},
                     {"value": "selected", "name": "Selected"}]}]}]


def permission(session, request_id, options):
    send(id=request_id, method="session/request_permission", params={
        "sessionId": session, "toolCall": {"toolCallId": "read-fixture"},
        "options": [{"kind": kind, "optionId": option, "name": name}
                    for kind, option, name in options]})


def interact(session, prompt_id):
    chunk(session, "Beginning ")
    chunk("foreign-session", "wrong reply")
    update(session, "user_message_chunk", content={"type": "text", "text": "echoed input"})
    update(session, "agent_thought_chunk", content={"type": "text", "text": "fixture thought"})
    update(session, "tool_call", toolCallId="read-fixture", title="Read fixture.txt",
           rawInput={"path": "docs/fixture.txt"}, status="pending")
    update(session, "tool_call_update", toolCallId="read-fixture", status="completed")
    update(session, "usage_update", used=24, size=100)
    permission("foreign-session", "foreign", [])
    assert receive()["error"]["code"] == -32602
    send(id="unknown", method="fs/write_text_file", params={"sessionId": session})
    assert receive()["error"]["code"] == -32601
    options = [("allow_always", "permanent", "Always allow reading files"),
               ("reject_always", "ban", "Always reject reading files"),
               ("allow_once", "single", "Allow reading fixture.txt once"),
               ("reject_once", "no", "Reject reading fixture.txt once")]
    # Permission IDs collide with the active outbound request in both forms.
    permission(session, prompt_id, options)
    assert receive() == {"jsonrpc": "2.0", "id": prompt_id, "result": {
        "outcome": {"outcome": "selected", "optionId": "single"}}}
    permission(session, str(prompt_id), options)
    assert receive() == {"jsonrpc": "2.0", "id": str(prompt_id), "result": {
        "outcome": {"outcome": "selected", "optionId": "no"}}}
    permission(session, "remember-only", options[:2])
    assert receive() == {"jsonrpc": "2.0", "id": "remember-only", "result": {
        "outcome": {"outcome": "cancelled"}}}
    permission(session, "withdrawn", options)
    send(method="$/cancel_request", params={"requestId": "withdrawn"})
    assert receive() == {"jsonrpc": "2.0", "id": "withdrawn", "result": {
        "outcome": {"outcome": "cancelled"}}}
    chunk(session, "and end ✓")


def main():
    init = request("initialize")
    assert init["params"]["protocolVersion"] == 1
    assert init["params"]["clientInfo"]["name"] == "orbmux"
    assert not init["params"]["clientCapabilities"].get("terminal")
    if MODE == "muse":
        assert os.environ["MUSE_EXPERIMENTAL_ACP"] == "on"
    caps = {"sessionCapabilities": {"resume": {}}}
    if MODE == "load":
        caps = {"loadSession": True}
    if MODE == "stateless":
        caps = {}
    auth = [{"id": "interactive", "name": "Interactive login"}]
    if MODE in ("grok", "grok-key"):
        auth.append({"id": "cached_token", "name": "Cached token"})
    if MODE == "grok-key":
        auth.append({"id": "xai.api_key", "name": "API key"})
    if MODE == "agy-key":
        auth.append({"id": "gemini-api-key", "name": "Gemini API key"})
    send(id=init["id"], result={"protocolVersion": 1 if MODE != "version" else 2,
                               "agentCapabilities": caps, "authMethods": auth})
    if MODE == "version":
        assert sys.stdin.read() == ""
        return
    if MODE in ("grok", "grok-key"):
        expected = "xai.api_key" if MODE == "grok-key" else "cached_token"
        authenticate = request("authenticate")
        assert authenticate["params"] == {"methodId": expected, "_meta": {"headless": True}}
        send(id=authenticate["id"], result={})
    opened = receive()
    method, params = opened["method"], opened["params"]
    if MODE == "agy-key":
        send(id=opened["id"], error={"code": -32000, "message": "Authentication required"})
        authenticate = request("authenticate")
        assert authenticate["params"] == {"methodId": "gemini-api-key"}
        send(id=authenticate["id"], result={})
        opened = request(method)
        assert opened["params"] == params
    assert params["cwd"] == os.getcwd() and params["mcpServers"] == [], opened
    session = params.get("sessionId")
    fields = {}
    if method == "session/new":
        assert session is None
        session = str(uuid.uuid4())
        fields["sessionId"] = session
    else:
        assert method == ("session/load" if MODE == "load" else "session/resume"), opened
        assert session and MODE != "stateless"
        if MODE == "load":
            chunk(session, "stale reply")
            permission(session, "from-history", [("allow_once", "read", "Replay read")])
            assert receive()["result"] == {"outcome": {"outcome": "cancelled"}}
        if MODE == "wrong-id":
            fields["sessionId"] = session + "-different"
        if MODE == "resume-error":
            send(id=opened["id"], error={"code": -32002, "message": "saved session is unavailable"})
            assert sys.stdin.read() == ""
            return
    if MODE == "legacy-model":
        fields["models"] = {"currentModelId": "original", "availableModels": [
            {"modelId": "original", "name": "Original"}, {"modelId": "selected", "name": "Selected"}]}
    elif MODE in ("model", "wrong-model"):
        fields["configOptions"] = config_options("original")
    send(id=opened["id"], result=fields)

    frame = receive()
    if frame["method"] == "session/set_model":
        assert MODE == "legacy-model"
        assert frame["params"] == {"sessionId": session, "modelId": "selected"}
        send(id=frame["id"], result={})
        frame = receive()
    elif frame["method"] == "session/set_config_option":
        assert MODE in ("model", "wrong-model")
        assert frame["params"] == {"sessionId": session, "configId": "provider-model", "value": "selected"}
        send(id=frame["id"], result={"configOptions": config_options("original" if MODE == "wrong-model" else "selected")})
        frame = receive()
    assert frame["method"] == "session/prompt", frame
    assert frame["params"]["sessionId"] == session
    blocks = frame["params"]["prompt"]
    assert blocks and all(b["type"] == "text" for b in blocks)
    text = "\n".join(b["text"] for b in blocks)
    if text == "interactions":
        interact(session, frame["id"])
    elif MODE == "crash":
        chunk(session, "partial output")
        print("fixture crashed during prompt", file=sys.stderr, flush=True)
        sys.exit(7)
    elif MODE == "rpc-error":
        chunk(session, "partial output")
        send(id=frame["id"], error={"code": -32000, "message": "login required", "data": {"agent": "fixture"}})
        return
    elif MODE == "cancel-error":
        send(id=frame["id"], error={"code": -32800, "message": "provider cancelled"})
        return
    elif MODE == "stop-reason":
        send(id=frame["id"], result={"stopReason": text})
        return
    elif MODE == "cancel-pending":
        permission(session, "pending", [("allow_once", "single", "Allow once")])
        send(id=frame["id"], result={"stopReason": "cancelled"})
        assert receive() == {"jsonrpc": "2.0", "id": "pending", "result": {
            "outcome": {"outcome": "cancelled"}}}
        return
    else:
        chunk(session, text)
    send(id=frame["id"], result={"stopReason": "end_turn"})
    if MODE == "mimo":
        time.sleep(0.03)
        chunk(session, " late suffix")
        chunk("foreign-session", " wrong suffix")
    assert sys.stdin.read() == ""


if __name__ == "__main__":
    main()
