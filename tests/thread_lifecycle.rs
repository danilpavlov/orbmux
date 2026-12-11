mod common;

use common::Orb;
use serde_json::{Value, json};
use std::{
    fs,
    thread::sleep,
    time::{Duration, Instant},
};

fn wait_for(orb: &Orb, thread: &str, predicate: impl Fn(&Value) -> bool) -> Value {
    let until = Instant::now() + Duration::from_secs(6);
    loop {
        let state = orb.run(&["--thread", thread, "status"]);
        if predicate(&state) {
            return state;
        }
        assert!(Instant::now() < until, "last thread state: {state}");
        sleep(Duration::from_millis(20));
    }
}

#[test]
fn an_exited_worker_releases_its_claim_even_if_another_group_inherited_its_pipes() {
    let mut orb = Orb::new();
    orb.start();
    orb.run(&["say", "Leave inherited pipes open"]);
    let done = wait_for(&orb, "devbox/default", |s| {
        s["turns"][0]["reply"] == "Last reply" && s["active"].is_null()
    });
    assert_eq!(done["turns"][0]["outcome"]["kind"], "completed");
    assert_eq!(done["summary"]["context_used"], 19);
    fs::write(orb.dir.join("release-pipes"), "").unwrap();
    let until = Instant::now() + Duration::from_secs(2);
    while !orb.dir.join("pipes-released").exists() {
        assert!(
            Instant::now() < until,
            "detached fixture did not release its pipes"
        );
        sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_worker_stalling_after_completion_releases_the_claim_with_its_final_readings() {
    let mut orb = Orb::new();
    orb.start();
    orb.run(&["say", "Stall after completion"]);
    let done = wait_for(&orb, "devbox/default", |s| {
        s["turns"][0]["reply"] == "Done" && s["active"].is_null()
    });
    assert_eq!(done["summary"]["status"], "turn_finished");
    assert_eq!(done["summary"]["context_used"], 89);
    assert_eq!(done["turns"][0]["outcome"]["kind"], "completed");
}

#[test]
fn a_command_worker_receives_its_saved_resume_identity_after_restart() {
    let mut orb = Orb::new();
    orb.start();
    orb.run(&["say", "Open command session"]);
    let completed =
        |s: &Value, turns| s["turns"].as_array().unwrap().len() == turns && s["active"].is_null();
    let first = wait_for(&orb, "devbox/default", |s| completed(s, 1));
    assert_eq!(first["turns"][0]["outcome"]["kind"], "completed");
    assert_eq!(first["provider_thread_id"], "command-session-id");
    orb.stop();
    orb.start();
    orb.run(&["say", "Resume command session"]);
    let second = wait_for(&orb, "devbox/default", |s| completed(s, 2));
    assert_eq!(second["turns"][1]["outcome"]["kind"], "completed");
    assert_eq!(second["provider_thread_id"], first["provider_thread_id"]);
}

#[test]
fn an_unpaired_worker_exit_keeps_its_diagnostics_and_closes_outstanding_requests() {
    let mut orb = Orb::new();
    let mut config: Value = serde_json::from_slice(&fs::read(&orb.config).unwrap()).unwrap();
    config.as_object_mut().unwrap().remove("peer");
    fs::write(&orb.config, config.to_string()).unwrap();
    orb.start();
    orb.run(&["say", "Crash mid-turn"]);
    let failed = wait_for(&orb, "devbox/default", |s| s["status_label"] == "Failed");
    assert!(failed["summary"]["pending_request"].is_null());
    let turn = &failed["turns"][0];
    assert_eq!(turn["reply"], "Before exit");
    assert_eq!(turn["requests"][0]["state"], "closed");
    let reason = turn["outcome"]["error"].as_str().unwrap();
    assert!(
        reason.contains("Transport closed while reading reply") && reason.contains("exit status")
    );
    assert_eq!(failed["needs_you"]["reason"], "worker_failed");
    orb.stop();
    orb.start();
    assert_eq!(orb.run(&["status"])["turns"], failed["turns"]);
    orb.run(&["say", "Close mid-turn"]);
    let closed = wait_for(&orb, "devbox/default", |s| {
        s["turns"].as_array().unwrap().len() == 2 && s["status_label"] == "Failed"
    });
    assert!(
        closed["turns"][1]["outcome"]["error"]
            .as_str()
            .unwrap()
            .contains("Transport closed while reading reply")
    );
}

#[test]
fn parked_context_and_live_readings_survive_renames_and_restart() {
    let mut orb = Orb::new();
    let directory = orb.dir.join("checkout with spaces");
    fs::create_dir(&directory).unwrap();
    orb.start();
    let created = orb.run(&[
        "park",
        "Investigate callback",
        "--session",
        "buildbox/s1",
        "--session-name",
        "OAuth",
        "--name",
        "Callback",
        "--directory",
        directory.to_str().unwrap(),
    ]);
    let key = format!("devbox/{}", created["thread_id"].as_str().unwrap());
    let second = orb.run(&[
        "park",
        "A second idea",
        "--session",
        "buildbox/s1",
        "--name",
        "Callback",
    ]);
    let other = orb.run(&[
        "park",
        "Local idea",
        "--session",
        "devbox/s1",
        "--session-name",
        "OAuth",
        "--name",
        "Callback",
    ]);
    orb.run(&["rename-session", "buildbox/s1", "OAuth feature"]);
    orb.run(&["--thread", &key, "rename-thread", "Callback retry"]);
    orb.stop();
    orb.start();
    let reopened = orb.run(&["--thread", &key, "status"]);
    assert_eq!(reopened["summary"]["session_host"], "buildbox");
    assert_eq!(reopened["summary"]["session_id"], "s1");
    assert_eq!(reopened["summary"]["session_name"], "OAuth feature");
    assert_eq!(reopened["summary"]["execution_host"], "devbox");
    assert_eq!(reopened["summary"]["thread_id"], created["thread_id"]);
    assert_eq!(reopened["summary"]["thread_name"], "Callback retry");
    assert_eq!(reopened["status_label"], "Parked");
    assert_eq!(reopened["context"]["directory"], json!(directory));
    assert_eq!(reopened["draft"], "Investigate callback");
    assert!(!orb.dir.join("launches").exists());
    assert_eq!(orb.run(&["list"]).as_array().unwrap().len(), 4);

    orb.run(&["--thread", &key, "send"]);
    let waiting = wait_for(&orb, &key, |s| {
        s["summary"]["activity"] == "Checking fixtures"
    });
    assert_eq!(waiting["status_label"], "* Waiting for you");
    assert_eq!(waiting["summary"]["pending_request"]["id"], 7);
    assert_eq!(waiting["summary"]["provider"], "Scripted");
    assert_eq!(waiting["turns"][0]["reply"], "First part");
    assert_eq!(waiting["draft"], Value::Null);
    let background = orb.run(&[
        "--thread",
        &format!("devbox/{}", second["thread_id"].as_str().unwrap()),
        "status",
    ]);
    assert_eq!(background["summary"]["session_name"], "OAuth feature");
    assert_eq!(background["summary"]["model"], Value::Null);
    let local = orb.run(&[
        "--thread",
        &format!("devbox/{}", other["thread_id"].as_str().unwrap()),
        "status",
    ]);
    assert_eq!(local["summary"]["session_name"], "OAuth");

    let blocked_write = orb.dir.join("state.json.tmp");
    fs::create_dir(&blocked_write).unwrap();
    fs::write(orb.dir.join("finish"), "").unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !fs::read_to_string(orb.dir.join("orb.log"))
        .unwrap()
        .contains("saving")
    {
        assert!(
            Instant::now() < deadline,
            "worker did not attempt the blocked write"
        );
        sleep(Duration::from_millis(20));
    }
    fs::remove_dir(blocked_write).unwrap();
    let failed = wait_for(&orb, &key, |s| {
        s["status_label"] == "Failed" && s["active"].is_null()
    });
    orb.run(&["--thread", &key, "rename-thread", "Callback failure"]);
    orb.run(&["rename-session", "buildbox/s1", "Authentication"]);
    orb.stop();
    orb.start();
    let saved = orb.run(&["--thread", &key, "status"]);
    assert_eq!(saved["summary"]["thread_id"], created["thread_id"]);
    assert_eq!(saved["summary"]["thread_name"], "Callback failure");
    assert_eq!(saved["summary"]["session_name"], "Authentication");
    assert_eq!(saved["history"], failed["history"]);
    assert_eq!(saved["turns"], failed["turns"]);
    assert_eq!(saved["turns"][0]["reply"], "First part");
    assert_eq!(
        saved["turns"][0]["outcome"]["error"],
        json!({"message":"Provider disconnected","code":503,"data":{"retry":false}})
    );
    assert_eq!(saved["status_label"], "Failed");
    assert!(saved["summary"]["pending_request"].is_null());
    assert_eq!(saved["summary"]["model"], "model-A");
    assert_eq!(saved["summary"]["effort"], "high");
    assert_eq!(saved["summary"]["context_used"], 0);
    assert_eq!(saved["summary"]["context_limit"], 128000);
    assert_eq!(saved["summary"]["context_percent"].as_f64(), Some(0.0));
    let launches = fs::read_to_string(orb.dir.join("launches")).unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&launches).unwrap(),
        json!([key, "Investigate callback", directory])
    );
}
