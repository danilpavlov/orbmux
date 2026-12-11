"""A standalone reviewer. A checked report can be published after the agent revises its result."""

import json
import os
import subprocess
import sys
import uuid
from urllib.parse import urlencode
from urllib.request import ProxyHandler, Request, build_opener


results = sys.argv[1] + "/plugins/review/v1/results"
token = os.environ.pop("REVIEWER_TOKEN")
http = build_opener(ProxyHandler({}))


def request(url, body=None):
    headers = {"Authorization": "Bearer " + token}
    data = None
    if body is not None:
        headers["Content-Type"] = "application/json"
        data = json.dumps(body).encode()
    with http.open(Request(url, data=data, headers=headers), timeout=5) as response:
        return json.load(response)


if sys.argv[2] == "check":
    thread, name, case = sys.argv[3:]
    row = next(
        r for r in request(results)
        if r["execution_host"] + "/" + r["thread_id"] == thread
        and r["current"] and r["thread_status"] == "ready_for_review"
    )
    result_id = row["result_id"]
    detail = request(f"{results}/{result_id}?" + urlencode({"thread": thread}))
    if detail.get("checkout_error"):
        sys.exit(detail["checkout_error"])
    run = subprocess.run(
        [sys.executable, "-B", "-m", "unittest", case],
        cwd=detail["directory"],
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
        timeout=5,
    )
    report = {
        "id": str(uuid.uuid4()),
        "name": name,
        "text": run.stdout,
        "outcome": "passed" if run.returncode == 0 else "failed",
    }
    print(json.dumps({"thread": thread, "result_id": result_id, "report": report}))
elif sys.argv[2] == "publish":
    checked = json.load(sys.stdin)
    url = f"{results}/{checked['result_id']}/findings?" + urlencode({"thread": checked["thread"]})
    print(json.dumps(request(url, checked["report"])))
