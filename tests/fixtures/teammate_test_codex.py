"""Scripted Codex tester using ordinary command approval and a correlated tool call."""
import json
from pathlib import Path
import sys
import uuid

from codex_stdio import handshake, notify, receive, result, send, turn_response


def main():
    handshake()
    opening = receive()
    if opening["method"] == "thread/start":
        assert any(tool["name"] == "orbmux_teammate_test" for tool in opening["params"]["dynamicTools"])
    thread = opening["params"].get("threadId", "tester")
    result(opening, {"thread": {"id": thread}})
    start = receive()
    turn = str(uuid.uuid4())
    scope = dict(threadId=thread, turnId=turn)
    result(start, {"turn": {"id": turn}})
    context = next((p["text"] for p in start["params"]["input"]
                    if p["text"].startswith("Orbmux teammate test:\n")), None)
    key = "test-command" if context else "human"
    send({"method": "item/commandExecution/requestApproval", "id": key,
          "params": dict(**scope, itemId="inspection", command="inspect release")})
    assert turn_response(thread, turn) == {"id": key, "result": {"decision": "accept"}}
    if context:
        context = json.loads(context.split("\n", 1)[1])
        run = context["run"]
        contents = Path(run["artifacts"]["release"]).read_text()
        with (Path(sys.argv[1]) / "checks.jsonl").open("a") as log:
            print(json.dumps(contents), file=log)
        test = dict(request_id=run["request_id"], attempt_id=run["attempt_id"], action="report",
                    tested=run["tested"], checks=[run["check"]], outcome="passed")
        args = {"to": context["from"], "test": test}
        for key, fields in [("wrong-request", {"request_id": str(uuid.uuid4())}),
                            ("wrong-build", {"tested": "build-41"}),
                            ("missing-output", {"outcome": "failed"})]:
            send({"method": "item/tool/call", "id": key, "params": dict(
                **scope, tool="orbmux_teammate_test", callId=key,
                arguments=dict(args, test=dict(test, **fields)))})
            assert not turn_response(thread, turn)["result"]["success"]
        for key in ["report", "duplicate"]:
            send({"method":"item/tool/call","id":key,"params":dict(**scope, tool="orbmux_teammate_test",
                  callId="same-report", arguments=args)})
            assert turn_response(thread, turn)["result"]["success"]
    notify("turn/completed", threadId=thread, turn={"id":turn, "status":"completed"})


if __name__ == "__main__":
    main()
