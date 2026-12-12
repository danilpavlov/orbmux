mod common;
#[path = "common/hosts.rs"]
mod hosts;
#[path = "common/tmux.rs"]
mod tmux;

use common::Orb;
use hosts::chain;
use serde_json::Value;
use std::{
    fs,
    process::Command,
    thread::sleep,
    time::{Duration, Instant},
};
use tmux::Tmux;

const FEATURE: &str = "buildbox/a-feature";

fn park(orb: &Orb, host: &str, session: &str, name: &str) -> String {
    let row = orb.run(&[
        "park",
        "Stream and review",
        "--host",
        host,
        "--session",
        session,
        "--name",
        name,
    ]);
    format!("{host}/{}", row["thread_id"].as_str().unwrap())
}

fn status(orb: &Orb, thread: &str, expected: &str) -> Value {
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let state = orb.run(&["--thread", thread, "status"]);
        if state["summary"]["status"] == expected
            && state["turns"][0]["reply"]
                .as_str()
                .is_some_and(|reply| reply.contains("Stream line 59"))
        {
            return state;
        }
        assert!(Instant::now() < deadline, "{thread}: {state}");
        sleep(Duration::from_millis(25));
    }
}

fn provider_pid(orb: &Orb) -> String {
    let launches = fs::read_to_string(orb.dir.join("work/processes")).unwrap();
    assert_eq!(launches.lines().count(), 1, "provider was relaunched");
    let pid = launches.trim();
    let process = Command::new("ps")
        .args(["-p", pid, "-o", "stat="])
        .output()
        .unwrap();
    let state = String::from_utf8(process.stdout).unwrap();
    assert!(
        process.status.success() && !state.trim_start().starts_with('Z'),
        "provider {pid} exited"
    );
    pid.to_owned()
}

fn capture(tm: &Tmux, pane: &str) -> String {
    tmux::table_text(&tm.run(&["capture-pane", "-p", "-t", pane]))
}

fn wait_hidden(tm: &Tmux, pane: &str, text: &str) {
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let frame = capture(tm, pane);
        if !frame.contains(text) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "still showing {text:?} in\n{frame}"
        );
        sleep(Duration::from_millis(30));
    }
}

#[test]
fn reopening_sessions_from_an_empty_dashboard_shows_active_sessions() {
    let mut orb = Orb::new();
    orb.start();
    orb.run(&["archive-session", "devbox/default"]);
    let tm = Tmux(orb.dir.join("sessions.sock"));
    tm.run(&["-f", "/dev/null", "new-session", "-d", "/bin/sh"]);
    let board = tm.dashboard(&orb, &[]);

    tm.shows(&board, "s sessions");
    tm.keys(&board, &["s", "Tab"]);
    tm.shows_row(&board, "default devbox");
    tm.keys(&board, &["Escape"]);
    tm.shows(&board, "s sessions");
    tm.keys(&board, &["s"]);
    tm.shows(&board, "Active sessions");
    tm.shows(&board, "No active sessions");
    tm.keys(&board, &["Tab"]);
    tm.shows_row(&board, "default devbox");
}

#[test]
fn archived_members_keep_their_processes_and_live_history_across_dashboard_reopen() {
    let (parent, owner, remote) = chain();
    owner.run(&["create-session", FEATURE, "OAuth"]);
    remote.run(&["create-session", "devbox/a-feature", "OAuth"]);
    let local = park(&owner, "buildbox", FEATURE, "Local callback");
    let away = park(&owner, "devbox", FEATURE, "Remote callback");
    park(&remote, "devbox", "devbox/a-feature", "Separate task");

    let tm = Tmux(owner.dir.join("archive.sock"));
    let shell = tm.run(&[
        "-f",
        "/dev/null",
        "new-session",
        "-d",
        "-P",
        "-F",
        "#{pane_id}",
        "-x",
        "120",
        "-y",
        "40",
        "-s",
        "oauth",
        "/bin/sh",
    ]);
    tm.run(&["set-option", "-t", "oauth", "@orbmux-session", FEATURE]);
    let native_identity = || {
        tm.run(&[
            "display-message",
            "-p",
            "-t",
            &shell,
            "#{session_id} #{window_id} #{pane_id} #{pane_pid} #{@orbmux-session}",
        ])
    };
    let original = native_identity();
    let board = tm.dashboard(&owner, &[]);
    let upstream = tm.dashboard(&parent, &[]);
    let execution = tm.dashboard(&remote, &[]);
    tm.shows(&board, "Local callback");
    tm.shows(&upstream, "Remote callback");
    tm.shows(&execution, "Remote callback");
    tm.keys(&board, &["s"]);
    tm.shows(&board, "Active sessions");

    for step in ["step-stream", "step-review"] {
        fs::write(owner.dir.join("work").join(step), "").unwrap();
    }
    owner.run(&["--thread", &local, "send"]);
    let local_before = status(&owner, &local, "waiting_for_you");
    owner.run(&["--thread", &away, "send"]);
    let remote_before = status(&remote, &away, "working");
    let pids = (provider_pid(&owner), provider_pid(&remote));

    tm.keys(&board, &["a"]);
    tm.shows(&board, "Archived buildbox / OAuth.");
    wait_hidden(&tm, &board, "OAuth buildbox");
    wait_hidden(&tm, &upstream, "Remote callback");
    assert!(!capture(&tm, &upstream).contains("Local callback"));
    tm.shows(&upstream, "Separate task");
    tm.keys(&board, &["Tab"]);
    tm.shows(&board, "Archived sessions");
    tm.shows_row(&board, "OAuth buildbox");
    tm.shows(&board, "working...");
    assert!(!capture(&tm, &board).contains("OAuth devbox"));
    tm.keys(&board, &["Enter"]);
    tm.shows(&board, "Remote callback");
    tm.shows(&board, "working...");
    for step in ["step-stream", "step-review"] {
        fs::write(remote.dir.join("work").join(step), "").unwrap();
    }
    let advanced = status(&parent, &away, "waiting_for_you");
    assert_eq!(advanced["active"]["id"], remote_before["active"]["id"]);
    assert!(
        advanced["turns"][0]["reply"]
            .as_str()
            .unwrap()
            .starts_with(remote_before["turns"][0]["reply"].as_str().unwrap())
    );
    assert!(
        advanced["turns"][0]["reply"]
            .as_str()
            .unwrap()
            .contains("More output 59")
    );
    tm.shows(&board, "Approval");
    tm.shows(&execution, "Remote callback");
    let late = park(&owner, "devbox", FEATURE, "Added while archived");
    tm.shows(&board, "Added while archived");
    assert!(!capture(&tm, &upstream).contains("Added while archived"));
    tm.keys(&board, &["q"]);
    tm.keys(&upstream, &["q"]);

    let upstream = tm.dashboard(&parent, &[]);
    tm.shows(&upstream, "Separate task");
    assert!(!capture(&tm, &upstream).contains("Local callback"));
    tm.keys(&upstream, &["s", "Tab"]);
    tm.shows_row(&upstream, "OAuth buildbox");
    tm.shows(&upstream, "2 * Waiting for you");
    tm.keys(&upstream, &["Enter"]);
    tm.shows(&upstream, "Local callback");
    tm.shows(&upstream, "Remote callback");
    assert_eq!(
        capture(&tm, &upstream).matches("* Waiting for you").count(),
        2
    );
    tm.keys(&upstream, &["Escape"]);
    tm.shows(&upstream, "Archived sessions");
    tm.keys(&upstream, &["r"]);
    tm.shows(&upstream, "Restored buildbox / OAuth.");
    tm.shows(&upstream, "Active sessions");
    tm.keys(&upstream, &["Enter"]);
    tm.shows(&upstream, "Local callback");
    tm.keys(&upstream, &["Escape"]);
    tm.shows(&upstream, "Active sessions");
    tm.keys(&upstream, &["Tab"]);
    tm.shows(&upstream, "No archived sessions");

    let board = tm.dashboard(&owner, &[]);
    tm.shows(&board, "Remote callback");
    assert_eq!(owner.run(&["session", FEATURE])["archived"], false);
    assert_eq!(
        status(&owner, &local, "waiting_for_you")["turns"],
        local_before["turns"]
    );
    assert_eq!(
        status(&owner, &away, "waiting_for_you")["turns"],
        advanced["turns"]
    );
    assert_eq!((provider_pid(&owner), provider_pid(&remote)), pids);
    assert_eq!(native_identity(), original);
    let mut members: Vec<_> = parent
        .run(&["list"])
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["session_id"] == "a-feature" && row["session_host"] == "buildbox")
        .map(|row| {
            format!(
                "{}/{}",
                row["execution_host"].as_str().unwrap(),
                row["thread_id"].as_str().unwrap()
            )
        })
        .collect();
    let mut expected = [local, away, late];
    expected.sort();
    members.sort();
    assert_eq!(members, expected);
}

#[test]
fn empty_session_archive_is_durable_idempotent_and_only_the_owner_can_change_it() {
    let (parent, relay, mut owner) = chain();
    let key = "devbox/empty";
    owner.run(&["create-session", key, "Empty"]);
    // A local reference on the relay must never shadow the owning orb.
    relay.run(&["create-session", key, "Local reference"]);
    for _ in 0..2 {
        parent.run(&["archive-session", key]);
    }
    assert_eq!(owner.run(&["session", key])["archived"], true);
    let reference = relay.run(&["session", key]);
    assert_eq!(reference["archived"], true);
    assert_eq!(reference["session_name"], "Local reference");
    assert!(
        relay
            .run(&["list-sessions", "--all"])
            .as_array()
            .unwrap()
            .contains(&reference)
    );
    assert!(
        !relay
            .run(&["list-sessions"])
            .as_array()
            .unwrap()
            .contains(&reference)
    );
    owner.stop();
    let attempt = parent
        .command()
        .args(["restore-session", key])
        .output()
        .unwrap();
    assert!(!attempt.status.success());
    let panels = parent.run(&["hosts", "--all"]);
    let cached = panels
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["host"] == "devbox")
        .unwrap();
    assert_eq!(cached["online"], false);
    assert_eq!(relay.run(&["session", key])["archived"], true);
    assert!(
        cached["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["session_id"] == "empty" && s["archived"] == true)
    );
    owner.start();
    assert_eq!(owner.run(&["session", key])["archived"], true);
    for _ in 0..2 {
        parent.run(&["restore-session", key]);
    }
    assert_eq!(owner.run(&["session", key])["archived"], false);
}

#[test]
fn legacy_tmux_imports_wait_for_remote_threads_and_respect_an_explicit_restore() {
    let mut owner = hosts::orb("buildbox", &[]);
    let mut remote = hosts::orb("devbox", &["buildbox"]);
    hosts::link(&owner, &remote);
    remote.start();
    owner.start();
    let empty = "buildbox/empty";
    let keep = "buildbox/keep";
    for session in [FEATURE, empty, keep] {
        owner.run(&["create-session", session, "Same name"]);
    }
    let member = park(&remote, "devbox", FEATURE, "Remote draft");
    remote.stop();
    owner.stop();
    let path = owner.dir.join("state.json");
    let mut old: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    old["version"] = 6.into();
    for (index, session) in [FEATURE, empty, keep].iter().enumerate() {
        old["native_sessions"][*session] = serde_json::json!({
            "socket": "/retired/tmux.sock", "pid": 42, "handle": format!("${index}")
        });
    }
    fs::write(&path, old.to_string()).unwrap();
    owner.start();
    assert_eq!(owner.run(&["session", empty])["archived"], false);
    owner.run(&["restore-session", keep]);
    owner.stop();
    owner.start();

    remote.start();
    let active = owner.run(&["list-sessions"]);
    let ids: Vec<_> = active
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["session_id"].as_str().unwrap())
        .collect();
    assert!(ids.contains(&"a-feature") && ids.contains(&"keep") && !ids.contains(&"empty"));
    assert_eq!(owner.run(&["session", empty])["archived"], true);
    assert_eq!(
        remote.run(&["--thread", &member, "status"])["draft"],
        "Stream and review"
    );
}

#[test]
fn archived_rows_identify_offline_owners_and_cached_member_statuses() {
    let (parent, owner, mut remote) = chain();
    owner.run(&["create-session", FEATURE, "Remote work"]);
    park(&owner, "devbox", FEATURE, "Cached member");
    owner.run(&["archive-session", FEATURE]);
    remote.run(&["create-session", "devbox/empty", "Empty"]);
    parent.run(&["archive-session", "devbox/empty"]);
    parent.run(&["hosts", "--all"]);
    remote.stop();
    let tm = Tmux(parent.dir.join("offline.sock"));
    tm.run(&[
        "-f",
        "/dev/null",
        "new-session",
        "-d",
        "-x",
        "140",
        "-y",
        "30",
        "/bin/sh",
    ]);
    let board = tm.dashboard(&parent, &[]);
    tm.shows(&board, "s sessions");
    tm.keys(&board, &["s", "Tab"]);
    tm.shows(&board, "Archived sessions");
    tm.shows(&board, "devbox offline · last contact");
    let frame = capture(&tm, &board);
    for session in ["Empty devbox", "Remote work buildbox"] {
        let row = frame.lines().find(|line| line.contains(session)).unwrap();
        assert!(row.contains("devbox offline · last contact"), "{row}");
        if session.starts_with("Remote work") {
            assert!(row.contains("1 Parked"), "{row}");
        }
    }
    tm.run(&["resize-window", "-t", &board, "-x", "44", "-y", "30"]);
    tm.shows(&board, "devbox offline · last contact");
}

#[test]
fn a_pre_archive_catalog_starts_active_and_a_failed_write_can_be_retried() {
    let mut orb = Orb::new();
    let key = "devbox/legacy";
    orb.start();
    orb.run(&["create-session", key, "Legacy"]);
    orb.stop();
    let path = orb.dir.join("state.json");
    let mut catalog: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    for session in catalog["sessions"].as_object_mut().unwrap().values_mut() {
        session.as_object_mut().unwrap().remove("archived");
    }
    fs::write(&path, catalog.to_string()).unwrap();
    orb.start();
    assert_eq!(orb.run(&["session", key])["archived"], false);
    let scratch = orb.dir.join("state.json.tmp");
    fs::create_dir(&scratch).unwrap();
    let failed = orb
        .command()
        .args(["archive-session", key])
        .output()
        .unwrap();
    assert!(!failed.status.success());
    assert_eq!(orb.run(&["session", key])["archived"], false);
    fs::remove_dir(scratch).unwrap();
    let tm = Tmux(orb.dir.join("legacy.sock"));
    tm.run(&["-f", "/dev/null", "new-session", "-d", "/bin/sh"]);
    let board = tm.dashboard(&orb, &[]);
    tm.shows(&board, "s sessions");
    tm.keys(&board, &["s"]);
    tm.shows_row(&board, "Legacy devbox");
    tm.keys(&board, &["Down", "a"]);
    wait_hidden(&tm, &board, "Legacy devbox");
    assert_eq!(orb.run(&["session", "devbox/default"])["archived"], false);
    tm.keys(&board, &["q"]);
    orb.stop();
    orb.start();
    assert_eq!(orb.run(&["session", key])["archived"], true);
}

#[test]
fn the_owner_can_archive_a_session_first_parked_on_its_execution_host() {
    let (parent, owner, remote) = chain();
    let key = "buildbox/older-feature";
    let thread = remote.run(&[
        "park",
        "Investigate",
        "--name",
        "Remote only",
        "--session",
        key,
        "--session-name",
        "Earlier work",
    ]);
    let panels = parent.run(&["hosts", "--all"]);
    let owned = panels
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["host"] == "buildbox")
        .unwrap();
    assert!(
        owned["sessions"].as_array().unwrap().iter().any(|s| {
            s["session_id"] == "older-feature"
                && s["session_name"] == "Earlier work"
                && s["archived"] == false
        }),
        "missing remote-only session: {owned}"
    );
    parent.run(&["archive-session", key]);
    assert_eq!(owner.run(&["session", key])["archived"], true);
    let member = format!("devbox/{}", thread["thread_id"].as_str().unwrap());
    assert_eq!(
        remote.run(&["--thread", &member, "status"])["summary"],
        thread
    );
    let missing = owner
        .command()
        .args(["archive-session", "buildbox/unknown"])
        .output()
        .unwrap();
    assert!(!missing.status.success());
}

#[test]
fn thread_archive_is_independent_of_session_and_persists_on_execution_host() {
    let (_, owner, mut remote) = chain();
    owner.run(&["create-session", FEATURE, "OAuth"]);
    let away = park(&owner, "devbox", FEATURE, "A callback");
    let sibling = park(&owner, "buildbox", FEATURE, "B callback");
    let tm = Tmux(owner.dir.join("archive-thread.sock"));
    tm.run(&["-f", "/dev/null", "new-session", "-d", "/bin/sh"]);
    let board = tm.dashboard(&owner, &[]);
    tm.shows(&board, "A callback");
    tm.keys(&board, &["s"]);
    tm.shows_row(&board, "OAuth buildbox");
    tm.keys(&board, &["Enter"]);
    tm.shows(&board, "Esc sessions");
    tm.keys(&board, &["a"]);
    wait_hidden(&tm, &board, "A callback");
    tm.shows(&board, "B callback");
    assert_eq!(owner.run(&["session", FEATURE])["archived"], false);
    assert_eq!(
        owner.run(&["--thread", &sibling, "status"])["summary"]["archived"],
        false
    );
    owner.run(&["--thread", &away, "archive-thread"]);
    remote.stop();
    remote.start();
    assert_eq!(
        remote.run(&["--thread", &away, "status"])["summary"]["archived"],
        true
    );
    tm.keys(&board, &["A"]);
    tm.shows(&board, "Archived threads");
    tm.shows(&board, "A callback");
    wait_hidden(&tm, &board, "B callback");
    tm.keys(&board, &["Enter"]);
    tm.shows(&board, "[Archived]");
    tm.shows(&board, "Stream and review");
    tm.keys(&board, &["Escape"]);
    tm.shows(&board, "r restore");
    tm.keys(&board, &["r"]);
    tm.shows(&board, "B callback");
    tm.shows(&board, "A callback");
    assert_eq!(
        remote.run(&["--thread", &away, "status"])["summary"]["archived"],
        false
    );

    owner.run(&["--thread", &away, "send"]);
    let before = status(&remote, &away, "working");
    let pid = provider_pid(&remote);
    tm.keys(&board, &["Enter"]);
    tm.shows(&board, "Stream line 59");
    tm.keys(&board, &["F6"]);
    tm.shows(&board, "B callback");
    wait_hidden(&tm, &board, "A callback");
    for step in ["step-stream", "step-review"] {
        fs::write(remote.dir.join("work").join(step), "").unwrap();
    }
    let after = status(&remote, &away, "waiting_for_you");
    assert_eq!(after["summary"]["archived"], true);
    assert_eq!(before["active"]["id"], after["active"]["id"]);
    assert_eq!(pid, provider_pid(&remote));
}
