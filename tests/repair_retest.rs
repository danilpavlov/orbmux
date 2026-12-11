mod common;
#[allow(dead_code)]
#[path = "common/hosts.rs"]
mod hosts;
#[allow(dead_code)]
#[path = "common/native.rs"]
mod native;
#[allow(dead_code)]
#[path = "common/tmux.rs"]
mod tmux;

use common::Orb;
use hosts::{config, link, orb, save};
use serde_json::{Value, json};
use std::{
    fs,
    path::Path,
    process::Command,
    thread::sleep,
    time::{Duration, Instant},
};
use uuid::Uuid;

const FEATURE: &str = "buildbox/main";
const CHECK: &str = "expired-link callback";
const EXPECTED: &str = "offer replacement";
const FAILURE: &str = "expired link returned forbidden";
const WORKER: &str = r#"
from pathlib import Path
import json, subprocess, sys, time
r = json.load(sys.stdin)
home = Path(sys.argv[1])
mode = (home / "mode").read_text()
reply, outcome = None, "continue"
msg = r.get("teammate_test")
run = r.get("test_run")
if run:
    actual = Path("callback").read_text()
    asset = Path(run["artifacts"]["release"]).read_text()
    assert Path(run["artifacts"]["common"]).read_text() == "keep"
    commit = subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip()
    assert commit == run["tested"]
    log = [commit, actual, asset, run["check"], run["expected"], run["setup"], run["attempt_id"]]
    with (home / "checks").open("a") as f:
        print(json.dumps(log), file=f)
    hold = home / ("hold-retest" if asset == "v2" else "hold-report")
    if hold.exists():
        deadline = time.monotonic() + 15
        while hold.exists():
            assert time.monotonic() < deadline
            time.sleep(0.02)
    passed = actual == run["expected"] and asset == "v2"
    report = dict(action="report", request_id=run["request_id"], attempt_id=run["attempt_id"],
                  tested=commit, checks=[run["check"]], outcome="passed" if passed else "failed",
                  output="" if passed else "expired link returned " + actual)
    reply = dict(to=run["requester"], test=report)
    if mode == "skip-retest-report" and passed:
        reply, outcome = None, "done"
elif msg and msg["action"] == "report":
    if msg["outcome"] == "passed":
        outcome = "done"
    elif mode != "no-progress":
        assert msg["output"] == "expired link returned forbidden"
        spec = r["test_spec"]
        revision = dict(spec["revision"])
        if mode != "same-revision":
            Path("callback").write_text("still broken" if mode == "fail-again" else spec["expected"])
            subprocess.run(["git", "commit", "-qam", "repair callback"], check=True)
            revision["commit"] = subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip()
        test = dict(action="request", request_id=msg["request_id"], attempt_id=r["repair_attempt_id"],
                    revision=revision, artifacts={"release":{"base64":"djI="}})
        if mode == "replace-oracle":
            test["expected"] = "accept forbidden"
        if mode == "missing-retest-fixture":
            test["artifacts"]["release"] = {"path":"missing-v2-fixture"}
        reply = dict(to=r["input"]["from"], test=test)
elif (home / "request.json").exists():
    reply = json.loads((home / "request.json").read_text())
print(json.dumps(dict(outcome=outcome, text="Verified callback" if outcome == "done" else "Checked callback",
                      peer_message=reply)))
"#;

// The native requester asks for a real command approval after receiving the failure.
const APPROVAL_WORKER: &str = r#"
from pathlib import Path
import json, subprocess, sys, uuid
sys.path.insert(0, sys.argv[2])
from codex_stdio import handshake, notify, receive, result, send, turn_response
handshake()
opening = receive()
thread = opening["params"].get("threadId", "repair-session")
result(opening, {"thread":{"id":thread}})
start = receive()
turn = str(uuid.uuid4())
scope = dict(threadId=thread, turnId=turn)
result(start, {"turn":{"id":turn}})
def call(key, tool, args):
    send(dict(method="item/tool/call", id=key, params=dict(**scope,
              tool=tool, callId=key, arguments=args)))
    return turn_response(thread, turn)["result"]["success"]

context = next((json.loads(p["text"].split("\n", 1)[1]) for p in start["params"]["input"]
                if p["text"].startswith("Orbmux teammate test:")), None)
if not context:
    initial = json.loads((Path(sys.argv[1]) / "request.json").read_text())
    assert call("test", "orbmux_teammate_test", initial)
elif context["message"]["outcome"] == "failed":
    assert context["message"]["output"] == "expired link returned forbidden"
    assert not call("too-early", "orbmux_submit_result", {"text":"Unverified result"})
    send(dict(method="item/commandExecution/requestApproval", id="fix", params=dict(**scope,
              itemId="patch", command="apply callback fix")))
    assert turn_response(thread, turn) == {"id":"fix","result":{"decision":"accept"}}
    spec = context["spec"]
    Path("callback").write_text(spec["expected"])
    subprocess.run(["git", "commit", "-qam", "approved repair"], check=True)
    commit = subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip()
    test = dict(action="request", request_id=context["request_id"], attempt_id=context["repair_attempt_id"],
                revision=dict(spec["revision"], commit=commit), artifacts={"release":{"base64":"djI="}})
    args = dict(to=context["from"], test=test)
    assert call("retest", "orbmux_teammate_test", args)
    assert call("retest", "orbmux_teammate_test", args)
else:
    assert context["message"]["outcome"] == "passed"
    assert call("verified", "orbmux_submit_result", {"text":"Approved fix passed the callback check"})
notify("turn/completed", threadId=thread, turn={"id":turn, "status":"completed"})
"#;

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim_end().into()
}

fn worker_host(name: &str, ancestors: &[&str], mode: &str) -> Orb {
    let orb = orb(name, ancestors);
    let mut cfg = config(&orb);
    if mode == "approval" {
        cfg["worker"] = json!([
            "python3",
            "-B",
            "-c",
            APPROVAL_WORKER,
            orb.dir,
            concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures")
        ]);
    } else {
        cfg["provider"] = json!("command");
        cfg["worker"] = json!(["python3", "-c", WORKER, orb.dir]);
    }
    fs::write(orb.dir.join("mode"), mode).unwrap();
    save(&orb, cfg);
    orb
}

fn state(host: &Orb, thread: &str) -> Value {
    host.run(&["--thread", thread, "status"])
}

fn wait(host: &Orb, thread: &str, ready: impl Fn(&Value) -> bool) -> Value {
    let until = Instant::now() + Duration::from_secs(12);
    loop {
        let current = state(host, thread);
        if ready(&current) {
            return current;
        }
        assert!(
            Instant::now() < until,
            "timed out waiting on {thread}: {current}"
        );
        sleep(Duration::from_millis(40));
    }
}

fn pilot(host: &Orb, thread: &str, turns: u8) {
    host.run(&[
        "--thread",
        thread,
        "autopilot",
        "Verify callback",
        "--every",
        "86400",
        "--turns",
        &turns.to_string(),
    ]);
}

fn turn_count(status: &Value) -> usize {
    status["turns"].as_array().unwrap().len()
}

struct Pair {
    build: Orb,
    dev: Orb,
    tester: String,
    request: String,
    attempt: String,
    revision: String,
}

impl Pair {
    fn new(mode: &str) -> Self {
        let mut build = worker_host("buildbox", &[], mode);
        let mut dev = worker_host("devbox", &["buildbox"], "tester");
        link(&build, &dev);
        let project = build.dir.join("work");
        git(&project, &["init", "--template=", "-b", "main"]);
        for (k, v) in [
            ("user.name", "Repair test"),
            ("user.email", "test@example.invalid"),
            ("commit.gpgsign", "false"),
            ("core.hooksPath", "/dev/null"),
        ] {
            git(&project, &["config", k, v]);
        }
        fs::write(project.join("callback"), "forbidden").unwrap();
        git(&project, &["add", "callback"]);
        git(&project, &["commit", "-m", "revision A"]);
        let revision = git(&project, &["rev-parse", "HEAD"]);
        dev.start();
        build.start();
        let parked = build.run(&[
            "park",
            "Ready",
            "--host",
            "devbox",
            "--session",
            FEATURE,
            "--name",
            "Tester",
        ]);
        let tester = format!("devbox/{}", parked["thread_id"].as_str().unwrap());
        let request = Uuid::new_v4().to_string();
        let attempt = Uuid::new_v4().to_string();
        fs::write(
            build.dir.join("request.json"),
            json!({"to":tester, "test":{
                "action":"request", "request_id":request, "attempt_id":attempt,
                "revision":{"kind":"git", "repository":project, "ref":"main", "commit":revision},
                "check":CHECK, "expected":EXPECTED, "setup":"load expired fixture",
                "artifacts":{"release":{"base64":"djE="}, "common":{"base64":"a2VlcA=="}}
            }})
            .to_string(),
        )
        .unwrap();
        Self {
            build,
            dev,
            tester,
            request,
            attempt,
            revision,
        }
    }

    fn start(&self, build_turns: u8, dev_turns: u8) {
        pilot(&self.dev, &self.tester, dev_turns);
        wait(&self.dev, &self.tester, |s| {
            turn_count(s) == 1 && s["active"].is_null()
        });
        pilot(&self.build, FEATURE, build_turns);
    }

    fn checks(&self) -> Vec<Value> {
        fs::read_to_string(self.dev.dir.join("checks"))
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    fn restart(&mut self) {
        self.build.stop();
        self.dev.stop();
        self.dev.start();
        self.build.start();
    }
}

fn delivery(status: &Value, attempt: &str, action: &str) -> Value {
    status["peer_receipts"]
        .as_object()
        .unwrap()
        .values()
        .map(|r| &r["message"])
        .find(|m| m["test"]["attempt_id"] == attempt && m["test"]["action"] == action)
        .unwrap()
        .clone()
}

async fn redeliver(build: &Orb, message: &Value) -> Value {
    let cfg = config(build);
    let mut route = json!({"from":message["from"], "to":message["to"], "hops":message["hops"]});
    if let Some(goals) = message.get("goals") {
        route["goals"] = goals.clone();
    }
    let wire = json!({"jsonrpc":"2.0","id":Uuid::new_v4(),"method":"SendMessage",
        "params":{"message":{"messageId":message["id"],"contextId":message["to"],"role":"ROLE_USER",
            "metadata":route, "parts":[{"mediaType":"application/vnd.orbmux.teammate-test+json",
                                         "data":message["test"]}]}}});
    reqwest::Client::new()
        .post(format!(
            "http://{}/teammates/tests/a2a",
            cfg["listen"].as_str().unwrap()
        ))
        .query(&[
            ("session", FEATURE),
            ("thread", message["to"].as_str().unwrap()),
        ])
        .bearer_auth(cfg["control_token"].as_str().unwrap())
        .header("A2A-Version", "1.0")
        .json(&wire)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap()
}

#[tokio::test]
async fn repairs_on_buildbox_retests_on_devbox_and_replays_both_reports_after_restart() {
    let mut p = Pair::new("fix");
    p.start(5, 5);
    let ready = wait(&p.build, FEATURE, |s| {
        s["status_label"] == "Ready for review" && s["active"].is_null()
    });
    let checked = wait(&p.dev, &p.tester, |s| {
        s["outbox"] == json!([]) && s["active"].is_null()
    });
    assert_eq!(turn_count(&ready), 3);
    assert_eq!(turn_count(&checked), 3); // Scheduled turn followed by the two test runs.
    assert_eq!(ready["stopped_pilot"]["turns_left"], 2);
    assert_eq!(checked["pilot"]["turns_left"], 2);
    let logs = p.checks();
    assert_eq!(logs.len(), 2);
    let b = logs[1][6].as_str().unwrap();
    assert_ne!(p.attempt, b);
    let revision_b = git(&p.build.dir.join("work"), &["rev-parse", "HEAD"]);
    assert_ne!(p.revision, revision_b);
    assert_eq!(
        logs[0],
        json!([
            p.revision,
            "forbidden",
            "v1",
            CHECK,
            EXPECTED,
            "load expired fixture",
            p.attempt
        ])
    );
    assert_eq!(
        logs[1],
        json!([
            revision_b,
            EXPECTED,
            "v2",
            CHECK,
            EXPECTED,
            "load expired fixture",
            b
        ])
    );
    for s in [&ready, &checked] {
        let attempts = &s["test_attempts"];
        assert_eq!(attempts.as_object().unwrap().len(), 2);
        assert_eq!(attempts[&p.attempt]["report"]["output"], FAILURE);
        assert_eq!(attempts[b]["request_id"], p.request);
        assert_eq!(attempts[b]["report"]["tested"], revision_b);
        assert_eq!(attempts[b]["report"]["outcome"], "passed");
    }
    assert!(ready["accepted_result_id"].is_null());
    let failure = delivery(&ready, &p.attempt, "report");
    let pass = delivery(&ready, b, "report");
    assert_eq!(failure["hops"], 2);
    assert_eq!(pass["hops"], 4);
    p.restart();
    for message in [&pass, &failure, &pass] {
        let ack = redeliver(&p.build, message).await;
        assert_eq!(
            ack["result"]["message"]["metadata"]["receiptFor"], message["id"],
            "{ack}"
        );
    }
    let mut conflicting = failure.clone();
    conflicting["test"]["tested"] = json!(revision_b);
    assert!(redeliver(&p.build, &conflicting).await["error"].is_object());
    let mut old = failure;
    old["id"] = json!(Uuid::new_v4());
    let ack = redeliver(&p.build, &old).await;
    assert_eq!(
        ack["result"]["message"]["metadata"]["receiptFor"], old["id"],
        "{ack}"
    );

    // Replay both the original and revised requests at the tester with fresh transport IDs.
    for attempt in [p.attempt.as_str(), b] {
        let mut copy = delivery(&checked, attempt, "request");
        copy["id"] = json!(Uuid::new_v4());
        let ack = redeliver(&p.build, &copy).await;
        assert_eq!(
            ack["result"]["message"]["metadata"]["receiptFor"], copy["id"],
            "{ack}"
        );
    }
    let reopened = state(&p.build, FEATURE);
    assert_eq!(reopened["inbox"], json!([]));
    assert_eq!(reopened["turns"], ready["turns"]);
    assert_eq!(reopened["stopped_pilot"], ready["stopped_pilot"]);
    assert_eq!(reopened["test_attempts"], ready["test_attempts"]);
    let dev = state(&p.dev, &p.tester);
    assert_eq!(dev["turns"], checked["turns"]);
    assert_eq!(dev["pilot"], checked["pilot"]);
    assert_eq!(p.checks(), logs);
    assert_eq!(reopened["status_label"], "Ready for review");
    p.build
        .run(&["accept", ready["result_id"].as_str().unwrap()]);
    assert_eq!(state(&p.build, FEATURE)["status_label"], "Done");
}

#[test]
fn each_host_stops_when_its_own_allowance_is_spent() {
    for (build_budget, dev_budget) in [(1, 5), (6, 2)] {
        let mut p = Pair::new("fix");
        p.start(build_budget, dev_budget);
        let failed = wait(&p.build, FEATURE, |s| {
            s["test_attempts"][&p.attempt]["report"]["output"] == FAILURE
        });
        let stopped_host = if build_budget == 1 {
            &p.build
        } else {
            wait(&p.dev, &p.tester, |s| {
                s["test_attempts"].as_object().unwrap().len() == 2
            });
            &p.dev
        };
        let key = if build_budget == 1 {
            FEATURE.to_owned()
        } else {
            p.tester.clone()
        };
        let budget = if build_budget == 1 {
            build_budget
        } else {
            dev_budget
        };
        let stopped = state(stopped_host, &key);
        assert_eq!(stopped["needs_you"]["reason"], "turn_limit");
        assert_eq!(stopped["stopped_pilot"]["turns_left"], 0);
        assert_eq!(turn_count(&stopped), usize::from(budget));
        assert_eq!(p.checks().len(), 1);
        assert!(failed["result_id"].is_null());
        let row = stopped["summary"]["activity"].as_str().unwrap();
        assert!(row.contains(FAILURE), "{row}");
        p.restart();
        let restored = state(if build_budget == 1 { &p.build } else { &p.dev }, &key);
        assert_eq!(turn_count(&restored), turn_count(&stopped));
        assert_eq!(
            restored["summary"]["activity"],
            stopped["summary"]["activity"]
        );
    }
}

#[test]
fn no_progress_leaves_the_original_failure_visible() {
    for mode in ["no-progress", "same-revision"] {
        let p = Pair::new(mode);
        p.start(5, 5);
        let stuck = wait(&p.build, FEATURE, |s| {
            s["needs_you"]["reason"] == "no_progress"
        });
        assert_eq!(turn_count(&stuck), 2);
        assert_eq!(stuck["test_attempts"].as_object().unwrap().len(), 1);
        assert_eq!(
            stuck["test_attempts"][&p.attempt]["report"]["output"],
            FAILURE
        );
        assert!(
            stuck["summary"]["activity"]
                .as_str()
                .unwrap()
                .contains(FAILURE)
        );
        assert!(stuck["result_id"].is_null());
        assert_eq!(p.checks().len(), 1);
    }
}

#[test]
fn a_tester_that_finishes_without_reporting_the_retest_stops_on_its_own_row() {
    let p = Pair::new("fix");
    fs::write(p.dev.dir.join("mode"), "skip-retest-report").unwrap();
    p.start(5, 5);
    let stopped = wait(&p.dev, &p.tester, |s| {
        s["needs_you"]["reason"] == "no_progress"
    });
    let pending = state(&p.build, FEATURE);
    let b = pending["current_test_attempts"][&p.request]
        .as_str()
        .unwrap();
    assert_ne!(p.attempt, b);
    assert!(
        stopped["summary"]["activity"]
            .as_str()
            .unwrap()
            .contains(FAILURE)
    );
    assert!(stopped["result_id"].is_null());
    assert!(pending["test_attempts"][b]["report"].is_null());
    assert_eq!(pending["waiting_for_peer"], true);
    assert!(pending["result_id"].is_null());
    assert_eq!(turn_count(&pending), 2);
    assert_eq!(p.checks().len(), 2);
}

#[tokio::test]
async fn duplicate_failures_cannot_resolve_a_pending_repair_approval() {
    let p = Pair::new("approval");
    p.start(5, 5);
    let pending = wait(&p.build, FEATURE, |s| {
        s["summary"]["pending_request"]["id"] == "fix"
    });
    let failure = delivery(&pending, &p.attempt, "report");
    let (a, b) = tokio::join!(redeliver(&p.build, &failure), redeliver(&p.build, &failure));
    for ack in [a, b] {
        assert_eq!(
            ack["result"]["message"]["metadata"]["receiptFor"], failure["id"],
            "{ack}"
        );
    }
    let held = state(&p.build, FEATURE);
    assert_eq!(
        held["summary"]["pending_request"],
        pending["summary"]["pending_request"]
    );
    assert!(
        held["summary"]["activity"]
            .as_str()
            .unwrap()
            .contains(FAILURE)
    );
    assert_eq!(held["active"], pending["active"]);
    assert_eq!(turn_count(&held), 2);
    assert_eq!(held["pilot"]["turns_left"], 3);
    assert_eq!(p.checks().len(), 1);
    p.build
        .run(&["approve", pending["active"]["id"].as_str().unwrap(), "fix"]);
    let ready = wait(&p.build, FEATURE, |s| {
        s["status_label"] == "Ready for review"
    });
    assert_eq!(turn_count(&ready), 3);
    let checks = p.checks();
    assert_eq!(checks.len(), 2);
    let b = checks[1][6].as_str().unwrap();
    assert_eq!(ready["test_attempts"][b]["report"]["outcome"], "passed");
    assert_eq!(
        checks[1][0],
        git(&p.build.dir.join("work"), &["rev-parse", "HEAD"])
    );
    assert!(ready["accepted_result_id"].is_null());
}

#[tokio::test]
async fn racing_first_failure_duplicate_and_manual_takeover_preserves_one_repair_claim() {
    let mut p = Pair::new("fix");
    fs::write(p.dev.dir.join("hold-report"), "").unwrap();
    p.start(5, 5);
    wait(&p.dev, &p.tester, |_| p.checks().len() == 1);
    // Capture the real unsent report so the first deliveries race on the receiving host.
    p.build.stop();
    fs::remove_file(p.dev.dir.join("hold-report")).unwrap();
    let queued = wait(&p.dev, &p.tester, |s| {
        s["outbox"][0]["test"]["action"] == "report"
    });
    let failure = queued["outbox"][0].clone();
    p.dev.stop();
    p.build.start();
    let mut regressed = failure.clone();
    regressed["hops"] = json!(1);
    assert!(redeliver(&p.build, &regressed).await["error"].is_object());
    let before = state(&p.build, FEATURE);
    assert!(before["test_attempts"][&p.attempt]["report"].is_null());

    // Fail the first atomic snapshot write. The receiver must accept the same evidence on retry.
    let scratch = p.build.dir.join("state.json.tmp");
    fs::create_dir(&scratch).unwrap();
    let refused = redeliver(&p.build, &failure).await;
    assert_eq!(refused["error"]["code"], -32603, "{refused}");
    assert_eq!(
        state(&p.build, FEATURE)["test_attempts"],
        before["test_attempts"]
    );
    fs::remove_dir(scratch).unwrap();

    let cfg = config(&p.build);
    let pause = reqwest::Client::new()
        .post(format!(
            "http://{}/control",
            cfg["listen"].as_str().unwrap()
        ))
        .bearer_auth(cfg["control_token"].as_str().unwrap())
        .json(&json!({"action":"pause"}))
        .send();
    let mut alias = failure.clone();
    alias["id"] = json!(Uuid::new_v4());
    let (first, second, third, paused) = tokio::join!(
        redeliver(&p.build, &failure),
        redeliver(&p.build, &failure),
        redeliver(&p.build, &alias),
        pause
    );
    assert!(paused.unwrap().status().is_success());
    for (ack, sent) in [(first, &failure), (second, &failure), (third, &alias)] {
        assert_eq!(
            ack["result"]["message"]["metadata"]["receiptFor"], sent["id"],
            "{ack}"
        );
    }
    let held = wait(&p.build, FEATURE, |s| {
        s["paused"] == true && s["active"].is_null()
    });
    assert_eq!(
        held["test_attempts"][&p.attempt]["report"]["output"],
        FAILURE
    );
    let repairs = turn_count(&held) - 1;
    assert!(repairs <= 1);
    let queued_repairs = held["inbox"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|input| input["message_id"] == failure["id"] || input["message_id"] == alias["id"])
        .count();
    assert_eq!(repairs + queued_repairs, 1);
    assert_eq!(held["pilot"]["turns_left"], 4 - repairs);
    p.build.stop();
    p.dev.start();
    p.build.start();
    let replayed = redeliver(&p.build, &failure).await;
    assert!(replayed["result"].is_object());
    let still_held = state(&p.build, FEATURE);
    assert!(still_held["paused"].as_bool().unwrap());
    assert_eq!(turn_count(&still_held), turn_count(&held));
    p.build.run(&["resume"]);
    let ready = wait(&p.build, FEATURE, |s| {
        s["status_label"] == "Ready for review"
    });
    assert_eq!(turn_count(&ready), 3);
    assert_eq!(p.checks().len(), 2);
}

#[test]
fn the_last_hop_records_a_second_failure_without_starting_another_exchange() {
    let p = Pair::new("fail-again");
    p.start(8, 8);
    let stopped = wait(&p.build, FEATURE, |s| {
        s["needs_you"]["reason"] == "reply_limit"
    });
    let logs = p.checks();
    assert_eq!(logs.len(), 2);
    let b = logs[1][6].as_str().unwrap();
    assert_eq!(stopped["test_attempts"].as_object().unwrap().len(), 2);
    let report = &stopped["test_attempts"][b]["report"];
    assert_eq!(report["tested"], logs[1][0]);
    assert_eq!(report["output"], "expired link returned still broken");
    assert!(
        stopped["summary"]["activity"]
            .as_str()
            .unwrap()
            .contains(report["output"].as_str().unwrap())
    );
    assert!(stopped["result_id"].is_null());
    let tester = state(&p.dev, &p.tester);
    assert_eq!(turn_count(&tester), 3);
    assert_eq!(turn_count(&stopped), 2);
    assert_eq!(tester["needs_you"]["reason"], "reply_limit");
}

#[test]
fn a_repair_cannot_replace_the_original_expectation() {
    let p = Pair::new("replace-oracle");
    p.start(5, 5);
    let stopped = wait(&p.build, FEATURE, |s| s["needs_you"].is_object());
    assert_eq!(stopped["test_attempts"].as_object().unwrap().len(), 1);
    assert_eq!(
        stopped["test_attempts"][&p.attempt]["spec"]["expected"],
        EXPECTED
    );
    assert_eq!(
        stopped["test_attempts"][&p.attempt]["report"]["output"],
        FAILURE
    );
    assert!(
        stopped["summary"]["activity"]
            .as_str()
            .unwrap()
            .contains(FAILURE)
    );
    assert_eq!(p.checks().len(), 1);
    assert!(stopped["result_id"].is_null());
}

#[test]
fn a_missing_retest_fixture_at_the_reply_limit_stops_both_hosts() {
    let p = Pair::new("missing-retest-fixture");
    p.start(6, 6);
    let stopped = wait(&p.build, FEATURE, |s| {
        s["needs_you"]["reason"] == "reply_limit"
    });
    let b = stopped["current_test_attempts"][&p.request]
        .as_str()
        .unwrap();
    for host in [&stopped, &state(&p.dev, &p.tester)] {
        assert_eq!(host["needs_you"]["reason"], "reply_limit");
        assert!(
            host["test_attempts"][b]["missing"]
                .as_str()
                .unwrap()
                .contains("release")
        );
        assert!(
            host["summary"]["activity"]
                .as_str()
                .unwrap()
                .contains(FAILURE)
        );
        assert!(host["result_id"].is_null());
    }
    assert_eq!(turn_count(&stopped), 2);
    assert_eq!(p.checks().len(), 1);
}

#[tokio::test]
async fn stale_reports_during_a_retest_do_not_spend_turns_on_threads_without_autopilot() {
    let p = Pair::new("fix");
    let rig = native::Rig::start(&p.build);
    rig.install();
    let client = rig.attach("plain");
    let editor = rig.split_editor("plain:", &p.build.dir.join("work"));
    client.at(&editor);
    for hook in [
        "alert-activity",
        "alert-bell",
        "alert-silence",
        "window-pane-changed",
        "session-window-changed",
    ] {
        rig.server
            .run(&["set-hook", "-g", hook, "set-option -g @repair-alert yes"]);
    }
    fs::write(p.dev.dir.join("hold-retest"), "").unwrap();
    p.build.run(&["say", "Verify callback"]);
    let testing = wait(&p.dev, &p.tester, |s| {
        p.checks().len() == 2 && s["active"].is_object()
    });
    let build = state(&p.build, FEATURE);
    assert!(build["pilot"].is_null() && testing["pilot"].is_null());
    assert!(build["result_id"].is_null());
    let failure = delivery(&build, &p.attempt, "report");
    let mut copy = failure.clone();
    copy["id"] = json!(Uuid::new_v4());
    let ack = redeliver(&p.build, &copy).await;
    assert_eq!(
        ack["result"]["message"]["metadata"]["receiptFor"], copy["id"],
        "{ack}"
    );
    // Neither a contradictory verdict on A nor evidence from A attributed to B can submit B.
    let mut contradictory = copy.clone();
    contradictory["id"] = json!(Uuid::new_v4());
    contradictory["test"]["outcome"] = json!("passed");
    assert!(redeliver(&p.build, &contradictory).await["error"].is_object());
    let b = p.checks()[1][6].clone();
    contradictory["test"]["attempt_id"] = b.clone();
    contradictory["hops"] = json!(4);
    assert!(redeliver(&p.build, &contradictory).await["error"].is_object());
    let held = state(&p.build, FEATURE);
    assert_eq!(held["turns"], build["turns"]);
    assert_eq!(held["test_attempts"], build["test_attempts"]);
    assert_eq!(held["inbox"], json!([]));
    assert_eq!(state(&p.dev, &p.tester)["active"], testing["active"]);
    let dashboard = rig.terminals.dashboard(&p.build, &[]);
    rig.terminals
        .shows(&dashboard, "Retesting expired-link callback");
    rig.terminals.shows(&dashboard, FAILURE);
    fs::remove_file(p.dev.dir.join("hold-retest")).unwrap();
    let ready = wait(&p.build, FEATURE, |s| {
        s["status_label"] == "Ready for review"
    });
    assert_eq!(
        ready["test_attempts"][b.as_str().unwrap()]["report"]["outcome"],
        "passed"
    );
    assert_eq!(turn_count(&ready), 3);
    assert_eq!(turn_count(&state(&p.dev, &p.tester)), 2);
    rig.terminals.shows(&dashboard, "Ready for review");
    assert_eq!(client.where_am_i(), editor);
    assert!(
        rig.server
            .run(&["show", "-gqv", "@repair-alert"])
            .is_empty()
    );
}

#[test]
fn a_first_delivery_from_a_superseded_attempt_only_updates_its_evidence() {
    for report_already_in_flight in [false, true] {
        let mut p = Pair::new("fix");
        fs::write(p.dev.dir.join("hold-report"), "").unwrap();
        fs::write(p.dev.dir.join("hold-retest"), "").unwrap();
        p.build.run(&["say", "Check revision A"]);
        wait(&p.dev, &p.tester, |_| p.checks().len() == 1);

        if report_already_in_flight {
            // Lose the link after A ran but before its report can reach buildbox.
            p.build.stop();
            fs::remove_file(p.dev.dir.join("hold-report")).unwrap();
            wait(&p.dev, &p.tester, |s| {
                s["outbox"][0]["test"]["action"] == "report"
            });
            p.dev.stop();
            p.build.start();
        }

        // Buildbox still sees A as outstanding when the operator publishes B.
        let project = p.build.dir.join("work");
        fs::write(project.join("callback"), EXPECTED).unwrap();
        git(
            &project,
            &["commit", "-am", "operator fix while the first check runs"],
        );
        let b = Uuid::new_v4().to_string();
        let path = p.build.dir.join("request.json");
        let mut request: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        request["test"]["attempt_id"] = json!(b);
        request["test"]["revision"]["commit"] = json!(git(&project, &["rev-parse", "HEAD"]));
        request["test"]["artifacts"]["release"]["base64"] = json!("djI=");
        fs::write(&path, request.to_string()).unwrap();
        p.build.run(&["say", "Test my newer revision B"]);

        if report_already_in_flight {
            wait(&p.build, FEATURE, |s| s["test_attempts"][&b].is_object());
            p.dev.start();
        } else {
            wait(&p.dev, &p.tester, |s| s["test_attempts"][&b].is_object());
            fs::remove_file(p.dev.dir.join("hold-report")).unwrap();
        }
        let old = wait(&p.build, FEATURE, |s| {
            s["test_attempts"][&p.attempt]["report"]["output"] == FAILURE
        });
        assert!(old["test_attempts"][&p.attempt]["repair_attempt_id"].is_null());
        assert!(old["test_attempts"][&b]["report"].is_null());
        assert_eq!(old["current_test_attempts"][&p.request], b);
        assert_eq!(old["inbox"], json!([]));
        assert_eq!(turn_count(&old), 2);
        fs::remove_file(p.dev.dir.join("hold-retest")).unwrap();
        let verified = wait(&p.build, FEATURE, |s| {
            s["status_label"] == "Ready for review"
        });
        assert_eq!(verified["test_attempts"][&b]["report"]["outcome"], "passed");
        assert_eq!(verified["test_attempts"].as_object().unwrap().len(), 2);
        assert_eq!(turn_count(&verified), 3);
        assert_eq!(p.checks().len(), 2);
    }
}

#[test]
fn upgrading_a_paused_v5_thread_claims_the_saved_failure_once() {
    let mut p = Pair::new("fix");
    p.build.run(&["pause"]);
    p.build.run(&["say", "Test the callback"]);
    wait(&p.build, FEATURE, |s| s["inbox"][0]["from"] == p.tester);
    p.build.stop();

    // Version five stored the attempt and queued delivery, before repair reservations existed.
    let path = p.build.dir.join("state.json");
    let mut saved: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    saved["version"] = json!(5);
    let thread = saved["threads"][FEATURE].as_object_mut().unwrap();
    thread.remove("current_test_attempts");
    thread.remove("latest_test_failure");
    let a = thread["test_attempts"][&p.attempt].as_object_mut().unwrap();
    a.remove("last_hops");
    a.remove("repair_attempt_id");
    fs::write(path, serde_json::to_vec(&saved).unwrap()).unwrap();

    p.build.start();
    let held = state(&p.build, FEATURE);
    assert_eq!(held["current_test_attempts"][&p.request], p.attempt);
    assert_eq!(held["test_attempts"][&p.attempt]["last_hops"], 2);
    assert!(
        held["summary"]["activity"]
            .as_str()
            .unwrap()
            .contains(FAILURE)
    );
    assert!(held["paused"].as_bool().unwrap());
    assert_eq!(turn_count(&held), 1);
    p.build.run(&["resume"]);
    let ready = wait(&p.build, FEATURE, |s| {
        s["status_label"] == "Ready for review" && s["active"].is_null()
    });
    assert_eq!(turn_count(&ready), 3);
    assert_eq!(p.checks().len(), 2);
    let b = ready["current_test_attempts"][&p.request].as_str().unwrap();
    assert_eq!(ready["test_attempts"][&p.attempt]["repair_attempt_id"], b);
    assert_eq!(ready["test_attempts"][b]["report"]["outcome"], "passed");
}

#[test]
fn late_failure_from_a_replaced_goal_keeps_its_evidence_and_spends_no_new_goal_turns() {
    let p = Pair::new("fix");
    fs::write(p.dev.dir.join("hold-report"), "").unwrap();
    p.start(5, 5);
    wait(&p.dev, &p.tester, |_| p.checks().len() == 1);
    fs::remove_file(p.build.dir.join("request.json")).unwrap();
    pilot(&p.build, FEATURE, 3);
    let next = wait(&p.build, FEATURE, |s| {
        turn_count(s) == 2 && s["active"].is_null()
    });
    fs::remove_file(p.dev.dir.join("hold-report")).unwrap();
    let after = wait(&p.build, FEATURE, |s| {
        s["test_attempts"][&p.attempt]["report"]["output"] == FAILURE
    });
    assert_eq!(after["turns"], next["turns"]);
    assert_eq!(after["pilot"], next["pilot"]);
    assert!(after["test_attempts"][&p.attempt]["repair_attempt_id"].is_null());
    assert!(after["latest_test_failure"].is_null());
    assert_eq!(after["inbox"], json!([]));
    assert_eq!(p.checks().len(), 1);
}

/// Strip fields introduced in version six while preserving version five's history,
/// queued inputs, exact wire message IDs, and receipt journal.
fn v5_catalog(host: &Orb, thread: &str) -> Value {
    let path = host.dir.join("state.json");
    let mut saved: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    saved["version"] = json!(5);
    let thread = saved["threads"][thread].as_object_mut().unwrap();
    thread.remove("current_test_attempts");
    thread.remove("latest_test_failure");
    for attempt in thread["test_attempts"]
        .as_object_mut()
        .unwrap()
        .values_mut()
    {
        let fields = attempt.as_object_mut().unwrap();
        fields.remove("last_hops");
        fields.remove("repair_attempt_id");
    }
    saved
}

#[tokio::test]
async fn an_in_flight_v5_manual_replacement_reaches_the_tester_and_replays_by_its_original_id() {
    let mut p = Pair::new("fix");
    p.dev.run(&["--thread", &p.tester, "pause"]);
    p.build.run(&["say", "Check A"]);
    wait(&p.dev, &p.tester, |s| {
        s["test_attempts"][&p.attempt].is_object()
    });
    wait(&p.build, FEATURE, |s| s["outbox"] == json!([]));
    p.dev.stop();

    let path = p.build.dir.join("request.json");
    let mut request: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let project = p.build.dir.join("work");
    fs::write(project.join("callback"), EXPECTED).unwrap();
    git(&project, &["commit", "-am", "manual replacement"]);
    let b = Uuid::new_v4().to_string();
    request["test"]["attempt_id"] = json!(b);
    request["test"]["revision"]["commit"] = json!(git(&project, &["rev-parse", "HEAD"]));
    request["test"]["artifacts"]["release"]["base64"] = json!("djI=");
    fs::write(path, request.to_string()).unwrap();
    p.build.run(&["say", "Test B instead"]);
    wait(&p.build, FEATURE, |s| {
        s["outbox"][0]["test"]["attempt_id"] == b && s["active"].is_null()
    });
    p.build.stop();

    let mut sender = v5_catalog(&p.build, FEATURE);
    let msg = &mut sender["threads"][FEATURE]["outbox"][0];
    assert_eq!(
        msg["test"].as_object_mut().unwrap().remove("supersedes"),
        Some(json!(p.attempt))
    );
    let raw = msg.clone();
    let source = p.build.dir.join("state.json");
    let old_outbox = serde_json::to_vec(&sender).unwrap();
    fs::write(&source, &old_outbox).unwrap();
    fs::write(
        p.dev.dir.join("state.json"),
        serde_json::to_vec(&v5_catalog(&p.dev, &p.tester)).unwrap(),
    )
    .unwrap();
    p.dev.start();

    // First deliver to a tester that knows only A. Then restore the sender snapshot
    // from before the receipt, leaving the tester's committed receipt in place.
    for replay in [false, true] {
        if replay {
            p.build.stop();
            fs::write(&source, &old_outbox).unwrap();
        }
        p.build.start();
        wait(&p.build, FEATURE, |s| s["outbox"] == json!([]));
        let received = state(&p.dev, &p.tester);
        assert_eq!(received["current_test_attempts"][&p.request], b);
        assert_eq!(delivery(&received, &b, "request"), raw);
        assert_eq!(turn_count(&received), 0);
        let ack = redeliver(&p.build, &raw).await;
        assert_eq!(
            ack["result"]["message"]["metadata"]["receiptFor"], raw["id"],
            "{ack}"
        );
    }
    p.dev.run(&["--thread", &p.tester, "resume"]);
    let ready = wait(&p.build, FEATURE, |s| {
        s["status_label"] == "Ready for review"
    });
    assert_eq!(ready["test_attempts"][&b]["report"]["outcome"], "passed");
    assert_eq!(p.checks().len(), 1);
    assert_eq!(turn_count(&state(&p.dev, &p.tester)), 1);
}

#[test]
fn an_in_flight_v5_supply_resumes_the_same_attempt_and_exhausts_the_real_peer_depth() {
    let mut p = Pair::new("fix");
    p.build.run(&["pause"]);
    let path = p.build.dir.join("request.json");
    let mut request: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    request["test"]["artifacts"]["common"] = json!({"path":"missing-fixture"});
    fs::write(&path, request.to_string()).unwrap();
    p.build.run(&["say", "Check A"]);
    wait(&p.build, FEATURE, |s| {
        s["test_attempts"][&p.attempt]["missing"].is_string()
    });
    wait(&p.dev, &p.tester, |s| s["outbox"] == json!([]));
    p.dev.stop();
    fs::write(
        path,
        json!({"to":p.tester, "test":{"action":"supply", "request_id":p.request,
        "attempt_id":p.attempt, "artifacts":{"common":{"base64":"a2VlcA=="}}}})
        .to_string(),
    )
    .unwrap();
    p.build.run(&["say", "Provide the missing fixture"]);
    wait(&p.build, FEATURE, |s| {
        s["outbox"][0]["test"]["action"] == "supply" && s["active"].is_null()
    });
    p.build.stop();

    let mut sender = v5_catalog(&p.build, FEATURE);
    let msg = &mut sender["threads"][FEATURE]["outbox"][0];
    assert_eq!(msg["hops"], 3);
    msg["hops"] = json!(1); // The old sender counted from the operator's supply turn.
    let original = msg.clone();
    fs::write(
        p.build.dir.join("state.json"),
        serde_json::to_vec(&sender).unwrap(),
    )
    .unwrap();
    fs::write(
        p.dev.dir.join("state.json"),
        serde_json::to_vec(&v5_catalog(&p.dev, &p.tester)).unwrap(),
    )
    .unwrap();

    p.dev.start();
    p.build.start();
    let stopped = wait(&p.build, FEATURE, |s| {
        s["needs_you"]["reason"] == "reply_limit"
    });
    assert_eq!(stopped["test_attempts"][&p.attempt]["last_hops"], 4);
    assert_eq!(
        stopped["test_attempts"][&p.attempt]["report"]["output"],
        FAILURE
    );
    assert!(stopped["test_attempts"][&p.attempt]["repair_attempt_id"].is_null());
    assert_eq!(turn_count(&stopped), 2);
    let checked = state(&p.dev, &p.tester);
    assert_eq!(delivery(&checked, &p.attempt, "supply"), original);
    assert_eq!(checked["needs_you"]["reason"], "reply_limit");
    assert_eq!(turn_count(&checked), 2);
    assert_eq!(p.checks().len(), 1);
}
