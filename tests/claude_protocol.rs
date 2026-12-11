mod common;

use common::Orb;
use serde_json::{Value, json};
use std::{
    fs,
    thread::sleep,
    time::{Duration, Instant},
};

fn orb() -> Orb {
    let mut orb = Orb::new();
    let mut config: Value = serde_json::from_slice(&fs::read(&orb.config).unwrap()).unwrap();
    config.as_object_mut().unwrap().remove("peer");
    config["provider"] = json!("claude-code");
    config["worker"] = json!([
        "python3",
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/claude_stdio.py"
        )
    ]);
    fs::write(&orb.config, config.to_string()).unwrap();
    orb.start();
    orb
}

fn until(orb: &Orb, condition: impl Fn(&Value) -> bool) -> Value {
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let state = orb.run(&["status"]);
        if condition(&state) {
            return state;
        }
        assert!(Instant::now() < deadline, "last state: {state}");
        sleep(Duration::from_millis(20));
    }
}

fn finished(orb: &Orb, count: usize) -> Value {
    until(orb, |s| {
        s["active"].is_null() && s["turns"].as_array().unwrap().len() == count
    })
}

#[test]
fn streams_asks_and_resumes_the_same_session_after_restart() {
    let mut orb = orb();
    orb.run(&[
        "configure-provider",
        "--provider",
        "claude-code",
        "--model",
        "sonnet",
    ]);
    let prompt = "Check the worktree\n@notes.txt";
    orb.run(&["say", prompt]);
    let shell = until(&orb, |s| s["summary"]["pending_request"]["id"] == "shell");
    let turn = shell["active"]["id"].as_str().unwrap();
    assert_eq!(shell["turns"][0]["reply"], "Reading");
    assert!(
        shell["summary"]["pending_request"]["text"]
            .as_str()
            .unwrap()
            .contains("pwd")
    );
    orb.run(&["approve", turn, "shell"]);
    until(&orb, |s| s["summary"]["pending_request"]["id"] == "edit");
    orb.run(&["decline", turn, "edit"]);
    let ask = until(&orb, |s| {
        s["summary"]["pending_request"]["id"] == "questions"
    });
    assert_eq!(ask["summary"]["pending_request"]["kind"], "question");
    assert!(
        ask["summary"]["pending_request"]["text"]
            .as_str()
            .unwrap()
            .contains("Developer build")
    );
    assert!(
        !orb.command()
            .args(["answer", turn, "questions", "debug"])
            .output()
            .unwrap()
            .status
            .success()
    );
    orb.run(&[
        "answer",
        turn,
        "questions",
        r#"{"Target?":"debug","Run tests?":"yes"}"#,
    ]);
    let done = finished(&orb, 1);
    assert_eq!(done["turns"][0]["reply"], "Reading\n\nChecked.\n\nDone");
    assert_eq!(done["summary"]["model"], "sonnet");
    assert_eq!(done["summary"]["context_used"], 24);
    assert_eq!(done["summary"]["context_limit"], 200000);
    assert_eq!(done["summary"]["status"], "turn_finished");
    assert!(
        done["history"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["text"] == "Running Bash")
    );
    assert!(
        done["turns"][0]["requests"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["state"] == "resolved")
    );

    orb.stop();
    orb.start();
    orb.run(&["say", "Follow up"]);
    let resumed = finished(&orb, 2);
    assert_eq!(resumed["provider_thread_id"], done["provider_thread_id"]);
    assert_eq!(resumed["turns"][1]["reply"], "Resumed the conversation");
    let calls = fs::read_to_string(orb.dir.join("work/claude-calls.jsonl")).unwrap();
    let calls: Vec<Value> = calls
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(calls[0]["prompt"], prompt);
    assert_eq!(calls[1]["model"], "sonnet");
    assert!(calls[0]["resume"].is_null());
    assert_eq!(calls[1]["resume"], done["provider_thread_id"]);
}

#[test]
fn retains_partial_reply_and_distinguishes_native_errors_from_exit_diagnostics() {
    let orb = orb();
    orb.run(&["say", "Fail"]);
    let failed = finished(&orb, 1);
    assert_eq!(failed["turns"][0]["reply"], "Partial reply");
    let error = &failed["turns"][0]["outcome"]["error"];
    assert_eq!(error["message"], "Model is unavailable");
    assert_eq!(error["subtype"], "success");
    assert_eq!(error["api_error_status"], 503);
    orb.run(&["say", "Disconnect"]);
    let disconnected = finished(&orb, 2);
    assert_eq!(disconnected["summary"]["status"], "failed");
    let diagnostic = disconnected["turns"][1]["outcome"]["error"]
        .as_str()
        .unwrap();
    assert!(diagnostic.contains("account needs attention"));
    assert!(diagnostic.len() < 9000);
    orb.run(&["say", "Wrong session"]);
    let wrong = finished(&orb, 3);
    assert_eq!(wrong["provider_thread_id"], failed["provider_thread_id"]);
    assert!(
        wrong["turns"][2]["outcome"]["error"]
            .as_str()
            .unwrap()
            .contains("different session")
    );
}
