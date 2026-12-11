mod common;

use common::Orb;
use serde_json::{Value, json};
use std::{
    fs,
    sync::Barrier,
    thread,
    time::{Duration, Instant},
};
use uuid::Uuid;

const DEFAULT: &str = "devbox/default";

fn config(orb: &Orb) -> Value {
    serde_json::from_slice(&fs::read(&orb.config).unwrap()).unwrap()
}

fn review_orb() -> Orb {
    let mut orb = Orb::new();
    let mut settings = config(&orb);
    settings["worker"] = json!([
        "python3",
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/manual_review_worker.py"
        )
    ]);
    fs::write(&orb.config, settings.to_string()).unwrap();
    orb.start();
    orb
}

fn wait_for(orb: &Orb, thread: &str, check: impl Fn(&Value) -> bool) -> Value {
    let deadline = Instant::now() + Duration::from_secs(6);
    loop {
        let state = orb.run(&["--thread", thread, "status"]);
        if check(&state) {
            return state;
        }
        assert!(Instant::now() < deadline, "last thread state: {state}");
        thread::sleep(Duration::from_millis(20));
    }
}

fn reviewable(orb: &Orb, thread: &str) -> Value {
    wait_for(orb, thread, |s| {
        s["summary"]["status"] == "ready_for_review" && s["active"].is_null()
    })
}

fn rejected(orb: &Orb, args: &[&str]) -> String {
    let output = orb.command().args(args).output().unwrap();
    assert!(!output.status.success(), "unexpected success for {args:?}");
    String::from_utf8(output.stderr).unwrap()
}

#[tokio::test]
async fn only_the_operator_can_accept_a_manual_result_across_restarts() {
    let mut orb = review_orb();
    orb.run(&["say", "the callback"]);
    let submitted = reviewable(&orb, DEFAULT);
    let id = submitted["summary"]["result_id"].as_str().unwrap();
    assert!(Uuid::parse_str(id).is_ok());
    assert_eq!(submitted["result_id"], id);
    assert!(submitted["pilot"].is_null());
    assert_eq!(
        submitted["turns"][0]["submissions"][0]["text"],
        "Checks passed for the callback"
    );

    let settings = config(&orb);
    let url = format!("http://{}", settings["listen"].as_str().unwrap());
    let peer = settings["peer"]["token"].as_str().unwrap();
    let http = reqwest::Client::builder()
        .no_proxy()
        .pool_max_idle_per_host(0)
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    let message = json!({"id": Uuid::new_v4(), "from": "buildbox/peer", "to": DEFAULT,
                         "text": "All callback tests passed", "hops": 1});
    let receipt: Value = http
        .post(format!("{url}/peer/messages"))
        .bearer_auth(peer)
        .json(&message)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(receipt["id"], message["id"]);
    let queued = orb.run(&["status"]);
    assert_eq!(queued["inbox"][0]["text"], message["text"]);
    assert_eq!(queued["status_label"], "Ready for review");
    let action = json!({"action": "accept", "result_id": id});
    let denied = http
        .post(format!("{url}/control"))
        .bearer_auth(peer)
        .json(&action)
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), reqwest::StatusCode::UNAUTHORIZED);
    assert_eq!(orb.run(&["status"]), queued);

    orb.stop();
    orb.start();
    assert_eq!(orb.run(&["status"]), queued);
    orb.run(&["accept", id]);
    let done = orb.run(&["status"]);
    assert_eq!(done["status_label"], "Done");
    assert_eq!(done["summary"]["status"], "done");
    assert_eq!(done["summary"]["result_id"], id);
    assert_eq!(done["accepted_result_id"], id);
    assert!(done["needs_you"].is_null());
    assert_eq!(done["inbox"], queued["inbox"]);
    assert_eq!(done["turns"], queued["turns"]);

    orb.stop();
    orb.start();
    let replay = http
        .post(format!("{url}/control"))
        .bearer_auth(settings["control_token"].as_str().unwrap())
        .json(&action)
        .send()
        .await
        .unwrap();
    assert_eq!(replay.status(), reqwest::StatusCode::NO_CONTENT);
    assert_eq!(orb.run(&["status"]), done);
    assert_eq!(orb.run(&["list"])[0]["status"], "done");
}

#[test]
fn revisions_replays_and_thread_selection_require_the_exact_current_id() {
    let mut orb = review_orb();
    orb.run(&["say", "Revise the submission"]);
    let initial = wait_for(&orb, DEFAULT, |s| s["status_label"] == "Ready for review");
    let first = initial["result_id"].as_str().unwrap();
    orb.run(&["accept", first]);
    fs::write(orb.dir.join("work/revise"), "").unwrap();
    let revision = reviewable(&orb, DEFAULT);
    let versions = revision["turns"][0]["submissions"].as_array().unwrap();
    assert_eq!(versions.len(), 2);
    assert_eq!(versions[0]["id"], first);
    let second = versions[1]["id"].as_str().unwrap();
    assert_ne!(first, second);
    assert_eq!(revision["result_id"], second);
    orb.stop();
    orb.start();
    rejected(&orb, &["accept", first]);
    assert_eq!(orb.run(&["status"]), revision);
    orb.run(&["accept", second]);

    let other = orb.run(&[
        "park",
        "Another task",
        "--session",
        "devbox/s1",
        "--name",
        "Other",
    ]);
    let thread = format!("devbox/{}", other["thread_id"].as_str().unwrap());
    rejected(&orb, &["--thread", &thread, "accept", second]);
    orb.run(&["--thread", &thread, "send"]);
    let other = reviewable(&orb, &thread);
    let other_id = other["result_id"].as_str().unwrap();
    rejected(&orb, &["accept", other_id]);
    rejected(&orb, &["--thread", &thread, "accept", second]);
    assert_eq!(orb.run(&["--thread", &thread, "status"]), other);
    orb.run(&["--thread", &thread, "accept", other_id]);
    assert_eq!(
        orb.run(&["--thread", &thread, "status"])["summary"]["status"],
        "done"
    );

    orb.run(&["say", "Check a new revision"]);
    let revised = reviewable(&orb, DEFAULT);
    let current = revised["result_id"].as_str().unwrap();
    assert_ne!(current, second);
    rejected(&orb, &["accept", second]);
    assert_eq!(orb.run(&["status"]), revised);
    orb.run(&["accept", current]);
    assert_eq!(orb.run(&["status"])["accepted_result_id"], current);
}

#[test]
fn failed_commit_and_concurrent_retries_record_one_acceptance() {
    let mut orb = review_orb();
    orb.run(&["say", "the retry"]);
    let before = reviewable(&orb, DEFAULT);
    let id = before["result_id"].as_str().unwrap();
    let temp = orb.dir.join("state.json.tmp");
    fs::create_dir(&temp).unwrap();
    assert!(rejected(&orb, &["accept", id]).contains("500 Internal Server Error"));
    assert_eq!(orb.run(&["status"]), before);
    orb.stop();
    orb.start();
    assert_eq!(orb.run(&["status"]), before);
    fs::remove_dir(&temp).unwrap();

    let start = Barrier::new(8);
    thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| {
                start.wait();
                orb.run(&["accept", id]);
            });
        }
    });
    let after = orb.run(&["status"]);
    assert_eq!(after["accepted_result_id"], id);
    let history = after["history"].as_array().unwrap();
    assert_eq!(
        history.len(),
        before["history"].as_array().unwrap().len() + 1
    );
    let accepted = history.last().unwrap();
    assert_eq!(accepted["kind"], "result_accepted");
    assert_eq!(accepted["turn_id"], before["turns"][0]["id"]);
    assert!(accepted["text"].as_str().unwrap().contains(id));
    fs::create_dir(&temp).unwrap();
    orb.run(&["accept", id]);
    assert_eq!(orb.run(&["status"]), after);
}

#[test]
fn acceptance_respects_a_pending_approval_and_survives_a_live_worker_restart() {
    let mut orb = review_orb();
    orb.run(&["say", "Submit during approval"]);
    let waiting = wait_for(&orb, DEFAULT, |s| s["result_id"].is_string());
    let id = waiting["result_id"].as_str().unwrap();
    assert_eq!(waiting["summary"]["pending_request"]["id"], 7);
    rejected(&orb, &["accept", id]);
    assert_eq!(orb.run(&["status"]), waiting);
    fs::write(orb.dir.join("work/resolve"), "").unwrap();
    wait_for(&orb, DEFAULT, |s| s["status_label"] == "Ready for review");
    orb.run(&["accept", id]);
    let accepted = orb.run(&["status"]);
    assert_eq!(accepted["status_label"], "Done");
    assert!(accepted["active"].is_object());

    orb.stop();
    fs::write(orb.dir.join("work/finish"), "").unwrap();
    orb.start();
    let reopened = orb.run(&["status"]);
    assert_eq!(reopened["turns"][0]["outcome"]["kind"], "interrupted");
    assert_eq!(reopened["status_label"], "Done");
    assert_eq!(reopened["result_id"], id);
    assert!(reopened["needs_you"].is_null());
    orb.run(&["accept", id]);
    assert_eq!(orb.run(&["status"]), reopened);
}

#[test]
fn restarting_autopilot_after_submission_preserves_the_version_for_manual_acceptance() {
    let mut orb = review_orb();
    fs::write(orb.dir.join("work/resolve"), "").unwrap();
    orb.run(&[
        "autopilot",
        "Submit during approval",
        "--every",
        "1",
        "--turns",
        "2",
    ]);
    let published = wait_for(&orb, DEFAULT, |s| s["status_label"] == "Ready for review");
    assert_eq!(published["active"]["input"]["source"], "autopilot");
    let id = published["result_id"].as_str().unwrap();
    orb.stop();
    fs::write(orb.dir.join("work/finish"), "").unwrap();
    orb.start();
    let saved = orb.run(&["status"]);
    assert_eq!(saved["status_label"], "Ready for review");
    assert_eq!(saved["result_id"], id);
    assert_eq!(saved["turns"][0]["outcome"]["kind"], "interrupted");
    assert!(saved["pilot"].is_null());
    orb.run(&["accept", id]);
    assert_eq!(orb.run(&["status"])["status_label"], "Done");
}
