mod common;

use common::Orb;
use serde_json::{Value, json};
use std::{
    fs,
    thread::sleep,
    time::{Duration, Instant},
};
use uuid::Uuid;

fn codex_orb(worker: Option<&[&str]>) -> Orb {
    let mut orb = Orb::new();
    let mut config: Value = serde_json::from_slice(&fs::read(&orb.config).unwrap()).unwrap();
    let fields = config.as_object_mut().unwrap();
    fields.remove("peer");
    fields.insert("provider".into(), json!("codex"));
    if let Some(command) = worker {
        fields.insert("worker".into(), json!(command));
    } else {
        fields.remove("worker");
    }
    fs::write(&orb.config, config.to_string()).unwrap();
    orb.start();
    orb
}

fn scripted_orb() -> Orb {
    codex_orb(Some(&[
        "python3",
        concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/codex_stdio.py"),
    ]))
}

fn until(orb: &Orb, seconds: u64, check: impl Fn(&Value) -> bool) -> Value {
    let until = Instant::now() + Duration::from_secs(seconds);
    loop {
        let state = orb.run(&["status"]);
        if check(&state) {
            return state;
        }
        assert!(Instant::now() < until, "last state: {state}");
        sleep(Duration::from_millis(25));
    }
}

fn finished(orb: &Orb, n: usize) -> Value {
    until(orb, 8, |s| {
        s["turns"].as_array().unwrap().len() == n && s["active"].is_null()
    })
}

fn rejected(orb: &Orb, args: &[&str]) {
    assert!(
        !orb.command().args(args).output().unwrap().status.success(),
        "{args:?}"
    );
}

#[test]
fn draft_model_is_passed_to_codex_on_start_and_resume() {
    let orb = scripted_orb();
    orb.run(&[
        "configure-provider",
        "--provider",
        "codex",
        "--model",
        "chosen-model",
    ]);
    assert!(!orb.dir.join("work/processes").exists());
    for turn in 1..=2 {
        orb.run(&["say", "Submit"]);
        let state = finished(&orb, turn);
        assert_eq!(state["summary"]["model"], "chosen-model");
        assert_eq!(state["summary"]["status"], "ready_for_review");
    }
}

#[test]
fn streams_while_waiting_and_routes_each_response_to_its_original_request() {
    let mut orb = scripted_orb();
    orb.run(&["say", "Interactions"]);
    let waiting = until(&orb, 8, |s| s["turns"][0]["reply"] == "First stream");
    assert_eq!(waiting["summary"]["status"], "waiting_for_you");
    assert_eq!(waiting["summary"]["pending_request"]["id"], "7");
    assert!(
        waiting["summary"]["pending_request"]["text"]
            .as_str()
            .unwrap()
            .contains("Which suite?")
    );
    assert_eq!(waiting["turns"][0]["requests"].as_array().unwrap().len(), 3);
    let reopened = orb.run(&["status"]);
    assert_eq!(reopened["summary"], waiting["summary"]);
    assert_eq!(reopened["turns"], waiting["turns"]);
    assert_eq!(
        fs::read_to_string(orb.dir.join("work/processes"))
            .unwrap()
            .lines()
            .count(),
        1
    );
    let turn = waiting["active"]["id"].as_str().unwrap();
    rejected(&orb, &["approve", "stale-turn", "7"]);
    rejected(&orb, &["decline", turn, "\"7\""]);
    rejected(&orb, &["answer", turn, "\"7\"", "missing second answer"]);
    orb.run(&["approve", turn, "7"]);
    rejected(&orb, &["approve", turn, "7"]);
    orb.run(&[
        "answer",
        turn,
        "\"7\"",
        r#"{"branch":"main","suite":"unit"}"#,
    ]);
    orb.run(&["decline", turn, "file"]);
    let done = finished(&orb, 1);
    assert_eq!(done["summary"]["status"], "turn_finished");
    assert_eq!(done["provider_thread_id"], "codex-thread-id");
    assert_eq!(done["turns"][0]["reply"], "First stream");
    assert!(
        done["turns"][0]["requests"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["state"] == "resolved")
    );
    let history = done["history"].as_array().unwrap();
    let responses: Vec<_> = history
        .iter()
        .filter(|e| !e["request_id"].is_null())
        .collect();
    assert_eq!(responses.len(), 3);
    assert!(responses.iter().all(|e| e["turn_id"] == turn));
    assert_eq!(responses[0]["request_id"], 7);
    assert_eq!(responses[0]["kind"], "permission_allowed");
    assert_eq!(responses[1]["request_id"], "7");
    assert_eq!(responses[1]["kind"], "question_answered");
    assert_eq!(responses[1]["text"], r#"{"branch":"main","suite":"unit"}"#);
    assert_eq!(responses[2]["request_id"], "file");
    assert_eq!(responses[2]["kind"], "permission_declined");
    assert!(
        history
            .iter()
            .all(|e| !e["text"].as_str().unwrap().contains("another Codex thread"))
    );
    let index = |needle: &str| {
        history
            .iter()
            .position(|e| e["text"].as_str().unwrap().contains(needle))
            .unwrap()
    };
    let command = index("Shell command (started)");
    assert!(index("First ") < command && command < index("stream"));
    assert_eq!(history[command]["command"], "pwd");
    assert!(
        history
            .iter()
            .any(|e| e["text"].as_str().unwrap().contains("unsupported/method"))
    );
    assert!(done["result_id"].is_null());

    orb.stop();
    orb.start();
    assert_eq!(&orb.run(&["status"])["history"], &done["history"]);
    orb.run(&["say", "Follow up"]);
    let failed = finished(&orb, 2);
    assert_eq!(failed["summary"]["status"], "failed");
    assert_eq!(
        failed["turns"][1]["outcome"]["error"]["additionalDetails"],
        "provider details"
    );
    assert_eq!(failed["turns"][1]["reply"], "First ");
    assert_ne!(failed["turns"][0]["id"], failed["turns"][1]["id"]);
    assert_eq!(
        fs::read_to_string(orb.dir.join("work/calls")).unwrap(),
        "thread/start\nturn/start\nthread/resume\nturn/start\n"
    );
}

#[test]
fn accepts_single_answers_and_applies_or_declines_the_requested_permission_scope() {
    let orb = scripted_orb();
    orb.run(&["say", "Permission scope"]);
    let state = until(&orb, 8, |s| s["turns"][0]["reply"] == "First ready");
    let turn = state["active"]["id"].as_str().unwrap();
    orb.run(&["say", "Retry and recover"]);
    let queued = orb.run(&["status"]);
    assert_eq!(
        queued["summary"]["pending_request"],
        state["summary"]["pending_request"]
    );
    assert_eq!(queued["turns"].as_array().unwrap().len(), 1);
    assert_eq!(queued["inbox"][0]["text"], "Retry and recover");
    rejected(&orb, &["approve", turn, "withdrawn"]);
    rejected(&orb, &["approve", turn, "decline-only"]);
    orb.run(&["answer", turn, "-4", "unit"]);
    let approve = || {
        orb.command()
            .args(["approve", turn, "allow"])
            .output()
            .unwrap()
    };
    let (first, second) = std::thread::scope(|s| {
        let first = s.spawn(approve);
        (approve(), first.join().unwrap())
    });
    assert_ne!(first.status.success(), second.status.success());
    orb.run(&["decline", turn, "deny"]);
    orb.run(&["decline", turn, "decline-only"]);
    let done = finished(&orb, 2);
    assert_eq!(done["turns"][0]["outcome"]["kind"], "completed");
    assert_eq!(done["summary"]["status"], "turn_finished");
    assert_eq!(done["turns"][1]["reply"], "First recovered");
}

#[test]
fn retries_recover_and_fatal_disconnects_preserve_the_provider_diagnostic() {
    let orb = scripted_orb();
    orb.run(&["say", "Retry and recover"]);
    let state = finished(&orb, 1);
    assert_eq!(state["summary"]["status"], "turn_finished");
    assert_eq!(state["turns"][0]["reply"], "First recovered");

    orb.run(&["say", "Fatal disconnect"]);
    let state = finished(&orb, 2);
    assert_eq!(state["summary"]["status"], "failed");
    assert_eq!(state["turns"][1]["reply"], "First ");
    assert_eq!(
        state["turns"][1]["outcome"]["error"],
        json!({
            "message": "Provider stopped", "additionalDetails": "terminal diagnostic"
        })
    );
}

#[test]
fn provider_exit_closes_the_turn_when_another_process_group_holds_stdout() {
    let orb = scripted_orb();
    orb.run(&["say", "Crash with orphaned stdout"]);
    let state = finished(&orb, 1);
    assert_eq!(state["turns"][0]["reply"], "First ");
    assert_eq!(state["turns"][0]["outcome"]["kind"], "failed");
    assert!(
        state["turns"][0]["outcome"]["error"]
            .as_str()
            .unwrap()
            .contains("exited")
    );
}

#[test]
fn a_completed_turn_releases_its_claim_after_the_provider_flushes_its_session() {
    let orb = scripted_orb();
    orb.run(&["say", "Flush on shutdown"]);
    let state = finished(&orb, 1);
    let flushed = fs::read_to_string(orb.dir.join("work/flushed")).unwrap();
    assert_eq!(state["provider_thread_id"], flushed);
    assert_eq!(state["turns"][0]["outcome"]["kind"], "completed");
}

#[test]
fn reconciles_streamed_and_snapshot_only_replies_once_per_turn() {
    let orb = scripted_orb();
    orb.run(&["say", "Message snapshots"]);
    let state = finished(&orb, 1);
    let reply = "First reply ✓.\n\nDraft reply.\n\nFinal reply.\n\nOne more.";
    assert_eq!(state["turns"][0]["reply"], reply);
    assert_eq!(state["summary"]["status"], "turn_finished");
    assert!(state["result_id"].is_null());
    let deltas: String = state["history"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|event| event["kind"] == "agent_delta")
        .map(|event| event["text"].as_str().unwrap())
        .collect();
    assert_eq!(deltas, reply);

    orb.run(&["say", "Interrupted snapshot"]);
    let state = finished(&orb, 2);
    assert_eq!(state["summary"]["status"], "interrupted");
    assert_eq!(state["turns"][1]["reply"], "First fragment");
    assert_eq!(state["turns"][0]["reply"], reply);
}

#[test]
fn reads_effective_model_effort_and_occupied_context_across_compaction() {
    let orb = scripted_orb();
    orb.run(&["say", "Readings"]);
    let step = |n| fs::write(orb.dir.join(format!("work/step-{n}")), "").unwrap();
    let before = until(&orb, 8, |s| s["summary"]["context_used"] == 32000);
    assert_eq!(before["summary"]["context_limit"], 128000);
    assert_eq!(before["summary"]["model"], "model-A");
    assert_eq!(before["summary"]["effort"], "high");
    step(1);
    let compacted = until(&orb, 8, |s| s["summary"]["context_used"].is_null());
    assert_eq!(compacted["summary"]["context_limit"], 128000);
    fs::write(orb.dir.join("work/step-compacted"), "").unwrap();
    let after = until(&orb, 8, |s| s["summary"]["context_used"] == 8000);
    assert_eq!(after["summary"]["context_limit"], 128000);
    step(2);
    let rerouted = until(&orb, 8, |s| s["summary"]["model"] == "model-B");
    for field in ["context_used", "context_limit", "context_percent", "effort"] {
        assert!(rerouted["summary"][field].is_null(), "{field}");
    }
    step(3);
    let zero = until(&orb, 8, |s| s["summary"]["context_used"] == 0);
    assert_eq!(zero["summary"]["effort"], "medium");
    assert!(zero["summary"]["context_limit"].is_null());
    step(4);
    let partial = finished(&orb, 1);
    assert_eq!(partial["summary"]["context_used"], 1);
    assert_eq!(partial["summary"]["context_limit"], 64000);
}

#[test]
fn explicit_submission_is_durable_and_interruptions_and_exits_keep_partial_text() {
    let mut orb = scripted_orb();
    orb.run(&["say", "Submit"]);
    let submitted = finished(&orb, 1);
    assert_eq!(submitted["summary"]["status"], "ready_for_review");
    assert_eq!(submitted["turns"][0]["outcome"]["kind"], "completed");
    let id = submitted["result_id"].as_str().unwrap();
    let submissions = submitted["turns"][0]["submissions"].as_array().unwrap();
    assert_eq!(submissions.len(), 2);
    assert_eq!(submissions[0]["text"], "Tested result");
    assert_eq!(submissions[1]["text"], "Revised result");
    assert_ne!(submissions[0]["id"], submissions[1]["id"]);
    assert_eq!(submissions[1]["id"], id);
    let receipts: Vec<String> =
        serde_json::from_slice(&fs::read(orb.dir.join("work/receipts")).unwrap()).unwrap();
    assert_eq!(receipts.len(), 2);
    for (receipt, submission) in receipts.iter().zip(submissions) {
        assert!(receipt.contains(submission["id"].as_str().unwrap()));
    }
    orb.stop();
    orb.start();
    assert_eq!(orb.run(&["status"])["result_id"], id);
    orb.run(&["say", "Interrupt"]);
    let stopped = finished(&orb, 2);
    assert_eq!(stopped["summary"]["status"], "interrupted");
    assert_eq!(
        stopped["turns"][1]["outcome"]["reason"],
        "Operator stopped turn"
    );
    orb.run(&["say", "Crash"]);
    let failed = finished(&orb, 3);
    assert_eq!(failed["summary"]["status"], "failed");
    assert_eq!(failed["turns"][2]["reply"], "First ");
    assert_eq!(failed["turns"][2]["requests"][0]["state"], "closed");
}

#[test]
#[ignore = "starts two model turns with the locally authenticated Codex CLI"]
fn live_installed_codex() {
    let mut orb = codex_orb(None);
    let marker = format!("ORB-{}", Uuid::new_v4());
    orb.run(&["say", &format!("Remember this marker for my next message: {marker}. Reply with exactly SAVED. Use no tools.")]);
    let live_turn = |orb: &Orb, n, expected_status: &str| {
        let state = until(orb, 180, |s| {
            s["turns"].as_array().unwrap().len() == n && s["active"].is_null()
        });
        assert_eq!(
            state["summary"]["status"],
            expected_status,
            "{}",
            state["turns"][n - 1]
        );
        assert_eq!(state["summary"]["provider"], "Codex");
        state
    };
    let first = live_turn(&orb, 1, "turn_finished");
    assert_eq!(first["turns"][0]["reply"].as_str().unwrap().trim(), "SAVED");
    assert!(
        first["history"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["kind"] == "agent_delta")
    );
    orb.stop();
    orb.start();
    orb.run(&["say", "Call orbmux_submit_result with exactly the marker from my preceding message as its text. Then reply with just that marker. Use only that tool."]);
    let second = live_turn(&orb, 2, "ready_for_review");
    assert_eq!(second["turns"][1]["outcome"]["kind"], "completed");
    assert_eq!(second["turns"][1]["submissions"][0]["text"], marker);
    assert_eq!(
        second["turns"][1]["submissions"][0]["id"],
        second["summary"]["result_id"]
    );
    assert!(
        second["turns"][1]["reply"]
            .as_str()
            .unwrap()
            .trim()
            .ends_with(&marker)
    );
    assert!(first["provider_thread_id"].is_string());
    assert_eq!(first["provider_thread_id"], second["provider_thread_id"]);
    assert_ne!(first["turns"][0]["id"], second["turns"][1]["id"]);
    let summary = &second["summary"];
    assert!(summary["model"].is_string());
    assert!(summary["context_used"].as_u64().is_some_and(|n| n > 0));
    eprintln!(
        "Codex resumed {} and submitted the recalled marker for review. Model {}, effort {}, occupied {} of {} tokens.",
        second["provider_thread_id"],
        summary["model"],
        summary["effort"],
        summary["context_used"],
        summary["context_limit"]
    );
}

#[test]
#[ignore = "asks and answers a question using the locally authenticated Codex CLI"]
fn live_codex_question() {
    let orb = codex_orb(Some(&[
        "codex",
        "app-server",
        "--enable",
        "default_mode_request_user_input",
    ]));
    orb.run(&["say", "Use request_user_input to ask me one question for my test marker. Wait for my answer, then reply with just the marker I give you. Use only that tool."]);
    let waiting = until(&orb, 180, |s| {
        s["summary"]["pending_request"].is_object() || s["turns"][0]["outcome"].is_object()
    });
    let request = &waiting["summary"]["pending_request"];
    assert_eq!(request["kind"], "question", "{}", waiting["turns"][0]);
    assert_eq!(waiting["summary"]["status"], "waiting_for_you");
    let marker = format!("ANSWER-{}", Uuid::new_v4());
    orb.run(&[
        "answer",
        request["turn_id"].as_str().unwrap(),
        &request["id"].to_string(),
        &marker,
    ]);
    let state = until(&orb, 180, |s| s["active"].is_null());
    assert_eq!(
        state["summary"]["status"], "turn_finished",
        "{}",
        state["turns"][0]
    );
    assert_eq!(state["turns"].as_array().unwrap().len(), 1);
    assert_eq!(state["turns"][0]["requests"][0]["state"], "resolved");
    assert!(
        state["turns"][0]["reply"]
            .as_str()
            .unwrap()
            .contains(&marker)
    );
    assert!(state["result_id"].is_null());
}
