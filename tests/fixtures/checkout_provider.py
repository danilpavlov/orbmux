"""Read and write through the provider's actual working directory."""
import json
from pathlib import Path
import sys
import uuid

from codex_stdio import handshake, notify, receive, result


def inspect(prompt):
    code = Path("code")
    if prompt == "write":
        code.write_text("local edit")
    return json.dumps({"cwd": str(Path.cwd()), "code": code.read_text()})


if sys.argv[1] == "command":
    request = json.load(sys.stdin)
    print(json.dumps({"outcome": "continue", "text": inspect(request["input"]["text"])}))
else:
    handshake()
    opening = receive()
    assert opening["params"]["cwd"] == str(Path.cwd())
    if opening["method"] == "thread/start":
        thread = str(uuid.uuid4())
    else:
        assert opening["method"] == "thread/resume"
        thread = opening["params"]["threadId"]
    result(opening, {"thread": {"id": thread}})
    turn = receive()
    assert turn["params"]["threadId"] == thread
    result(turn, {"turn": {"id": "t"}})
    notify("item/agentMessage/delta", threadId=thread, turnId="t", itemId="m",
           delta=inspect(turn["params"]["input"][0]["text"]))
    notify("turn/completed", threadId=thread, turn={"id": "t", "status": "completed"})
    sys.stdin.read()
