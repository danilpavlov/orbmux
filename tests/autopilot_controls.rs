mod common;
#[path = "common/tmux.rs"]
mod tmux;
#[path = "../src"]
mod orb {
    #[allow(dead_code, unused_imports)]
    pub mod model;
}

use common::Orb;
use orb::model::{Control, Message, Outcome, ProviderEvent, Report, Source, State, ThreadContext};
use serde_json::{Value, json};
use std::{
    fs,
    thread::sleep,
    time::{Duration, Instant},
};
use tmux::Tmux;

fn thread() -> State {
    State::new(
        "devbox/default".into(),
        Some("buildbox/peer".into()),
        ThreadContext {
            session_host: "devbox".into(),
            session_id: "feature".into(),
            session_name: "Feature".into(),
            thread_name: "Checks".into(),
            directory: "/work".into(),
        },
    )
}

fn goal(name: &str, turns: u32) -> Control {
    Control::Autopilot {
        goal: name.into(),
        directive: "Use the saved report".into(),
        every_seconds: 10,
        turns,
    }
}

fn report(outcome: Outcome, text: &str) -> Report {
    Report {
        outcome,
        text: text.into(),
        peer_message: None,
    }
}

fn peer(id: &str) -> Message {
    serde_json::from_value(json!({
        "id":id, "from":"buildbox/peer", "to":"devbox/default", "hops":1, "text":"Peer finding"
    }))
    .unwrap()
}

fn reopen(state: &State) -> State {
    serde_json::from_slice(&serde_json::to_vec(state).unwrap()).unwrap()
}

fn wait_for(orb: &Orb, predicate: impl Fn(&Value) -> bool) -> Value {
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let state = orb.run(&["status"]);
        if predicate(&state) {
            return state;
        }
        assert!(Instant::now() < deadline, "last thread state: {state}");
        sleep(Duration::from_millis(20));
    }
}

#[test]
fn cadence_takeover_and_a_replayed_peer_delivery_share_one_durable_allowance() {
    let mut s = thread();
    s.control(goal("Check retries", 3)).unwrap();
    let start = s.pilot.as_ref().unwrap().next_at;
    assert!(s.ready(start));
    assert!(s.begin().input.source == Source::Autopilot);
    s.finish(report(Outcome::Continue, "One check"), start + 2)
        .unwrap();
    assert!(!s.ready(start + 11));
    assert!(s.ready(start + 12));
    s.begin();
    s.control(Control::Pause).unwrap();
    for _ in 0..2 {
        s.receive(peer("receipt"), None);
    }
    assert_eq!(s.pilot.as_ref().unwrap().turns_left, 1);
    assert!(!s.ready(u64::MAX));
    s.finish(report(Outcome::Continue, "Two checks"), start + 20)
        .unwrap();
    let mut s = reopen(&s);
    assert!(!s.ready(u64::MAX));
    s.control(Control::Say {
        text: "My follow-up".into(),
    })
    .unwrap();
    assert!(s.ready(start + 21));
    assert!(s.begin().input.source == Source::User);
    s.finish(report(Outcome::Continue, "Manual check"), start + 21)
        .unwrap();
    assert!(!s.ready(u64::MAX));
    s.control(Control::Resume).unwrap();
    assert!(s.ready(start + 22));
    assert!(s.begin().input.source == Source::Peer);
    assert_eq!(s.pilot.as_ref().unwrap().turns_left, 0);
    s.receive(peer("receipt"), None);
    s.finish(report(Outcome::Continue, "Peer checked"), start + 22)
        .unwrap();
    let mut s = reopen(&s);
    s.receive(peer("second"), None);
    s.control(Control::Resume).unwrap();
    assert!(!s.ready(u64::MAX));
    assert_eq!(s.needs_you.as_ref().unwrap().reason, "turn_limit");
    assert_eq!(s.turns.len(), 4);
    let saved = serde_json::to_value(&s).unwrap();
    assert_eq!(saved["stopped_pilot"]["goal"], "Check retries");
    assert_eq!(saved["stopped_pilot"]["turns_left"], 0);
    s.control(Control::Say {
        text: "Explain those checks".into(),
    })
    .unwrap();
    assert!(s.begin().input.source == Source::User);
    s.finish(report(Outcome::Continue, "Explanation"), start + 24)
        .unwrap();
    assert!(
        !s.ready(u64::MAX),
        "a human follow-up replenished the exhausted allowance"
    );
}

#[test]
fn repeated_streamed_progress_survives_restart_and_is_reset_by_an_explicit_resume() {
    let mut s = thread();
    s.control(goal("Check retries", 6)).unwrap();
    for text in [" Inspecting ", "Inspecting"] {
        let due = s.pilot.as_ref().unwrap().next_at;
        assert!(s.ready(due));
        let turn = s.begin();
        s.apply(&turn.id, ProviderEvent::TextDelta { text: text.into() })
            .unwrap();
        s.apply(&turn.id, ProviderEvent::Completed).unwrap();
        s.end_stream(None).unwrap();
        s = reopen(&s);
    }
    assert!(
        !s.ready(u64::MAX),
        "the repeated streamed report scheduled another turn"
    );
    assert_eq!(s.needs_you.as_ref().unwrap().reason, "no_progress");
    s.control(Control::Resume).unwrap();
    assert!(s.ready(u64::MAX));
    s.begin();
    s.finish(report(Outcome::Continue, "Inspecting"), 100)
        .unwrap();
    assert!(s.needs_you.is_none());
    assert!(!s.ready(109));
    assert!(s.ready(110));
}

#[test]
fn replacing_a_running_goal_keeps_its_late_report_and_suppresses_its_peer_action() {
    let mut s = thread();
    s.control(goal("Old goal", 1)).unwrap();
    let old = s.begin();
    s.control(goal("New goal", 3)).unwrap();
    let mut late = report(Outcome::Done, "Report for the old goal");
    late.peer_message = Some("Start obsolete work".into());
    s.finish(late, u64::MAX).unwrap();
    assert!(s.outbox.is_empty(), "a superseded turn sent new peer work");
    assert!(s.result_id.is_none() && s.needs_you.is_none());
    assert_eq!(s.turns[0].reply, "Report for the old goal");
    assert_eq!(s.pilot.as_ref().unwrap().turns_left, 3);
    let new = s.begin();
    assert_ne!(new.pilot_id, old.pilot_id);
    s.finish(report(Outcome::Done, "New result"), 200).unwrap();
    let result = s.result_id.unwrap();
    s.apply(
        &old.id,
        ProviderEvent::Submitted {
            key: "late".into(),
            text: "Old revision".into(),
        },
    )
    .unwrap();
    s.receive(peer("evidence"), None);
    let mut s = reopen(&s);
    s.control(Control::Resume).unwrap();
    assert!(!s.ready(u64::MAX));
    assert_eq!(s.summary().status.label(), "Ready for review");
    assert_eq!(s.result_id, Some(result));
    s.control(Control::Accept { result_id: result }).unwrap();
    assert_eq!(s.summary().status.label(), "Done");
    assert!(!s.ready(u64::MAX));
}

#[test]
fn a_peer_answer_to_a_replaced_goal_stays_with_its_original_turn() {
    for delivered_before_replacement in [true, false] {
        let mut owner = thread();
        let mut teammate = State::new(
            "buildbox/peer".into(),
            Some(owner.thread.clone()),
            owner.context.clone(),
        );
        owner
            .control(goal("Investigate the old failure", 3))
            .unwrap();
        owner.begin();
        let mut ask = report(Outcome::WaitForPeer, "Asked buildbox");
        ask.peer_message = Some("Check the old revision".into());
        owner.finish(ask, 100).unwrap();
        teammate.receive(owner.outbox.pop_front().unwrap(), None);
        teammate.begin();
        let mut answer = report(Outcome::Continue, "Checked the old revision");
        answer.peer_message = Some("Evidence for old revision".into());
        teammate.finish(answer, 101).unwrap();
        let reply = teammate.outbox.pop_front().unwrap();
        owner.control(Control::Pause).unwrap();
        if delivered_before_replacement {
            owner.receive(reply.clone(), None);
            assert_eq!(owner.inbox.len(), 1);
        }
        owner
            .control(goal("Inspect a different revision", 2))
            .unwrap();
        let mut owner = reopen(&owner);
        owner.receive(reply.clone(), None);
        owner.receive(reply, None);
        assert!(
            owner.inbox.is_empty(),
            "the replacement would start with obsolete peer input"
        );
        assert_eq!(owner.pilot.as_ref().unwrap().turns_left, 2);
        assert!(owner.ready(u64::MAX));
        assert!(owner.begin().input.source == Source::Autopilot);
        assert!(
            owner
                .history
                .iter()
                .any(|event| event.turn_id.as_deref() == Some(&owner.turns[0].id)
                    && event.text.contains("Evidence for old revision"))
        );
    }
}

#[test]
fn invalid_replacements_leave_the_running_goal_and_takeover_untouched() {
    let mut s = thread();
    s.control(goal("Keep this goal", 3)).unwrap();
    s.begin();
    s.control(Control::Pause).unwrap();
    let before = serde_json::to_value(&s).unwrap();
    for (name, directive, cadence, turns) in [
        ("  ", String::new(), 1, 1),
        ("goal", "x".repeat(16385), 1, 1),
        ("goal", String::new(), 0, 1),
        ("goal", String::new(), 86401, 1),
        ("goal", String::new(), 86400, 0),
    ] {
        assert!(
            s.control(Control::Autopilot {
                goal: name.into(),
                directive,
                every_seconds: cadence,
                turns,
            })
            .is_err()
        );
        assert_eq!(serde_json::to_value(&s).unwrap(), before);
    }
}

#[test]
fn a_manual_revision_before_provider_cleanup_cannot_rearm_a_submitted_goal() {
    let mut s = thread();
    s.control(goal("Check the old fixture", 5)).unwrap();
    let t = s.begin();
    s.apply(
        &t.id,
        ProviderEvent::Submitted {
            key: "result".into(),
            text: "Verified".into(),
        },
    )
    .unwrap();
    assert_eq!(s.summary().status.label(), "Ready for review");
    s.control(Control::FollowUp {
        text: "Check one more fixture".into(),
    })
    .unwrap();
    s.apply(&t.id, ProviderEvent::Completed).unwrap();
    s.end_stream(None).unwrap();
    assert!(s.ready(0));
    let manual = s.begin();
    assert!(manual.input.source == Source::User && manual.pilot_id.is_none());
    s.finish(report(Outcome::Continue, "Additional findings"), 200)
        .unwrap();
    assert!(!s.ready(u64::MAX));
}

#[test]
fn submitting_a_result_and_asking_a_question_in_either_order_preserves_the_question() {
    for submit_first in [true, false] {
        let mut s = thread();
        s.control(goal("Check both fixtures", 1)).unwrap();
        let id = s.begin().id;
        let submit = |s: &mut State| {
            s.apply(
                &id,
                ProviderEvent::Submitted {
                    key: "result".into(),
                    text: "First fixture passed".into(),
                },
            )
            .unwrap()
        };
        if submit_first {
            submit(&mut s);
        }
        s.finish(report(Outcome::NeedsHuman, "Which other fixture?"), 100)
            .unwrap();
        if !submit_first {
            submit(&mut s);
        }
        let mut s = reopen(&s);
        s.receive(peer("peer vote"), None);
        s.control(Control::Resume).unwrap();
        assert_eq!(s.summary().status.label(), "* Waiting for you");
        assert_eq!(s.reported_question().unwrap().turn_id, id);
        assert!(
            s.control(Control::Accept {
                result_id: s.result_id.unwrap()
            })
            .is_err()
        );
        assert!(!s.ready(u64::MAX));
    }
}

#[test]
fn manual_input_queued_during_the_last_turn_runs_after_takeover() {
    let mut s = thread();
    s.control(goal("One automatic check", 1)).unwrap();
    s.begin();
    s.control(Control::Pause).unwrap();
    s.receive(peer("waiting-peer"), None);
    s.control(Control::FollowUp {
        text: "My manual inspection".into(),
    })
    .unwrap();
    s.finish(report(Outcome::Continue, "Automatic check finished"), 100)
        .unwrap();
    let mut s = reopen(&s);
    assert!(
        s.ready(100),
        "the automatic allowance blocked queued human input"
    );
    let t = s.begin();
    assert!(t.input.source == Source::User && t.pilot_id.is_none());
    assert_eq!(s.summary().status.label(), "working...");
    s.finish(report(Outcome::Continue, "Manual inspection finished"), 101)
        .unwrap();
    assert!(!s.ready(u64::MAX));
    assert_eq!(s.inbox.len(), 1);
}

#[test]
fn a_scoped_delivery_stays_queued_during_takeover_even_when_the_goal_submits() {
    let mut s = thread();
    s.control(goal("Check the report", 3)).unwrap();
    let t = s.begin();
    let mut early = peer("early");
    early.goals.recipient = t.pilot_id;
    let mut late = peer("late");
    late.goals.recipient = t.pilot_id;
    s.control(Control::Pause).unwrap();
    s.receive(early, None);
    s.finish(report(Outcome::Done, "Ready"), 20).unwrap();
    s.receive(late, None);
    let mut s = reopen(&s);
    assert_eq!(s.inbox.len(), 2);
    assert_eq!(s.summary().status.label(), "Ready for review");
    s.control(Control::FollowUp {
        text: "Explain the result".into(),
    })
    .unwrap();
    assert!(s.begin().input.source == Source::User);
    s.finish(report(Outcome::Continue, "The report passed"), 30)
        .unwrap();
    s.control(Control::Resume).unwrap();
    assert!(
        !s.ready(u64::MAX),
        "evidence for the submitted goal started a turn"
    );
    s.receive(peer("independent peer question"), None);
    assert!(s.ready(31));
    assert!(s.begin().input.goals.recipient.is_none());
}

#[test]
fn a_failure_on_the_last_turn_preserves_its_reason_and_holds_queued_work() {
    let mut s = thread();
    s.control(goal("Inspect failure", 1)).unwrap();
    let t = s.begin();
    s.receive(peer("failure-evidence"), None);
    s.apply(
        &t.id,
        ProviderEvent::TextDelta {
            text: "Half a reply".into(),
        },
    )
    .unwrap();
    s.end_stream(Some(ProviderEvent::Failed {
        error: "Provider disconnected".into(),
    }))
    .unwrap();
    let mut s = reopen(&s);
    s.control(Control::Resume).unwrap();
    assert!(!s.ready(u64::MAX));
    assert_eq!(s.summary().status.label(), "Failed");
    assert_eq!(s.needs_you.as_ref().unwrap().text, "Provider disconnected");
    assert_eq!(s.turns[0].reply, "Half a reply");
    s.control(goal("Try a different check", 2)).unwrap();
    assert!(
        s.ready(0),
        "explicit replacement should release the queued peer"
    );
    assert!(s.begin().input.source == Source::Peer);
    assert_eq!(s.pilot.unwrap().turns_left, 1);
}

#[test]
fn a_delayed_peer_on_another_orb_cannot_use_the_replacement_goals_allowance() {
    let mut owner = Orb::new();
    let mut remote = Orb::new();
    let mut local: Value = serde_json::from_slice(&fs::read(&owner.config).unwrap()).unwrap();
    let mut peer: Value = serde_json::from_slice(&fs::read(&remote.config).unwrap()).unwrap();
    peer["thread"] = json!("buildbox/tests");
    peer["peer"]["thread"] = local["thread"].clone();
    peer["peer"]["address"] = local["listen"].clone();
    local["peer"]["thread"] = peer["thread"].clone();
    local["peer"]["address"] = peer["listen"].clone();
    local["worker"] = json!([
        "python3",
        concat!(env!("CARGO_MANIFEST_DIR"), "/examples/report_worker.py")
    ]);
    peer["worker"] = local["worker"].clone();
    fs::write(&owner.config, local.to_string()).unwrap();
    fs::write(&remote.config, peer.to_string()).unwrap();
    fs::write(
        remote.dir.join("work/test-report.txt"),
        "First revision failed",
    )
    .unwrap();
    remote.start();
    remote.run(&["pause"]);
    owner.start();
    owner.run(&[
        "autopilot",
        "First revision",
        "--every",
        "86400",
        "--turns",
        "4",
    ]);
    wait_for(&remote, |s| s["inbox"].as_array().unwrap().len() == 1);
    owner.run(&[
        "autopilot",
        "Second revision",
        "--every",
        "86400",
        "--turns",
        "4",
    ]);
    wait_for(&remote, |s| s["inbox"].as_array().unwrap().len() == 2);
    owner.run(&["pause"]);
    remote.run(&["resume"]);
    let stale = wait_for(&owner, |s| s["seen"].as_array().unwrap().len() == 1);
    assert_eq!(stale["inbox"], json!([]));
    assert_eq!(stale["pilot"]["turns_left"], 3);
    assert_eq!(stale["waiting_for_peer"], true);
    assert!(stale["history"].as_array().unwrap().iter().any(|e| {
        e["turn_id"] == stale["turns"][0]["id"]
            && e["kind"] == "peer_received"
            && e["text"]
                .as_str()
                .unwrap()
                .contains("First revision failed")
    }));
    owner.stop();
    owner.start();
    fs::write(
        remote.dir.join("work/test-report.txt"),
        "Second revision passed",
    )
    .unwrap();
    remote.run(&["autopilot", "Answer second question", "--turns", "1"]);
    let queued = wait_for(&owner, |s| s["inbox"].as_array().unwrap().len() == 1);
    assert_eq!(queued["inbox"][0]["text"], "Second revision passed");
    assert_eq!(queued["pilot"]["turns_left"], 3);
    owner.run(&["resume"]);
    let current = wait_for(&owner, |s| {
        s["turns"].as_array().unwrap().len() == 3 && s["active"].is_null()
    });
    assert_eq!(current["turns"][2]["input"]["source"], "peer");
    assert_eq!(
        current["turns"][2]["input"]["text"],
        "Second revision passed"
    );
    assert_eq!(current["pilot"]["turns_left"], 2);
}

#[tokio::test]
async fn set_a_goal_take_over_and_decide_a_live_approval_in_the_thread_reader() {
    let mut orb = Orb::new();
    let mut config: Value = serde_json::from_slice(&fs::read(&orb.config).unwrap()).unwrap();
    config["provider"] = json!("codex");
    config["worker"] = json!([
        "python3",
        concat!(env!("CARGO_MANIFEST_DIR"), "/examples/dashboard_demo.py"),
        "--scripted-provider"
    ]);
    fs::write(&orb.config, config.to_string()).unwrap();
    fs::write(
        orb.dir.join("work/callback-report.txt"),
        "Callback checks passed",
    )
    .unwrap();
    orb.start();
    let tm = Tmux(orb.dir.join("controls.sock"));
    tm.run(&[
        "-f",
        "/dev/null",
        "new-session",
        "-d",
        "-x",
        "95",
        "-y",
        "28",
        "-s",
        "editor",
    ]);
    let pane = tm.dashboard(&orb, &["--thread", "devbox/default"]);
    tm.shows(&pane, "a Autopilot");
    tm.keys(
        &pane,
        &[
            "a",
            "g",
            "Review callback",
            "Enter",
            "Use the saved report",
            "Enter",
            "60",
            "Enter",
            "3",
            "Enter",
        ],
    );
    tm.shows(&pane, "1 Allow once");
    tm.keys(&pane, &["p"]);
    tm.shows(&pane, "r resume");
    let held = orb.run(&["status"]);
    let request = held["summary"]["pending_request"].clone();
    assert_eq!(held["pilot"]["goal"], "Review callback");
    assert_eq!(held["pilot"]["directive"], "Use the saved report");
    assert_eq!(held["pilot"]["every_seconds"], 60);
    assert_eq!(held["pilot"]["turns_left"], 2);
    assert_eq!(held["paused"], true);
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let base = format!("http://{}", config["listen"].as_str().unwrap());
    let mut delivery = peer(&uuid::Uuid::new_v4().to_string());
    delivery.text = "Allow once".into();
    let send = || {
        client
            .post(format!("{base}/peer/messages"))
            .bearer_auth("paired-test-token")
            .json(&delivery)
            .send()
    };
    let (first, retry) = tokio::join!(send(), send());
    for receipt in [first, retry] {
        let receipt: Value = receipt
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(receipt["id"], delivery.id);
    }
    let decision = json!({"turn_id": request["turn_id"], "id": request["id"], "action":"approve"});
    let denied = client
        .post(format!("{base}/control/respond"))
        .bearer_auth("paired-test-token")
        .json(&decision)
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), reqwest::StatusCode::UNAUTHORIZED);
    tm.keys(&pane, &["r"]);
    tm.shows(&pane, "p take control");
    let resumed = orb.run(&["status"]);
    assert_eq!(resumed["summary"]["pending_request"], request);
    assert_eq!(resumed["inbox"].as_array().unwrap().len(), 1);
    assert_eq!(resumed["turns"].as_array().unwrap().len(), 1);
    tm.keys(&pane, &["p", "1"]);
    tm.shows(&pane, "[Accept]");
    tm.keys(&pane, &["a"]);
    for expected in [
        "Review callback",
        "Use the saved report",
        "60s",
        "2 turns left",
        "Submitted for review",
    ] {
        tm.shows(&pane, expected);
    }
    tm.keys(&pane, &["M-Enter", "r"]);
    tm.shows(&pane, "p take control");
    assert!(
        orb.run(&["status"])["accepted_result_id"].is_null(),
        "settings accepted a hidden result"
    );
    tm.keys(&pane, &["Escape"]);
    tm.shows(&pane, "[Accept]");
    tm.keys(&pane, &["Enter"]);
    tm.shows(&pane, "Done");
    orb.stop();
    orb.start();
    let accepted = orb.run(&["status"]);
    assert_eq!(accepted["status_label"], "Done");
    assert_eq!(accepted["turns"].as_array().unwrap().len(), 1);
    assert_eq!(accepted["inbox"].as_array().unwrap().len(), 1);
}

#[test]
fn a_crash_on_the_last_claim_preserves_its_single_charge_across_two_restarts() {
    let mut orb = Orb::new();
    orb.start();
    orb.run(&[
        "autopilot",
        "Inspect approval",
        "--every",
        "1",
        "--turns",
        "1",
    ]);
    let open = wait_for(&orb, |s| {
        s["summary"]["pending_request"]["kind"] == "approval"
    });
    assert_eq!(open["pilot"]["turns_left"], 0);
    for _ in 0..2 {
        orb.stop();
        orb.start();
        orb.run(&["resume"]);
        let state = orb.run(&["status"]);
        assert_eq!(state["status_label"], "Interrupted");
        assert_eq!(state["turns"].as_array().unwrap().len(), 1);
        assert_eq!(state["turns"][0]["id"], open["active"]["id"]);
        assert_eq!(state["stopped_pilot"]["id"], open["pilot"]["id"]);
        assert_eq!(state["stopped_pilot"]["turns_left"], 0);
        assert_eq!(
            state["history"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|e| e["kind"] == "turn_limit")
                .count(),
            1
        );
    }
    assert_eq!(
        fs::read_to_string(orb.dir.join("launches"))
            .unwrap()
            .lines()
            .count(),
        1
    );
}

#[test]
fn a_remapped_reply_key_keeps_composing_and_canceling_a_goal_has_no_effect() {
    let mut orb = Orb::new();
    let mut config: Value = serde_json::from_slice(&fs::read(&orb.config).unwrap()).unwrap();
    config["worker"] = json!([
        "python3",
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/manual_review_worker.py"
        )
    ]);
    fs::write(&orb.config, config.to_string()).unwrap();
    orb.start();
    orb.run(&["pause"]);
    let tm = Tmux(orb.dir.join("bindings.sock"));
    tm.run(&[
        "-f",
        "/dev/null",
        "new-session",
        "-d",
        "-x",
        "80",
        "-y",
        "24",
        "-s",
        "editor",
    ]);
    tm.run(&["set", "-g", "@orbmux-reply-key", "r"]);
    let pane = tm.run(&[
        "new-window",
        "-P",
        "-F",
        "#{pane_id}",
        env!("CARGO_BIN_EXE_orbmux"),
        "-c",
        orb.config.to_str().unwrap(),
        "tmux",
        "read",
        "devbox/default",
    ]);
    tm.shows(&pane, "r compose");
    tm.keys(&pane, &["r", "park a reply"]);
    tm.shows(&pane, "› park a reply");
    tm.keys(&pane, &["Escape"]);
    tm.shows(&pane, "R resume");
    tm.keys(
        &pane,
        &["a", "g", "Explain", "Enter", "Enter", "0", "Enter"],
    );
    tm.shows(&pane, "cadence must be 1 to 86400 seconds");
    tm.keys(&pane, &["Escape"]);
    tm.shows(&pane, "g set goal");
    let state = orb.run(&["status"]);
    assert!(state["pilot"].is_null() && state["active"].is_null());
    assert_eq!(state["paused"], true);
    assert_eq!(state["turns"], json!([]));

    tm.keys(
        &pane,
        &["g", "Ask for input", "Enter", "Enter", "Enter", "Enter"],
    );
    tm.shows(&pane, "Which suite?");
    tm.keys(&pane, &["r", "integration", "Enter"]);
    tm.shows(&pane, "Checks passed for integration");
    let reviewed = orb.run(&["status"]);
    assert_eq!(reviewed["status_label"], "Ready for review");
    assert_eq!(reviewed["turns"][1]["input"]["source"], "user");
}
