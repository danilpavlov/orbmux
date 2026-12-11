mod common;
#[allow(dead_code)]
#[path = "common/hosts.rs"]
mod hosts;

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
const WORKER: &str = r#"
import json, pathlib, sys, uuid
r = json.load(sys.stdin)
i = r["input"]
msg = None
if i["source"] == "user" and i["text"].startswith("{"):
    msg = json.loads(i["text"])
elif r.get("test_run") and i["source"] == "peer" and (pathlib.Path(sys.argv[1]) / "ask-before-run").exists():
    print(json.dumps({"outcome":"needs_human", "text":"Run the callback check?", "peer_message":None}))
    sys.exit(0)
elif r.get("test_run"):
    run = r["test_run"]
    observed = pathlib.Path("callback").read_text()
    fixture = pathlib.Path(run["artifacts"]["expired"]).read_text()
    with (pathlib.Path(sys.argv[1]) / "checks.jsonl").open("a") as log:
        print(json.dumps([observed, fixture, str(pathlib.Path.cwd())]), file=log)
    passed = observed == fixture
    test = dict(request_id=run["request_id"], attempt_id=run["attempt_id"], action="report",
                tested=run["tested"], checks=["expired callback"], outcome="passed" if passed else "failed",
                output="" if passed else f"expired callback: expected {fixture}, got {observed}")
    msg = {"to":run["requester"], "test":test}
elif r.get("teammate_test") and (pathlib.Path(sys.argv[1]) / "auto").exists():
    incoming = r["teammate_test"]
    if incoming["action"] == "needs_input":
        assert r["test_spec"]["check"] == "expired callback"
        update = json.loads((pathlib.Path(sys.argv[1]) / "auto").read_text())
        test = dict(request_id=incoming["request_id"], attempt_id=incoming["attempt_id"], action="supply",
                    artifacts={"expired":update})
        msg = {"to":i["from"], "test":test}
    elif incoming["action"] == "report":
        test = dict(request_id=incoming["request_id"], attempt_id=str(uuid.uuid4()), action="request",
                    revision={"kind":"shared"}, check="try another", expected="replacement")
        msg = {"to":i["from"], "test":test}
submit = i["source"] == "user" and (pathlib.Path(sys.argv[1]) / "submit").exists()
print(json.dumps({"outcome":"done" if submit else "continue","text":"Checked input","peer_message":msg}))
"#;

fn worker_host(name: &str, ancestors: &[&str]) -> Orb {
    let orb = orb(name, ancestors);
    let mut cfg = config(&orb);
    cfg["provider"] = json!("command");
    cfg["worker"] = json!(["python3", "-c", WORKER, orb.dir]);
    save(&orb, cfg);
    orb
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "commit.gpgSign=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim_end().into()
}

fn repository(root: &Path) -> String {
    git(root, &["init", "--template=", "-b", "main"]);
    fs::write(root.join("callback"), "announced").unwrap();
    git(root, &["add", "callback"]);
    git(root, &["commit", "-m", "announced revision"]);
    git(root, &["rev-parse", "HEAD"])
}

fn park(owner: &Orb, host: &str, session: &str) -> String {
    let row = owner.run(&[
        "park",
        "Ready",
        "--host",
        host,
        "--session",
        session,
        "--name",
        "Tester",
    ]);
    format!("{host}/{}", row["thread_id"].as_str().unwrap())
}

fn state(orb: &Orb, thread: &str) -> Value {
    orb.run(&["--thread", thread, "status"])
}

fn wait(orb: &Orb, thread: &str, predicate: impl Fn(&Value) -> bool) -> Value {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let current = state(orb, thread);
        if predicate(&current) {
            return current;
        }
        assert!(
            Instant::now() < deadline,
            "last state of {thread}: {current}"
        );
        sleep(Duration::from_millis(35));
    }
}

fn say(orb: &Orb, sender: &str, to: &str, test: Value) {
    orb.run(&[
        "--thread",
        sender,
        "say",
        &json!({"to":to,"test":test}).to_string(),
    ]);
}

fn checks(orb: &Orb) -> Vec<Value> {
    fs::read_to_string(orb.dir.join("checks.jsonl"))
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[test]
fn answering_a_command_testers_question_resumes_the_same_attempt_after_restart() {
    let mut host = worker_host("buildbox", &[]);
    let project = host.dir.join("work");
    let commit = repository(&project);
    host.start();
    let tester = park(&host, "buildbox", FEATURE);
    fs::write(host.dir.join("ask-before-run"), "").unwrap();
    let attempt = Uuid::new_v4().to_string();
    say(
        &host,
        FEATURE,
        &tester,
        json!({"action":"request", "request_id":Uuid::new_v4(),"attempt_id":attempt,
        "revision":{"kind":"git","repository":project,"ref":"main","commit":commit},
        "check":"expired callback","expected":"announced","artifacts":{"expired":{"path":"callback"}}}),
    );
    let pending = wait(&host, &tester, |s| {
        s["summary"]["pending_request"].is_object()
    });
    let question = &pending["summary"]["pending_request"];
    assert!(checks(&host).is_empty());
    host.stop();
    host.start();
    fs::write(project.join("callback"), "different local contents").unwrap();
    host.run(&[
        "--thread",
        &tester,
        "answer",
        question["turn_id"].as_str().unwrap(),
        question["id"].as_str().unwrap(),
        "Run it",
    ]);
    let complete = wait(&host, &tester, |s| s["turns"][1]["outcome"].is_object());
    assert_eq!(
        complete["test_attempts"][&attempt]["report"]["tested"],
        commit
    );
    let reported = wait(&host, FEATURE, |s| {
        s["test_attempts"][&attempt]["report"].is_object()
    });
    let receipt = reported["peer_receipts"]
        .as_object()
        .unwrap()
        .values()
        .find(|r| r["message"]["test"]["action"] == "report")
        .unwrap();
    assert_eq!(receipt["message"]["hops"], 2);
    assert_eq!(checks(&host).len(), 1);
    assert_eq!(checks(&host)[0][0], "announced");
}

#[tokio::test]
async fn missing_fixture_is_clarified_on_the_original_attempt_then_the_pinned_commit_runs_once() {
    let mut build = worker_host("buildbox", &[]);
    let mut dev = worker_host("devbox", &["buildbox"]);
    link(&build, &dev);
    let project = build.dir.join("work");
    let commit = repository(&project);
    fs::write(project.join("callback"), "future ref tip").unwrap();
    git(&project, &["commit", "-am", "advance the ref"]);
    repository(&dev.dir.join("work"));
    fs::write(dev.dir.join("work/callback"), "tester local edit").unwrap();
    dev.start();
    build.start();
    let tester = park(&build, "devbox", FEATURE);
    let request = Uuid::new_v4().to_string();
    let attempt = Uuid::new_v4().to_string();
    say(
        &build,
        FEATURE,
        &tester,
        json!({
            "action":"request","request_id":request,"attempt_id":attempt,
            "revision":{"kind":"git","repository":project,"ref":"refs/heads/main","commit":commit},
            "check":"expired callback","setup":"use the expired fixture","expected":"replacement",
            "artifacts":{"expired":{"path":"fixtures/expired"}}
        }),
    );
    let sent = wait(&build, FEATURE, |s| !s["turns"][0]["outcome"].is_null());
    assert_eq!(
        sent["turns"][0]["outcome"]["kind"], "completed",
        "worker must be able to request a teammate test: {}",
        sent["needs_you"]
    );
    let clarified = wait(&build, FEATURE, |s| {
        s["test_attempts"][&attempt]["missing"].is_string()
    });
    assert_eq!(clarified["peers"], json!([]));
    assert!(
        clarified["test_attempts"][&attempt]["missing"]
            .as_str()
            .unwrap()
            .contains("expired")
    );
    assert!(checks(&dev).is_empty());

    dev.stop();
    say(
        &build,
        FEATURE,
        &tester,
        json!({
            "action":"supply","request_id":request,"attempt_id":attempt,
            "artifacts":{"expired":{"base64":"cmVwbGFjZW1lbnQ="}}
        }),
    );
    let queued = wait(&build, FEATURE, |s| {
        s["outbox"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["test"]["action"] == "supply")
    });
    let supply = queued["outbox"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["test"]["action"] == "supply")
        .unwrap();
    build.stop();
    dev.start();
    // Deliver the in-flight message using the real host link while its sender
    // is down. The sender cannot record this receipt and will replay on restart.
    let cfg = config(&dev);
    let wire = json!({"jsonrpc":"2.0","id":"lost-reply","method":"SendMessage","params":{"message":{
        "role":"ROLE_USER","messageId":supply["id"],"contextId":tester,
        "metadata":{"from":FEATURE,"to":tester,"hops":supply["hops"]},
        "parts":[{"mediaType":"application/vnd.orbmux.teammate-test+json","data":supply["test"]}]
    }}});
    let deliver = |wire: Value| {
        reqwest::Client::new()
            .post(format!(
                "http://{}/teammates/tests/a2a",
                cfg["listen"].as_str().unwrap()
            ))
            .query(&[("thread", tester.as_str()), ("session", FEATURE)])
            .header("x-orbmux-host-path", "buildbox/devbox")
            .bearer_auth(cfg["parent"]["token"].as_str().unwrap())
            .header("A2A-Version", "1.0")
            .json(&wire)
            .send()
    };
    let receipt: Value = deliver(wire.clone()).await.unwrap().json().await.unwrap();
    assert_eq!(
        receipt["result"]["message"]["metadata"]["receiptFor"], supply["id"],
        "{receipt}"
    );
    wait(&dev, &tester, |s| {
        s["test_attempts"][&attempt]["report"].is_object() && s["active"].is_null()
    });
    dev.stop();
    dev.start();
    let mut conflicting = wire;
    conflicting["params"]["message"]["parts"][0]["data"]["artifacts"]["expired"]["base64"] =
        json!("Yg==");
    let refused: Value = deliver(conflicting).await.unwrap().json().await.unwrap();
    assert!(refused["error"].is_object());
    build.start();
    let result = wait(&build, FEATURE, |s| {
        s["test_attempts"][&attempt]["report"].is_object()
    });
    let saved = &result["test_attempts"][&attempt];
    assert_eq!(saved["request_id"], request);
    assert_eq!(saved["tester"], tester);
    assert_eq!(
        saved["report"],
        json!({"tested":commit, "checks":["expired callback"],"outcome":"failed",
        "output":"expired callback: expected replacement, got announced"})
    );
    assert_eq!(checks(&dev).len(), 1);
    assert_eq!(checks(&dev)[0][0], "announced");
    wait(&build, FEATURE, |s| s["outbox"] == json!([]));
    let finished = wait(&dev, &tester, |s| s["outbox"] == json!([]));
    assert_eq!(finished["turns"].as_array().unwrap().len(), 2);
    assert_eq!(
        finished["history"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["kind"] == "peer_received" && e["peer"]["id"] == supply["id"])
            .count(),
        1
    );
    assert_eq!(
        fs::read_to_string(dev.dir.join("work/callback")).unwrap(),
        "tester local edit"
    );
    assert!(result["result_id"].is_null());
}

#[test]
fn shared_tests_see_dirty_files_and_outsiders_cannot_deliver_the_same_check() {
    let mut host = worker_host("buildbox", &[]);
    let work = host.dir.join("work");
    let commit = repository(&work);
    fs::write(work.join("callback"), "live edit").unwrap();
    fs::write(work.join("expired"), "live edit").unwrap();
    host.start();
    let tester = park(&host, "buildbox", FEATURE);
    let outsider = park(&host, "buildbox", "buildbox/other");
    let attempt = Uuid::new_v4().to_string();
    let test = json!({"action":"request","request_id":Uuid::new_v4(),"attempt_id":attempt,
        "revision":{"kind":"shared"},"check":"expired callback","expected":"live edit",
        "artifacts":{"expired":{"path":"expired"}}});
    say(&host, &outsider, &tester, test.clone());
    let refused = wait(&host, &outsider, |s| !s["turns"][0]["outcome"].is_null());
    assert_eq!(refused["turns"][0]["outcome"]["kind"], "failed");
    assert!(
        refused["needs_you"]["text"]
            .as_str()
            .unwrap()
            .contains("feature")
    );
    fs::write(host.dir.join("submit"), "").unwrap();
    say(&host, FEATURE, &tester, test);
    let done = wait(&host, FEATURE, |s| {
        s["test_attempts"][&attempt]["report"].is_object()
    });
    let report = &done["test_attempts"][&attempt]["report"];
    assert!(report["tested"].as_str().unwrap().contains(&commit));
    assert!(report["tested"].as_str().unwrap().contains("dirty"));
    assert_eq!(report["outcome"], "passed");
    assert_eq!(done["summary"]["status"], "ready_for_review");
    assert!(done["accepted_result_id"].is_null());
    assert_eq!(checks(&host), [json!(["live edit", "live edit", work])]);
    let recipient = state(&host, &tester);
    assert_eq!(recipient["turns"].as_array().unwrap().len(), 1);
    assert_eq!(recipient["turns"][0]["input"]["from"], FEATURE);
}

#[test]
fn automatic_clarification_can_supply_a_pinned_dataset_and_the_fifth_peer_message_stops() {
    let mut host = worker_host("buildbox", &[]);
    repository(&host.dir.join("work"));
    let data = host.dir.join("dataset");
    fs::create_dir(&data).unwrap();
    let pin = repository(&data);
    fs::write(data.join("callback"), "later dataset").unwrap();
    git(&data, &["commit", "-am", "revise dataset"]);
    fs::write(
        host.dir.join("auto"),
        json!({"revision":{"repository":data,"ref":"main","commit":pin},"path":"callback"})
            .to_string(),
    )
    .unwrap();
    host.start();
    let tester = park(&host, "buildbox", FEATURE);
    let attempt = Uuid::new_v4().to_string();
    say(
        &host,
        FEATURE,
        &tester,
        json!({"action":"request","request_id":Uuid::new_v4(),"attempt_id":attempt,
        "revision":{"kind":"shared"},"check":"expired callback","expected":"announced",
        "artifacts":{"expired":{"path":"missing-file"}}}),
    );
    let stopped = wait(&host, FEATURE, |s| {
        s["needs_you"]["reason"] == "reply_limit"
    });
    assert_eq!(
        stopped["test_attempts"][&attempt]["report"]["outcome"],
        "passed"
    );
    assert_eq!(stopped["test_attempts"].as_object().unwrap().len(), 1);
    assert_eq!(checks(&host).len(), 1);
    assert_eq!(checks(&host)[0][1], "announced");
    let depths: Vec<_> = stopped["turns"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["input"]["hops"].as_u64().unwrap())
        .collect();
    assert_eq!(depths, [0, 2, 4]);
}

#[test]
fn a_native_tester_waits_for_operator_approval_and_spends_its_last_peer_turn_once() {
    let mut build = worker_host("buildbox", &[]);
    let mut dev = orb("devbox", &["buildbox"]);
    link(&build, &dev);
    let mut cfg = config(&dev);
    cfg["worker"] = json!([
        "python3",
        "-B",
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/teammate_test_codex.py"
        ),
        dev.dir
    ]);
    save(&dev, cfg);
    dev.start();
    build.start();
    let tester = park(&build, "devbox", FEATURE);
    dev.run(&[
        "--thread",
        &tester,
        "autopilot",
        "Check builds",
        "--every",
        "86400",
        "--turns",
        "2",
    ]);
    let pending = wait(&dev, &tester, |s| {
        s["summary"]["pending_request"]["id"] == "human"
    });
    let turn = pending["active"]["id"].as_str().unwrap();
    let submit = |attempt: &str| {
        say(
            &build,
            FEATURE,
            &tester,
            json!({"action":"request","request_id":Uuid::new_v4(),"attempt_id":attempt,
        "revision":{"kind":"build","version":"build-42","artifact":"release"},"check":"inspect release","expected":"42",
        "artifacts":{"release":{"base64":"NDI="}}}),
        )
    };
    let a = Uuid::new_v4().to_string();
    submit(&a);
    let queued = wait(&dev, &tester, |s| s["test_attempts"][&a].is_object());
    assert_eq!(queued["summary"]["pending_request"]["id"], "human");
    assert_eq!(queued["pilot"]["turns_left"], 1);
    assert!(checks(&dev).is_empty());
    dev.run(&["--thread", &tester, "approve", turn, "human"]);
    let approval = wait(&dev, &tester, |s| {
        s["summary"]["pending_request"]["id"] == "test-command"
    });
    assert!(checks(&dev).is_empty());
    dev.run(&[
        "--thread",
        &tester,
        "approve",
        approval["active"]["id"].as_str().unwrap(),
        "test-command",
    ]);
    let result = wait(&build, FEATURE, |s| {
        s["test_attempts"][&a]["report"].is_object()
    });
    assert_eq!(result["test_attempts"][&a]["report"]["outcome"], "passed");
    assert_eq!(result["test_attempts"][&a]["report"]["tested"], "build-42");
    let b = Uuid::new_v4().to_string();
    submit(&b);
    let stopped = wait(&dev, &tester, |s| s["test_attempts"][&b].is_object());
    assert_eq!(stopped["needs_you"]["reason"], "turn_limit");
    assert_eq!(stopped["turns"].as_array().unwrap().len(), 2);
    assert_eq!(checks(&dev), [json!("42")]);
}
