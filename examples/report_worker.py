"""An offline agent fixture for the two-host build investigation."""

import json
import sys
from pathlib import Path


def investigate(request):
    source = request["input"]["source"]
    if request["thread"] == "buildbox/tests" and source == "peer":
        result = Path("test-report.txt").read_text().strip()
        return "done", "Read the local build report.", result
    if source == "peer":
        return "continue", "Received the result. I will summarize it on the next check.", None
    if request["autopilot"]:
        findings = [e["text"] for e in request["recent_events"] if e["kind"] == "peer_turn"]
        if findings:
            return "done", f"Buildbox reported: {findings[-1]}", None
        return "wait_for_peer", "Asked the buildbox agent to read its report.", "Which test failed and why?"
    return "done", "The investigation can start when you set its Autopilot goal.", None


if __name__ == "__main__":
    outcome, text, peer_message = investigate(json.load(sys.stdin))
    json.dump(dict(outcome=outcome, text=text, peer_message=peer_message), sys.stdout)
