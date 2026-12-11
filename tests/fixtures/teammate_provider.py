"""Record the context the scripted agents actually receive, outside the orb journal."""

import json
import os
from pathlib import Path
import sys
import threading
import time
import uuid

from codex_stdio import handshake, notify, receive, result, send

root = Path(sys.argv[1])


def record(thread, event, data):
    with (root / "provider.jsonl").open("a") as log:
        log.write(json.dumps(dict(thread=thread, event=event, data=data)) + "\n")


def command():
    request = json.load(sys.stdin)
    thread = request["thread"]
    record(thread, "start", request.get("teammate_status", []))

    def listen():
        with os.fdopen(int(os.environ["ORBMUX_TEAMMATE_STATUS_FD"])) as updates:
            for line in updates:
                record(thread, "status", json.loads(line))

    threading.Thread(target=listen, daemon=True).start()
    task = request["input"]["text"]
    for stage in ["editing", "testing", "finished"]:
        if stage != "editing":
            while not (root / f"{task}-{stage}").exists():
                time.sleep(.015)
        event = ({"event": "completed"} if stage == "finished" else
                 {"event": "activity", "text": f"{task} {stage}"})
        print(json.dumps(event), flush=True)


def codex():
    handshake()
    opening = receive()
    thread = opening["params"].get("threadId") or str(uuid.uuid4())
    result(opening, {"thread": {"id": thread}})
    request = receive()
    assert request["method"] == "turn/start"
    turn = str(uuid.uuid4())
    record(thread, "start", request["params"]["input"])
    result(request, {"turn": {"id": turn}})
    scope = dict(threadId=thread, turnId=turn)
    send({"method": "item/commandExecution/requestApproval", "id": "human-only",
          "params": dict(**scope, itemId="cmd", command="pwd")})
    while True:
        frame = receive()
        if frame.get("method") == "turn/steer":
            params = frame["params"]
            assert (params["threadId"], params["expectedTurnId"]) == (thread, turn)
            text = params["input"][0]["text"]
            record(thread, "status", json.loads(text.split("\n", 1)[1]))
            result(frame, {"turnId": turn})
        else:
            assert frame == {"id": "human-only", "result": {"decision": "accept"}}
            notify("turn/completed", threadId=thread, turn={"id": turn, "status": "completed"})
            return


if sys.argv[2] == "codex":
    try:
        codex()
    except EOFError:
        pass
else:
    command()
