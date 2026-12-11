#!/usr/bin/env python3
"""Claude Code's stream-json input, output, and permission control frames."""
import argparse
import json
from pathlib import Path
import sys
import uuid


args = argparse.ArgumentParser()
args.add_argument("--print", action="store_true", required=True)
args.add_argument("--verbose", action="store_true", required=True)
args.add_argument("--include-partial-messages", action="store_true", required=True)
args.add_argument("--input-format", choices=["stream-json"], required=True)
args.add_argument("--output-format", choices=["stream-json"], required=True)
args.add_argument("--permission-prompt-tool", choices=["stdio"], required=True)
args.add_argument("--model")
sessions = args.add_mutually_exclusive_group(required=True)
sessions.add_argument("--session-id")
sessions.add_argument("--resume")
options = args.parse_args()
session = options.session_id or options.resume
assert str(uuid.UUID(session)) == session


def emit(kind, **fields):
    print(json.dumps({"type": kind, **fields}), flush=True)


def response():
    return json.loads(sys.stdin.readline())


def stream(kind, **fields):
    emit("stream_event", event={"type": kind, **fields}, session_id=session,
         parent_tool_use_id=None)


def assistant(block, parent=None):
    emit("assistant", message={"role": "assistant", "content": [block]},
         session_id=session, parent_tool_use_id=parent)


def permission(key, tool, arguments):
    emit("control_request", request_id=key, request={
        "subtype": "can_use_tool", "tool_name": tool, "input": arguments,
        "tool_use_id": "tool-" + key})


def decision(key):
    frame = response()
    assert frame["type"] == "control_response"
    data = frame["response"]
    assert data["subtype"] == "success" and data["request_id"] == key
    return data["response"]


init = response()
assert init["type"] == "control_request" and init["request"]["subtype"] == "initialize"
emit("control_response", response={"subtype": "success", "request_id": init["request_id"],
                                   "response": {"commands": []}})
user = response()
assert user["type"] == "user" and user["session_id"] == session
assert user["message"]["role"] == "user" and user["parent_tool_use_id"] is None
prompt = user["message"]["content"]
log = Path("claude-calls.jsonl")
if options.resume:
    assert any(json.loads(line)["session"] == session for line in log.read_text().splitlines())
with log.open("a") as out:
    print(json.dumps({"session": session, "resume": options.resume, "model": options.model,
                      "prompt": prompt}), file=out)

if prompt == "Wrong session":
    emit("system", subtype="init", session_id=str(uuid.uuid4()), model="claude-default")
    assert sys.stdin.readline() == ""
    sys.exit(0)
emit("system", subtype="init", session_id=session, model=options.model or "claude-default")
if prompt == "Disconnect":
    print("x" * 100000 + "account needs attention", file=sys.stderr)
    sys.exit(23)
if prompt == "Fail":
    assistant({"type": "text", "text": "Partial reply"})
    emit("result", subtype="success", is_error=True, result="Model is unavailable",
         api_error_status=503, session_id=session)
    sys.exit(1)
if prompt == "Follow up":
    result = "Resumed the conversation"
else:
    stream("content_block_start", index=0, content_block={"type": "text", "text": ""})
    stream("content_block_delta", index=0, delta={"type": "text_delta", "text": "Read"})
    assistant({"type": "text", "text": "Reading"})
    stream("content_block_stop", index=0)
    assistant({"type": "text", "text": "Subagent output"}, parent="tool-agent")
    tool_input = {"command": "pwd", "description": "Check the worktree"}
    assistant({"type": "tool_use", "name": "Bash", "input": tool_input, "id": "tool-shell"})
    permission("withdrawn", "Read", {"file_path": "README.md"})
    emit("control_cancel_request", request_id="withdrawn")
    permission("shell", "Bash", tool_input)
    assert decision("shell") == {"behavior": "allow", "updatedInput": tool_input}
    permission("edit", "Edit", {"file_path": "notes.txt"})
    denied = decision("edit")
    assert denied["behavior"] == "deny" and denied["message"]
    questions = [{"question": "Target?", "header": "Build", "multiSelect": False,
                  "options": [{"label": "debug", "description": "Developer build"}]},
                 {"question": "Run tests?", "header": "Test", "multiSelect": False, "options": []}]
    permission("questions", "AskUserQuestion", {"questions": questions})
    assert decision("questions") == {
        "behavior": "allow",
        "updatedInput": {"questions": questions, "answers": {"Target?": "debug", "Run tests?": "yes"}}}
    stream("message_start", message={"usage": {"input_tokens": 15, "cache_read_input_tokens": 5}})
    stream("content_block_start", index=0, content_block={"type": "text", "text": ""})
    stream("content_block_delta", index=0, delta={"type": "text_delta", "text": "Checked."})
    assistant({"type": "text", "text": "Checked."})
    stream("content_block_stop", index=0)
    stream("content_block_start", index=1, content_block={"type": "text", "text": ""})
    stream("content_block_delta", index=1, delta={"type": "text_delta", "text": "Do"})
    assistant({"type": "text", "text": "Done"})
    stream("content_block_stop", index=1)
    stream("message_delta", usage={"output_tokens": 4})
    result = "Done"
emit("result", subtype="success", is_error=False, result=result, session_id=session,
     modelUsage={"sonnet": {"contextWindow": 200000, "inputTokens": 60000}})
# The CLI flushes the session and exits after the host closes the input stream.
assert sys.stdin.readline() == ""
emit("system", subtype="hook_response", output="x" * 100000)
