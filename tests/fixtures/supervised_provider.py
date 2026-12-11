"""Record each launch and external effect independently of the orb's own journal."""

import json
import os
from pathlib import Path
import sys
import time
import uuid

from codex_stdio import handshake, notify, receive, result, send, turn_response

root = Path(sys.argv[1])
adapter = sys.argv[2]


def record(event, **fields):
    with (root / "provider.jsonl").open("a") as log:
        log.write(json.dumps(dict(event=event, pid=os.getpid(), **fields)) + "\n")


def effect(prompt, thread):
    # Observe the claim on disk at the moment the provider first acts on the prompt.
    threads = json.loads((root / "state.json").read_text())["threads"]
    claims = [state["active"]["id"] for state in threads.values()
              if state["active"] and state["active"]["input"]["text"] == prompt
              and (adapter != "codex" or state["provider_thread_id"] == thread)]
    assert len(claims) == 1, f"missing durable claim/identity for {prompt!r}: {claims}"
    record("effect", prompt=prompt, thread=thread, claim=claims[0])


def codex():
    handshake()
    opening = receive()
    method = opening["method"]
    if method == "thread/start":
        thread = str(uuid.uuid4())
    else:
        assert method == "thread/resume"
        thread = opening["params"]["threadId"]
    record(method, thread=thread)
    result(opening, {"thread": {"id": thread}})
    request = receive()
    assert request["method"] == "turn/start" and request["params"]["threadId"] == thread
    prompt = request["params"]["input"][0]["text"]
    effect(prompt, thread)
    # Provider-local IDs deliberately collide across threads.
    turn = "turn-1"
    scope = dict(threadId=thread, turnId=turn)
    result(request, {"turn": {"id": turn}})
    notify("item/agentMessage/delta", **scope, itemId="msg", delta=f"Partial {prompt}")
    if prompt.startswith("wait") or prompt == "crash":
        send({"method": "item/commandExecution/requestApproval", "id": 7,
              "params": dict(**scope, itemId="cmd", command="pwd")})
        if prompt == "crash":
            sys.exit(17)
        response = turn_response(thread, turn)
        assert response["id"] == 7
        decision = response["result"]["decision"]
        notify("item/agentMessage/delta", **scope, itemId="msg", delta=f" {decision}")
    notify("turn/completed", threadId=thread, turn={"id": turn, "status": "completed"})
    sys.stdin.read()


def command():
    request = json.load(sys.stdin)
    prompt = request["input"]["text"]
    effect(prompt, request["thread"])
    if prompt.startswith("wait") or prompt == "crash with helper":
        # A helper retaining the worker pipes must stop with the whole process group.
        child = os.fork()
        if child == 0:
            deadline = time.monotonic() + 30
            while time.monotonic() < deadline:
                if (root / "release-helper").exists():
                    record("helper-effect", thread=request["thread"])
                    break
                time.sleep(0.02)
            os._exit(0)
        record("helper", child=child, thread=request["thread"])
    print(json.dumps({"event": "text_delta", "text": f"Partial {prompt}"}), flush=True)
    if prompt == "crash with helper":
        sys.exit("command crashed while helper held its output pipe")
    if prompt.startswith("wait"):
        # Never touches a pipe again. EOF alone cannot cancel this worker.
        time.sleep(30)
    print(json.dumps({"event": "completed"}), flush=True)
    if prompt == "linger after completion":
        time.sleep(30)


record("spawn")
if (root / "stall-initialize").exists():
    time.sleep(30)

try:
    if adapter == "codex":
        codex()
    else:
        command()
except EOFError:
    pass
