mod common;
#[path = "common/tmux.rs"]
mod tmux;

use common::Orb;
use serde_json::{Value, json};
use std::{
    fs,
    process::Command,
    sync::Barrier,
    thread::{self, sleep},
    time::{Duration, Instant},
};
use tmux::Tmux;

const DEFAULT: &str = "devbox/default";

fn started_orb(adapter: &str) -> Orb {
    let mut orb = Orb::new();
    let mut config: Value = serde_json::from_slice(&fs::read(&orb.config).unwrap()).unwrap();
    config["provider"] = json!(adapter);
    config["worker"] = json!([
        "python3",
        "-B",
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/supervised_provider.py"
        ),
        orb.dir,
        adapter
    ]);
    fs::write(&orb.config, config.to_string()).unwrap();
    orb.start();
    orb
}

fn parked(orb: &Orb, prompt: &str) -> String {
    let row = orb.run(&["park", prompt, "--session", "devbox/demo", "--name", prompt]);
    format!("devbox/{}", row["thread_id"].as_str().unwrap())
}

fn status(orb: &Orb, thread: &str) -> Value {
    orb.run(&["--thread", thread, "status"])
}

fn wait_for(orb: &Orb, thread: &str, matches: impl Fn(&Value) -> bool) -> Value {
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let state = status(orb, thread);
        if matches(&state) {
            return state;
        }
        assert!(
            Instant::now() < deadline,
            "last state for {thread}: {state}"
        );
        sleep(Duration::from_millis(30));
    }
}

fn finished(orb: &Orb, thread: &str, count: usize) -> Value {
    wait_for(orb, thread, |s| {
        s["active"].is_null() && s["turns"].as_array().unwrap().len() == count
    })
}

fn waiting(orb: &Orb, thread: &str) -> Value {
    wait_for(orb, thread, |s| s["summary"]["pending_request"]["id"] == 7)
}

fn active(state: &Value) -> &str {
    state["active"]["id"].as_str().unwrap()
}

fn records(orb: &Orb, event: &str) -> Vec<Value> {
    let path = orb.dir.join("provider.jsonl");
    if !path.exists() {
        return vec![];
    }
    fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|row| row["event"] == event)
        .collect()
}

fn race(orb: &Orb, args: &[&str]) {
    let barrier = Barrier::new(2);
    let run = || {
        barrier.wait();
        orb.command().args(args).output().unwrap()
    };
    let (first, second) = thread::scope(|scope| {
        let first = scope.spawn(run);
        (run(), first.join().unwrap())
    });
    assert_ne!(
        first.status.success(),
        second.status.success(),
        "exactly one {args:?} should succeed: {first:?} / {second:?}"
    );
}

fn rejected(orb: &Orb, args: &[&str]) {
    let result = orb.command().args(args).output().unwrap();
    assert!(!result.status.success(), "unexpected success: {args:?}");
}

fn assert_exited(pid: &Value) {
    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        let result = Command::new("ps")
            .args(["-p", &pid.to_string(), "-o", "stat="])
            .output()
            .unwrap();
        assert!(
            result.stderr.is_empty() && matches!(result.status.code(), Some(0 | 1)),
            "cannot check provider {pid}: {result:?}"
        );
        let stat = String::from_utf8(result.stdout).unwrap();
        // After SIGKILL of its parent, a dead provider can await reaping by init.
        if stat.trim().is_empty() || stat.trim_start().starts_with('Z') {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "provider {pid} still running: {stat}"
        );
        sleep(Duration::from_millis(30));
    }
}

#[test]
fn concurrent_threads_survive_closing_both_readers_and_route_colliding_requests() {
    let orb = started_orb("codex");
    let a = parked(&orb, "wait A");
    let b = parked(&orb, "wait B");
    race(&orb, &["--thread", &a, "send"]);
    let a_running = waiting(&orb, &a);
    orb.run(&["--thread", &b, "send"]);
    let b_running = waiting(&orb, &b);
    assert_ne!(
        a_running["provider_thread_id"],
        b_running["provider_thread_id"]
    );
    let a_turn = active(&a_running);
    let b_turn = active(&b_running);
    assert_ne!(a_turn, b_turn);
    assert_eq!(a_running["turns"].as_array().unwrap().len(), 1);
    assert_eq!(records(&orb, "spawn").len(), 2);
    let effects = records(&orb, "effect");
    assert_eq!(effects.len(), 2);
    assert_eq!(effects[0]["claim"], a_turn);
    assert_eq!(effects[1]["claim"], b_turn);
    let tm = Tmux(orb.dir.join("tmux.sock"));
    tm.run(&[
        "-f",
        "/dev/null",
        "new-session",
        "-d",
        "-x",
        "100",
        "-y",
        "32",
        "-s",
        "editor",
        "/bin/sh",
    ]);
    let pane_a = tm.dashboard(&orb, &["--thread", &a]);
    let pane_b = tm.dashboard(&orb, &["--thread", &b]);
    tm.shows(&pane_a, "Partial wait A");
    tm.shows(&pane_b, "Partial wait B");
    tm.run(&["kill-window", "-t", &pane_a]);
    tm.run(&["kill-window", "-t", &pane_b]);

    orb.run(&["--thread", &a, "say", "follow up"]);
    rejected(&orb, &["--thread", &a, "approve", b_turn, "7"]);
    rejected(&orb, &["--thread", &a, "stop", b_turn]);
    orb.run(&["--thread", &b, "decline", b_turn, "7"]);
    let done = finished(&orb, &b, 1);
    assert_eq!(done["turns"][0]["reply"], "Partial wait B decline");
    assert_eq!(done["summary"]["status"], "turn_finished");
    assert_eq!(status(&orb, &a)["active"], a_running["active"]);
    let pane_a = tm.dashboard(&orb, &["--thread", &a]);
    let pane_b = tm.dashboard(&orb, &["--thread", &b]);
    tm.shows(&pane_a, "1 Allow once");
    tm.shows(&pane_b, "Turn finished");
    assert_eq!(records(&orb, "spawn").len(), 2);
    assert_eq!(records(&orb, "effect"), effects);
    tm.keys(&pane_a, &["1"]);
    let done = finished(&orb, &a, 2);
    assert_eq!(done["turns"][0]["reply"], "Partial wait A accept");
    assert_eq!(done["turns"][1]["reply"], "Partial follow up");
    assert_eq!(done["provider_thread_id"], a_running["provider_thread_id"]);
    assert_eq!(
        records(&orb, "thread/resume")[0]["thread"],
        done["provider_thread_id"]
    );
    assert_eq!(records(&orb, "effect").len(), 3);
}

#[test]
fn user_stop_is_durable_correlated_and_preserves_queued_work_and_partial_output() {
    let mut orb = started_orb("codex");
    orb.run(&["say", "wait original"]);
    let running = waiting(&orb, DEFAULT);
    let turn = active(&running);
    orb.run(&["say", "queued follow up"]);
    // A failed durable stop must leave the same provider and request usable.
    let scratch = orb.dir.join("state.json.tmp");
    fs::create_dir(&scratch).unwrap();
    rejected(&orb, &["stop", turn]);
    assert_eq!(status(&orb, DEFAULT)["active"], running["active"]);
    fs::remove_dir(scratch).unwrap();
    race(&orb, &["stop", turn]);
    let stopped = finished(&orb, DEFAULT, 1);
    assert_eq!(stopped["turns"][0]["outcome"]["kind"], "interrupted");
    assert!(
        stopped["turns"][0]["outcome"]["reason"]
            .as_str()
            .unwrap()
            .to_lowercase()
            .contains("user")
    );
    assert_eq!(stopped["turns"][0]["reply"], "Partial wait original");
    assert_eq!(stopped["turns"][0]["requests"][0]["state"], "closed");
    assert_eq!(stopped["summary"]["status"], "interrupted");
    assert_eq!(stopped["inbox"][0]["text"], "queued follow up");
    assert_exited(&records(&orb, "spawn")[0]["pid"]);
    orb.stop();
    orb.start();
    let reopened = status(&orb, DEFAULT);
    assert_eq!(reopened["turns"], stopped["turns"]);
    assert_eq!(reopened["inbox"], stopped["inbox"]);
    orb.run(&["say", "wait replacement"]);
    let current = waiting(&orb, DEFAULT);
    rejected(&orb, &["stop", turn]);
    rejected(&orb, &["approve", turn, "7"]);
    assert_ne!(active(&current), turn);
    assert_eq!(current["provider_thread_id"], running["provider_thread_id"]);
    orb.run(&["approve", active(&current), "7"]);
    let done = finished(&orb, DEFAULT, 3);
    assert_eq!(done["turns"][2]["reply"], "Partial queued follow up");
    assert_eq!(records(&orb, "effect").len(), 3);
    assert_eq!(records(&orb, "thread/start").len(), 1);
    assert_eq!(records(&orb, "thread/resume").len(), 2);
}

#[test]
fn restart_recovers_every_active_claim_without_repeating_effects_and_keeps_a_crash_distinct() {
    let mut orb = started_orb("codex");
    let a = parked(&orb, "wait first");
    let b = parked(&orb, "wait second");
    for key in [&a, &b] {
        orb.run(&["--thread", key, "send"]);
    }
    let a_running = waiting(&orb, &a);
    let b_running = waiting(&orb, &b);
    orb.run(&["--thread", &b, "say", "already queued"]);
    let effects = records(&orb, "effect");
    assert_eq!(effects.len(), 2);
    orb.stop();
    for row in &effects {
        assert_exited(&row["pid"]);
    }
    for _ in 0..2 {
        orb.start();
        for (key, running) in [(&a, &a_running), (&b, &b_running)] {
            let state = finished(&orb, key, 1);
            let turn = &state["turns"][0];
            assert_eq!(turn["id"], active(running));
            assert_eq!(turn["reply"], running["turns"][0]["reply"]);
            assert_eq!(turn["outcome"]["kind"], "interrupted");
            assert!(
                turn["outcome"]["reason"]
                    .as_str()
                    .unwrap()
                    .to_lowercase()
                    .contains("restart")
            );
            assert_eq!(turn["requests"][0]["state"], "closed");
            assert_eq!(state["summary"]["status"], "interrupted");
            assert_eq!(state["provider_thread_id"], running["provider_thread_id"]);
        }
        orb.stop();
    }
    orb.start();
    orb.run(&["--thread", &a, "say", "crash"]);
    let failed = finished(&orb, &a, 2);
    let crash = &failed["turns"][1];
    assert_eq!(failed["summary"]["status"], "failed");
    assert_eq!(crash["reply"], "Partial crash");
    assert_eq!(crash["outcome"]["kind"], "failed");
    assert!(!crash["outcome"]["error"].is_null());
    assert_eq!(crash["requests"][0]["state"], "closed");
    let launches = records(&orb, "effect");
    assert_eq!(launches.len(), 3);
    assert_eq!(launches[..2], effects);
    assert_eq!(launches[2]["thread"], a_running["provider_thread_id"]);
    assert_eq!(records(&orb, "thread/resume").len(), 1);
    let untouched = status(&orb, &b);
    assert_eq!(untouched["inbox"][0]["text"], "already queued");
    assert_eq!(untouched["turns"].as_array().unwrap().len(), 1);
}

#[test]
fn cancellation_during_handshake_never_sends_the_claimed_prompt() {
    let orb = started_orb("codex");
    fs::write(orb.dir.join("stall-initialize"), "").unwrap();
    orb.run(&["say", "work with side effects"]);
    let state = wait_for(&orb, DEFAULT, |s| {
        s["active"].is_object() && !records(&orb, "spawn").is_empty()
    });
    orb.run(&["stop", active(&state)]);
    let stopped = finished(&orb, DEFAULT, 1);
    assert_eq!(stopped["turns"][0]["outcome"]["kind"], "interrupted");
    assert!(stopped["provider_thread_id"].is_null());
    assert_exited(&records(&orb, "spawn")[0]["pid"]);
    assert!(records(&orb, "effect").is_empty());
    fs::remove_file(orb.dir.join("stall-initialize")).unwrap();
    orb.run(&["say", "fresh prompt"]);
    let done = finished(&orb, DEFAULT, 2);
    assert_eq!(done["turns"][1]["reply"], "Partial fresh prompt");
    assert_eq!(records(&orb, "effect").len(), 1);
    assert_eq!(records(&orb, "thread/start").len(), 1);
}

#[test]
fn a_stalled_command_worker_is_cancellable_and_dies_with_its_owning_orb() {
    let mut orb = started_orb("command");
    let a = parked(&orb, "wait command A");
    let b = parked(&orb, "wait command B");
    for key in [&a, &b] {
        orb.run(&["--thread", key, "send"]);
    }
    let a_running = wait_for(&orb, &a, |s| {
        s["turns"][0]["reply"] == "Partial wait command A"
    });
    let b_running = wait_for(&orb, &b, |s| {
        s["turns"][0]["reply"] == "Partial wait command B"
    });
    let effects = records(&orb, "effect");
    let helpers = records(&orb, "helper");
    let assert_group_exited = |thread: &str| {
        let worker = effects.iter().find(|e| e["thread"] == thread).unwrap();
        let helper = helpers.iter().find(|e| e["thread"] == thread).unwrap();
        assert_exited(&worker["pid"]);
        assert_exited(&helper["child"]);
    };
    orb.run(&["--thread", &a, "stop", active(&a_running)]);
    assert_group_exited(&a);
    assert_eq!(status(&orb, &b)["active"], b_running["active"]);
    orb.stop();
    assert_group_exited(&b);
    fs::write(orb.dir.join("release-helper"), "").unwrap();
    orb.start();
    let a_done = finished(&orb, &a, 1);
    let b_done = finished(&orb, &b, 1);
    assert_eq!(a_done["turns"][0]["outcome"]["kind"], "interrupted");
    assert_eq!(b_done["turns"][0]["outcome"]["kind"], "interrupted");
    assert_ne!(
        a_done["turns"][0]["outcome"]["reason"],
        b_done["turns"][0]["outcome"]["reason"]
    );
    assert_eq!(records(&orb, "effect"), effects);
    assert!(records(&orb, "helper-effect").is_empty());
}

#[test]
fn a_command_crash_closes_pipes_held_by_its_child_and_keeps_the_diagnostic() {
    let orb = started_orb("command");
    orb.run(&["say", "crash with helper"]);
    let failed = finished(&orb, DEFAULT, 1);
    assert_eq!(failed["summary"]["status"], "failed");
    let turn = &failed["turns"][0];
    assert_eq!(turn["reply"], "Partial crash with helper");
    assert!(
        turn["outcome"]["error"]
            .as_str()
            .unwrap()
            .contains("command crashed while helper held its output pipe")
    );
    assert_exited(&records(&orb, "helper")[0]["child"]);
    assert_eq!(records(&orb, "effect").len(), 1);
}

#[test]
fn a_failed_claim_never_launches_a_worker_and_retries_once_after_storage_recovers() {
    let mut orb = started_orb("command");
    orb.stop();
    let path = orb.dir.join("state.json");
    let mut catalog: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    catalog["threads"][DEFAULT]["inbox"] = json!([{
        "source": "user", "text": "claim exactly once", "hops": 0
    }]);
    fs::write(&path, catalog.to_string()).unwrap();
    let scratch = orb.dir.join("state.json.tmp");
    fs::create_dir(&scratch).unwrap();
    orb.start();
    let state = wait_for(&orb, DEFAULT, |_| {
        fs::read_to_string(orb.dir.join("orb.log"))
            .unwrap()
            .contains("claiming a turn")
    });
    assert!(state["active"].is_null());
    assert_eq!(state["turns"], json!([]));
    assert_eq!(state["inbox"], catalog["threads"][DEFAULT]["inbox"]);
    assert!(records(&orb, "spawn").is_empty());
    fs::remove_dir(scratch).unwrap();
    let done = finished(&orb, DEFAULT, 1);
    assert_eq!(done["turns"][0]["outcome"]["kind"], "completed");
    let effects = records(&orb, "effect");
    assert_eq!(effects.len(), 1);
    assert_eq!(effects[0]["claim"], done["turns"][0]["id"]);
    assert_eq!(records(&orb, "spawn").len(), 1);
}

#[test]
fn a_persisted_completion_wins_over_a_stale_stop_and_restart_during_process_cleanup() {
    let mut orb = started_orb("command");
    orb.run(&["say", "linger after completion"]);
    let completed = wait_for(&orb, DEFAULT, |s| {
        s["active"].is_object() && s["turns"][0]["outcome"]["kind"] == "completed"
    });
    rejected(&orb, &["stop", active(&completed)]);
    orb.stop();
    orb.start();
    let reopened = finished(&orb, DEFAULT, 1);
    assert_eq!(reopened["turns"], completed["turns"]);
    assert_eq!(reopened["summary"]["status"], "turn_finished");
    assert_eq!(records(&orb, "effect").len(), 1);
}

#[test]
fn a_missing_working_directory_fails_only_its_claim_and_requires_a_new_prompt() {
    let mut orb = started_orb("command");
    let dir = orb.dir.join("work/disappearing-checkout");
    fs::create_dir(&dir).unwrap();
    let draft = orb.run(&[
        "park",
        "original prompt",
        "--session",
        "devbox/demo",
        "--name",
        "Missing checkout",
        "--directory",
        dir.to_str().unwrap(),
    ]);
    let key = format!("devbox/{}", draft["thread_id"].as_str().unwrap());
    fs::remove_dir(&dir).unwrap();
    orb.run(&["--thread", &key, "send"]);
    let failed = finished(&orb, &key, 1);
    assert_eq!(failed["summary"]["status"], "failed");
    assert!(
        failed["turns"][0]["outcome"]["error"]
            .as_str()
            .unwrap()
            .contains("starting worker")
    );
    orb.run(&["say", "healthy thread"]);
    let healthy = finished(&orb, DEFAULT, 1);
    assert_eq!(healthy["turns"][0]["reply"], "Partial healthy thread");
    fs::create_dir(&dir).unwrap();
    orb.stop();
    orb.start();
    let reopened = status(&orb, &key);
    assert_eq!(reopened["turns"], failed["turns"]);
    orb.run(&["--thread", &key, "say", "inspect restored checkout"]);
    let done = finished(&orb, &key, 2);
    assert_eq!(
        done["turns"][1]["reply"],
        "Partial inspect restored checkout"
    );
    let effects = records(&orb, "effect");
    assert_eq!(effects.len(), 2);
    assert!(effects.iter().all(|e| e["prompt"] != "original prompt"));
}
