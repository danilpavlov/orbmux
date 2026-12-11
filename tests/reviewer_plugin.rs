mod common;
#[path = "common/tmux.rs"]
mod tmux;

use common::Orb;
use reqwest::{Client, RequestBuilder, StatusCode};
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    process::{Command, Stdio},
    thread::sleep,
    time::{Duration, Instant},
};
use tmux::Tmux;
use uuid::Uuid;

const RESULTS: &str = "/plugins/review/v1/results";
const CALLBACK: &str = "callback-reviewer-token";
const RELEASE: &str = "release-reviewer-token";

fn review_orb(reviewers: Option<Value>) -> (Orb, String) {
    let mut orb = Orb::new();
    let mut config: Value = serde_json::from_slice(&fs::read(&orb.config).unwrap()).unwrap();
    config["worker"] = json!([
        "python3",
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/manual_review_worker.py"
        )
    ]);
    if let Some(reviewers) = reviewers {
        config["reviewers"] = reviewers;
    }
    let url = format!("http://{}", config["listen"].as_str().unwrap());
    fs::write(&orb.config, config.to_string()).unwrap();
    orb.start();
    (orb, url)
}

fn submitted(orb: &Orb, thread: &str) -> String {
    let deadline = Instant::now() + Duration::from_secs(6);
    loop {
        let state = orb.run(&["--thread", thread, "status"]);
        if state["summary"]["status"] == "ready_for_review" && state["active"].is_null() {
            return state["result_id"].as_str().unwrap().to_owned();
        }
        assert!(Instant::now() < deadline, "last thread state: {state}");
        sleep(Duration::from_millis(20));
    }
}

fn plugin(url: &str, token: &str, args: &[&str], input: Option<&Value>) -> Value {
    let mut child = Command::new("python3")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/reviewer_plugin.py"
        ))
        .arg(url)
        .args(args)
        .env("REVIEWER_TOKEN", token)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    if let Some(input) = input {
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.to_string().as_bytes())
            .unwrap();
    }
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "reviewer: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

fn http() -> Client {
    Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap()
}

async fn get(url: &str, thread: &str) -> Value {
    http()
        .get(url)
        .query(&[("thread", thread)])
        .bearer_auth(CALLBACK)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap()
}

async fn status(request: RequestBuilder) -> StatusCode {
    request.send().await.unwrap().status()
}

#[tokio::test]
async fn independent_reviewers_publish_to_the_version_they_tested() {
    let (mut orb, url) = review_orb(Some(
        json!({"Callback QA": CALLBACK, "Release QA": RELEASE}),
    ));
    let repo = orb.dir.join("callback checkout");
    assert!(
        Command::new("git")
            .args(["init", "--quiet", "--template=", "-b", "callbacks"])
            .arg(&repo)
            .status()
            .unwrap()
            .success()
    );
    let accepted = repo.join("accepted-links");
    fs::write(&accepted, "active\nexpired\n").unwrap();
    fs::write(
        repo.join("test_callback.py"),
        r#"from pathlib import Path
import unittest

class Callback(unittest.TestCase):
    def setUp(self):
        self.links = Path("accepted-links").read_text().splitlines()

    def test_valid(self):
        self.assertIn("active", self.links)

    def test_expired(self):
        self.assertNotIn("expired", self.links, "expired callback accepted")
"#,
    )
    .unwrap();
    let parked = orb.run(&[
        "park",
        "initial callback",
        "--session",
        "buildbox/feature",
        "--name",
        "Callback",
        "--private-checkout",
        repo.to_str().unwrap(),
    ]);
    let thread = format!("devbox/{}", parked["thread_id"].as_str().unwrap());
    orb.run(&["--thread", &thread, "send"]);
    let first = submitted(&orb, &thread);
    let results = format!("{url}{RESULTS}");
    let first_url = format!("{results}/{first}");
    let detail = get(&first_url, &thread).await;
    assert_eq!(detail["text"], "Checks passed for initial callback");
    assert_eq!(detail["execution_host"], "devbox");
    assert_eq!(detail["session_host"], "buildbox");
    assert_eq!(detail["directory"], json!(repo));
    assert_eq!(
        detail["checkout"],
        json!({"root": repo, "branch": "callbacks"})
    );

    let check = |token: &str, name: &str, case: &str| {
        plugin(&url, token, &["check", &thread, name, case], None)
    };
    let publish = |token: &str, checked: &Value| plugin(&url, token, &["publish"], Some(checked));
    let smoke = check(
        CALLBACK,
        "Callback smoke",
        "test_callback.Callback.test_valid",
    );
    let expiry = check(
        CALLBACK,
        "Expired link",
        "test_callback.Callback.test_expired",
    );
    let delayed = check(
        RELEASE,
        "Late expiry check",
        "test_callback.Callback.test_expired",
    );
    let pass = publish(CALLBACK, &smoke);
    let fail = publish(CALLBACK, &expiry);
    assert_eq!(pass["outcome"], "passed");
    assert_eq!(pass["reviewer"], "Callback QA");
    assert!(pass["text"].as_str().unwrap().contains("OK"));
    assert_eq!(fail["outcome"], "failed");
    assert!(
        fail["text"]
            .as_str()
            .unwrap()
            .contains("expired callback accepted")
    );
    assert_eq!(submitted(&orb, &thread), first);
    assert_eq!(publish(CALLBACK, &smoke), pass);

    fs::write(&accepted, "active\n").unwrap();
    orb.run(&["--thread", &thread, "say", "revised callback"]);
    let second = submitted(&orb, &thread);
    assert_ne!(first, second);
    let late = publish(RELEASE, &delayed);
    assert_eq!(late["reviewer"], "Release QA");
    orb.stop();
    orb.start();
    let rows = get(&results, &thread).await;
    let rows = rows.as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert!(
        rows.iter()
            .any(|r| r["result_id"] == first && r["current"] == false)
    );
    assert!(
        rows.iter()
            .any(|r| r["result_id"] == second && r["current"] == true)
    );
    assert_eq!(
        get(&first_url, &thread).await["findings"],
        json!([pass, fail, late])
    );
    let current = get(&format!("{results}/{second}"), &thread).await;
    assert_eq!(current["findings"], json!([]));
    assert_eq!(current["thread_status"], "ready_for_review");
    let retest = check(
        RELEASE,
        "Expiry retest",
        "test_callback.Callback.test_expired",
    );
    assert_eq!(retest["result_id"], second);
    assert_eq!(publish(RELEASE, &retest)["outcome"], "passed");
    assert_eq!(submitted(&orb, &thread), second);

    let tm = Tmux(orb.dir.join("review.sock"));
    tm.run(&[
        "-f",
        "/dev/null",
        "new-session",
        "-d",
        "-x",
        "120",
        "-y",
        "90",
        "-s",
        "feature",
    ]);
    let pane = tm.dashboard(&orb, &["--thread", &thread]);
    tm.shows(&pane, "[Accept]");
    let frame = tm.run(&["capture-pane", "-p", "-t", &pane]);
    let initial = frame.find("Checks passed for initial callback").unwrap();
    let late_report = frame.find("Late expiry check").unwrap();
    let revised = frame.find("Checks passed for revised callback").unwrap();
    assert!(initial < late_report && late_report < revised, "{frame}");
    assert!(revised < frame.find("Expiry retest").unwrap(), "{frame}");
    for label in [
        "Callback smoke",
        "Passed",
        "Failed",
        "Callback QA",
        "Release QA",
        "expired callback accepted",
    ] {
        assert!(frame.contains(label), "{label} missing from {frame}");
    }
    tm.keys(&pane, &["Enter"]);
    tm.shows(&pane, "Done");
    assert_eq!(
        orb.run(&["--thread", &thread, "status"])["accepted_result_id"],
        second
    );
    fs::rename(&repo, orb.dir.join("moved checkout")).unwrap();
    let unavailable = get(&first_url, &thread).await;
    assert!(unavailable["checkout_error"].is_string());
    assert_eq!(unavailable["findings"], json!([pass, fail, late]));
}

#[tokio::test]
async fn finding_identity_and_permissions_are_scoped_to_the_result_and_reviewer() {
    let (orb, url) = review_orb(Some(json!({"Callback QA": CALLBACK})));
    let thread = "devbox/default";
    orb.run(&["say", "a plain directory"]);
    let id = submitted(&orb, thread);
    let result = format!("{url}{RESULTS}/{id}");
    let findings = format!("{result}/findings");
    let client = http();
    let detail = get(&result, thread).await;
    assert_eq!(detail["directory"], json!(orb.dir.join("work")));
    assert!(detail["checkout"].is_null());
    let report = json!({"id": Uuid::new_v4(), "name": "Unit tests", "outcome": "passed", "text": "All passed"});
    let post = |target: &str, report: &Value| {
        client
            .post(&findings)
            .query(&[("thread", target)])
            .bearer_auth(CALLBACK)
            .json(report)
    };
    let other = orb.run(&[
        "park",
        "another task",
        "--session",
        "devbox/feature",
        "--name",
        "Other",
    ]);
    let other = format!("devbox/{}", other["thread_id"].as_str().unwrap());
    assert_eq!(status(post(&other, &report)).await, StatusCode::NOT_FOUND);
    assert_eq!(
        status(
            client
                .get(&result)
                .query(&[("thread", &other)])
                .bearer_auth(CALLBACK)
        )
        .await,
        StatusCode::NOT_FOUND
    );
    assert_eq!(get(&format!("{url}{RESULTS}"), &other).await, json!([]));

    let mut spoofed = report.clone();
    spoofed["reviewer"] = json!("Somebody else");
    assert!(status(post(thread, &spoofed)).await.is_client_error());
    assert_eq!(
        status(
            client
                .post(format!("{url}/control"))
                .bearer_auth(CALLBACK)
                .json(&json!({"action": "accept", "result_id": id}))
        )
        .await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        status(
            client
                .post(&findings)
                .query(&[("thread", thread)])
                .bearer_auth("paired-test-token")
                .json(&report)
        )
        .await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(get(&result, thread).await["findings"], json!([]));

    let scratch = orb.dir.join("state.json.tmp");
    fs::create_dir(&scratch).unwrap();
    assert_eq!(
        status(post(thread, &report)).await,
        StatusCode::INTERNAL_SERVER_ERROR
    );
    assert_eq!(get(&result, thread).await["findings"], json!([]));
    fs::remove_dir(&scratch).unwrap();
    let (a, b) = tokio::join!(post(thread, &report).send(), post(thread, &report).send());
    let mut statuses = [a.unwrap().status(), b.unwrap().status()];
    statuses.sort();
    assert_eq!(statuses, [StatusCode::OK, StatusCode::CREATED]);
    let mut changed = report.clone();
    changed["outcome"] = json!("failed");
    assert_eq!(status(post(thread, &changed)).await, StatusCode::CONFLICT);
    let detail = get(&result, thread).await;
    assert_eq!(detail["findings"].as_array().unwrap().len(), 1);
    assert_eq!(detail["findings"][0]["outcome"], "passed");
    assert_eq!(submitted(&orb, thread), id);
}

#[tokio::test]
async fn versions_submitted_in_one_turn_keep_each_reviewers_findings_separate() {
    let (orb, url) = review_orb(Some(
        json!({"Callback QA": CALLBACK, "Release QA": RELEASE}),
    ));
    fs::write(orb.dir.join("work/revise"), "").unwrap();
    orb.run(&["say", "Revise the submission"]);
    let thread = "devbox/default";
    let current = submitted(&orb, thread);
    let results = format!("{url}{RESULTS}");
    let rows = get(&results, thread).await;
    let rows = rows.as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["turn_id"], rows[1]["turn_id"]);
    let previous = rows.iter().find(|r| r["current"] == false).unwrap()["result_id"]
        .as_str()
        .unwrap();
    let report =
        json!({"id": Uuid::new_v4(), "name": "Smoke", "outcome": "passed", "text": "Suite passed"});
    let post = |id: &str, token: &str| {
        http()
            .post(format!("{results}/{id}/findings"))
            .query(&[("thread", thread)])
            .bearer_auth(token)
            .json(&report)
    };
    assert_eq!(status(post(previous, CALLBACK)).await, StatusCode::CREATED);
    assert_eq!(status(post(previous, RELEASE)).await, StatusCode::CREATED);
    assert_eq!(status(post(&current, RELEASE)).await, StatusCode::CREATED);
    let first = get(&format!("{results}/{previous}"), thread).await;
    let second = get(&format!("{results}/{current}"), thread).await;
    assert_eq!(first["text"], "First");
    assert_eq!(second["text"], "Revised");
    assert_eq!(first["findings"].as_array().unwrap().len(), 2);
    assert_eq!(second["findings"].as_array().unwrap().len(), 1);
    assert_eq!(second["findings"][0]["reviewer"], "Release QA");
}

#[test]
fn a_reviewer_cannot_share_a_credential_with_another_role_or_reviewer() {
    let (orb, _) = review_orb(None);
    let mut config: Value = serde_json::from_slice(&fs::read(&orb.config).unwrap()).unwrap();
    for reviewers in [
        json!({"Callback QA": config["control_token"]}),
        json!({"Callback QA": config["peer"]["token"]}),
        json!({"Callback QA": CALLBACK, "Release QA": CALLBACK}),
    ] {
        config["reviewers"] = reviewers;
        fs::write(&orb.config, config.to_string()).unwrap();
        assert!(
            !orb.command()
                .arg("status")
                .output()
                .unwrap()
                .status
                .success()
        );
    }
}

#[tokio::test]
async fn manual_review_works_without_a_configured_plugin() {
    let (mut orb, url) = review_orb(None);
    orb.run(&["say", "manual review"]);
    let id = submitted(&orb, "devbox/default");
    assert_eq!(
        status(http().get(format!("{url}{RESULTS}")).bearer_auth(CALLBACK)).await,
        StatusCode::UNAUTHORIZED
    );
    orb.run(&["accept", &id]);
    orb.stop();
    orb.start();
    let state = orb.run(&["status"]);
    assert_eq!(state["summary"]["status"], "done");
    assert_eq!(state["accepted_result_id"], id);
}
