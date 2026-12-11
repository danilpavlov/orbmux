#[allow(dead_code)]
mod common;
#[allow(dead_code)]
#[path = "common/hosts.rs"]
mod hosts;
#[path = "common/tmux.rs"]
mod tmux;

use common::Orb;
use serde_json::{Value, json};
use std::{
    fs,
    path::Path,
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicU8, Ordering},
    },
    time::{Duration, Instant},
};
use tmux::Tmux;

const FEATURE: &str = "buildbox/a-feature";

fn start_private(orb: &mut Orb) {
    let mut command = orb.command();
    command.env("TMUX", format!("{}/daemon.sock,1,0", orb.dir.display()));
    orb.start_command(command);
}

fn private_chain() -> (Orb, Orb, Orb) {
    let mut parent = hosts::orb("laptop", &[]);
    let mut owner = hosts::orb("buildbox", &["laptop"]);
    let mut remote = hosts::orb("devbox", &["laptop", "buildbox"]);
    hosts::link(&parent, &owner);
    hosts::link(&owner, &remote);
    start_private(&mut remote);
    start_private(&mut owner);
    start_private(&mut parent);
    (parent, owner, remote)
}

fn rejected(orb: &Orb, args: &[&str]) -> String {
    let output = orb.command().args(args).output().unwrap();
    assert!(!output.status.success(), "{args:?} unexpectedly succeeded");
    String::from_utf8(output.stderr).unwrap()
}

fn wait_for(mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(8);
    while !condition() {
        assert!(Instant::now() < deadline, "condition never became true");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn create_with_tagged_terminal(tm: &Tmux, owner: &Orb, session: &str, name: &str) -> String {
    let id = tm.run(&[
        "-f",
        "/dev/null",
        "new-session",
        "-d",
        "-P",
        "-F",
        "#{session_id}",
        "-x",
        "120",
        "-y",
        "32",
        "-s",
        name,
        "/bin/sh",
    ]);
    tm.run(&["set-option", "-t", &id, "@orbmux-session", session]);
    owner.run(&["create-session", session, name]);
    id
}

fn panes(tm: &Tmux, handle: &str) -> String {
    tm.run(&[
        "list-panes",
        "-s",
        "-t",
        handle,
        "-F",
        "#{session_id} #{window_id} #{pane_id} #{pane_pid}",
    ])
}

fn park(orb: &Orb, host: &str, key: &str) -> String {
    let row = orb.run(&[
        "park",
        "Inspect the callback",
        "--host",
        host,
        "--session",
        key,
        "--name",
        "Callback",
    ]);
    format!("{host}/{}", row["thread_id"].as_str().unwrap())
}

fn preview(orb: &Orb, key: &str) -> Value {
    orb.run(&["delete-session", key])
}

fn decide(orb: &Orb, plan: &Value, action: &str) -> Value {
    orb.run(&[
        "delete-session",
        plan["session"].as_str().unwrap(),
        action,
        plan["confirmation"].as_str().unwrap(),
    ])
}

#[test]
fn cancel_and_replay_cannot_delete_a_same_named_session() {
    let (parent, owner, remote) = private_chain();
    owner.run(&["create-session", FEATURE, "OAuth"]);
    let local = park(&owner, "buildbox", FEATURE);
    let away = park(&owner, "devbox", FEATURE);
    let plan = preview(&parent, FEATURE);
    assert_eq!(plan["name"], "OAuth");
    assert_eq!(plan["members"]["buildbox"][0], local);
    assert_eq!(plan["members"]["devbox"][0], away);
    decide(&parent, &plan, "--cancel");
    assert!(
        !parent
            .command()
            .args([
                "delete-session",
                FEATURE,
                "--confirm",
                plan["confirmation"].as_str().unwrap()
            ])
            .output()
            .unwrap()
            .status
            .success()
    );
    assert_eq!(remote.run(&["--thread", &away, "status"])["thread"], away);
    let plan = preview(&parent, FEATURE);
    assert_eq!(decide(&parent, &plan, "--confirm")["complete"], true);
    owner.run(&["create-session", "buildbox/replacement", "OAuth"]);
    let keep = park(&owner, "devbox", "buildbox/replacement");
    assert_eq!(decide(&parent, &plan, "--confirm")["complete"], true);
    assert_eq!(remote.run(&["--thread", &keep, "status"])["thread"], keep);
}

#[test]
fn archived_session_prompt_defaults_to_cancel_and_deletion_preserves_every_tmux_pane() {
    let (parent, owner, _remote) = private_chain();
    let tm = Tmux(owner.dir.join("daemon.sock"));
    let keep = create_with_tagged_terminal(&tm, &owner, "buildbox/keep", "keep");
    let board = tm.dashboard(&parent, &[]);
    let owner_board = tm.dashboard(&owner, &[]);
    tm.shows(&board, "s sessions");
    tm.shows(&owner_board, "s sessions");
    let target = create_with_tagged_terminal(&tm, &owner, FEATURE, "OAuth");
    tm.run(&["new-window", "-dt", &target, "/bin/sh"]);
    tm.run(&["split-window", "-dt", &target, "/bin/sh"]);
    let before = panes(&tm, &target);
    assert_eq!(before.lines().count(), 3);
    let kept = panes(&tm, &keep);
    park(&owner, "buildbox", FEATURE);
    park(&owner, "devbox", FEATURE);
    parent.run(&["archive-session", FEATURE]);

    for pane in [&board, &owner_board] {
        tm.keys(pane, &["s", "Tab"]);
        tm.shows_row(pane, "OAuth buildbox 2");
    }
    tm.keys(&board, &["d"]);
    for label in [
        "Delete session OAuth on buildbox?",
        FEATURE,
        "2 threads",
        "Remove the session from the Orbmux catalog",
        "buildbox · 1 thread",
        "devbox · 1 thread",
        "› Cancel",
    ] {
        tm.shows(&board, label);
    }
    tm.keys(&board, &["Enter"]);
    tm.shows(&board, "Archived sessions");
    assert!(
        !tm.run(&["capture-pane", "-p", "-t", &board])
            .contains("Deleted buildbox")
    );
    assert_eq!(panes(&tm, &target), before);
    assert_eq!(
        parent
            .run(&["list"])
            .as_array()
            .unwrap()
            .iter()
            .filter(|r| r["session_id"] == "a-feature")
            .count(),
        2
    );
    tm.keys(&board, &["d", "Right", "Enter"]);
    tm.shows(&board, "No archived sessions");
    tm.shows(
        &board,
        "Deleted buildbox / OAuth. Removed 2 threads and their history.",
    );
    tm.shows(&owner_board, "No archived sessions");
    assert_eq!(panes(&tm, &keep), kept);
    assert_eq!(panes(&tm, &target), before);
    for orb in [&parent, &owner] {
        assert!(
            orb.run(&["list"])
                .as_array()
                .unwrap()
                .iter()
                .all(|r| r["session_id"] != "a-feature")
        );
    }
}

const CONNECTED: u8 = 0;
const CUT_AT_DELIVERY: u8 = 1;
const OFFLINE: u8 = 2;
const DROP_RECEIPT: u8 = 3;
const OFFLINE_AFTER_ACK: u8 = 4;

// Break the actual link while the remote provider keeps running. A second
// fault loses just the reply after the execution orb has committed its receipt.
async fn fault_link(owner: &mut Orb, remote: &Orb) -> Arc<AtomicU8> {
    use axum::{
        Router,
        body::{Body, to_bytes},
        extract::Request,
        http::StatusCode,
        response::{IntoResponse, Response},
    };
    owner.stop();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut config = hosts::config(owner);
    config["children"][0]["address"] = json!(listener.local_addr().unwrap());
    hosts::save(owner, config);
    let backend = format!(
        "http://{}",
        hosts::config(remote)["listen"].as_str().unwrap()
    );
    let mode = Arc::new(AtomicU8::new(CONNECTED));
    let faults = mode.clone();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let app = Router::new().fallback(move |req: Request| {
        let (backend, client, faults) = (backend.clone(), client.clone(), faults.clone());
        async move {
            let step = req.uri().path() == "/sessions/delete/members";
            if step {
                let _ = faults.compare_exchange(
                    CUT_AT_DELIVERY,
                    OFFLINE,
                    Ordering::SeqCst,
                    Ordering::SeqCst,
                );
            }
            if faults.load(Ordering::SeqCst) == OFFLINE {
                return StatusCode::SERVICE_UNAVAILABLE.into_response();
            }
            let (parts, body) = req.into_parts();
            let reply = client
                .request(parts.method, format!("{backend}{}", parts.uri))
                .headers(parts.headers)
                .body(to_bytes(body, 128 * 1024).await.unwrap())
                .send()
                .await
                .unwrap();
            let status = reply.status();
            let bytes = reply.bytes().await.unwrap();
            if step
                && faults
                    .compare_exchange(DROP_RECEIPT, CONNECTED, Ordering::SeqCst, Ordering::SeqCst)
                    .is_ok()
            {
                assert!(status.is_success());
                return StatusCode::BAD_GATEWAY.into_response();
            }
            if step && status.is_success() {
                let _ = faults.compare_exchange(
                    OFFLINE_AFTER_ACK,
                    OFFLINE,
                    Ordering::SeqCst,
                    Ordering::SeqCst,
                );
            }
            Response::builder()
                .status(status)
                .header("content-type", "application/json")
                .body(Body::from(bytes))
                .unwrap()
        }
    });
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    start_private(owner);
    mode
}

fn running_agent(orb: &Orb, id: &str) -> String {
    orb.run(&["--thread", id, "send"]);
    wait_for(|| {
        orb.run(&["--thread", id, "status"])["turns"]
            .as_array()
            .unwrap()
            .iter()
            .any(|turn| {
                turn["reply"]
                    .as_str()
                    .is_some_and(|s| s.contains("Tracing the callback"))
            })
    });
    fs::read_to_string(orb.dir.join("work/processes"))
        .unwrap()
        .trim()
        .to_owned()
}

fn alive(pid: &str) -> bool {
    let out = Command::new("ps")
        .args(["-p", pid, "-o", "stat="])
        .output()
        .unwrap();
    out.status.success() && !out.stdout.trim_ascii_start().starts_with(b"Z")
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn restart_after_partial_deletion_requires_review_and_survives_a_lost_execution_receipt() {
    let (parent, mut owner, remote) = private_chain();
    let link = fault_link(&mut owner, &remote).await;
    let tm = Tmux(owner.dir.join("daemon.sock"));
    let old = create_with_tagged_terminal(&tm, &owner, FEATURE, "OAuth");
    let old_panes = panes(&tm, &old);
    let local = park(&owner, "buildbox", FEATURE);
    let away = park(&owner, "devbox", FEATURE);
    let local_pid = running_agent(&owner, &local);
    let remote_pid = running_agent(&remote, &away);
    parent.run(&["archive-session", FEATURE]);
    let original = preview(&parent, FEATURE);
    link.store(CUT_AT_DELIVERY, Ordering::SeqCst);
    let partial = decide(&parent, &original, "--confirm");
    assert_eq!(partial["acknowledged"], json!(["buildbox"]));
    assert!(partial["error"].as_str().unwrap().contains("devbox"));
    assert_eq!(partial["complete"], false);
    assert_eq!(panes(&tm, &old), old_panes);
    wait_for(|| !alive(&local_pid));
    assert!(alive(&remote_pid));
    rejected(&owner, &["--thread", &local, "status"]);
    assert_eq!(
        owner.run(&["session", FEATURE])["deletion_pending"],
        json!(["devbox"])
    );
    let stale = preview(&parent, FEATURE);

    owner.stop();
    let path = owner.dir.join("state.json");
    let mut legacy: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let binding = json!({
        "pid": tm.run(&["display", "-p", "#{pid}"]).parse::<u32>().unwrap(),
        "handle": old,
        "socket": tm.0,
    });
    legacy["version"] = json!(6);
    legacy["native_sessions"] = json!({FEATURE: binding});
    let journal = legacy["deletions"][FEATURE].as_object_mut().unwrap();
    let complete = journal.remove("complete").unwrap();
    journal.insert("native_done".into(), complete);
    journal.insert("native".into(), binding);
    fs::write(&path, serde_json::to_vec(&legacy).unwrap()).unwrap();
    let viewer = Tmux(parent.dir.join("dashboard.sock"));
    viewer.run(&[
        "-f",
        "/dev/null",
        "new-session",
        "-d",
        "-x",
        "110",
        "-y",
        "26",
        "/bin/sh",
    ]);
    let board = viewer.dashboard(&parent, &[]);
    viewer.shows(&board, "s sessions");
    viewer.keys(&board, &["s", "Tab"]);
    viewer.shows(&board, "devbox threads pending");
    viewer.shows(&board, "buildbox offline");
    viewer.keys(&board, &["d"]);
    viewer.shows(&board, "Execution host buildbox is unavailable");
    link.store(CONNECTED, Ordering::SeqCst);
    start_private(&mut owner);
    rejected(
        &parent,
        &[
            "delete-session",
            FEATURE,
            "--confirm",
            stale["confirmation"].as_str().unwrap(),
        ],
    );
    let duplicate = decide(&parent, &original, "--confirm");
    assert_eq!(duplicate["acknowledged"], partial["acknowledged"]);
    assert_eq!(duplicate["complete"], false);
    assert_eq!(remote.run(&["--thread", &away, "status"])["thread"], away);
    assert!(alive(&remote_pid));

    viewer.keys(&board, &["d"]);
    for label in [
        "buildbox · 1 thread · complete",
        "devbox · 1 thread · pending",
        "› Cancel",
    ] {
        viewer.shows(&board, label);
    }
    viewer.keys(&board, &["Enter"]);
    viewer.shows(&board, "Deletion pending");
    assert!(alive(&remote_pid));
    // Reuse the display name while the old native session and journal still exist.
    tm.run(&["rename-session", "-t", &old, "old-oauth"]);
    let replacement = create_with_tagged_terminal(&tm, &owner, "buildbox/replacement", "OAuth");
    tm.run(&["split-window", "-dt", &replacement, "/bin/sh"]);
    let new_panes = panes(&tm, &replacement);
    let checkout = remote.dir.join("work/independent");
    fs::create_dir(&checkout).unwrap();
    git(&checkout, &["init", "-q"]);
    fs::write(checkout.join("tracked"), "staged").unwrap();
    git(&checkout, &["add", "--", "tracked"]);
    fs::write(checkout.join("tracked"), "local edits").unwrap();
    let row = remote.run(&[
        "park",
        "Preserve me",
        "--session",
        "buildbox/replacement",
        "--name",
        "Other callback",
        "--private-checkout",
        checkout.to_str().unwrap(),
    ]);
    let survivor = format!("devbox/{}", row["thread_id"].as_str().unwrap());

    let retry = preview(&owner, FEATURE);
    assert_eq!(retry["acknowledged"], json!(["buildbox"]));
    assert_eq!(retry["members"]["devbox"], json!([away]));
    link.store(DROP_RECEIPT, Ordering::SeqCst);
    let lost = decide(&owner, &retry, "--confirm");
    assert_eq!(lost["complete"], false);
    assert_eq!(lost["acknowledged"], json!(["buildbox"]));
    wait_for(|| !alive(&remote_pid));
    rejected(&remote, &["--thread", &away, "status"]);
    assert_eq!(panes(&tm, &old), old_panes);
    let receipt_retry = preview(&parent, FEATURE);
    assert_eq!(receipt_retry["members"]["devbox"], json!([away]));
    let done = decide(&parent, &receipt_retry, "--confirm");
    assert_eq!(done["acknowledged"], json!(["buildbox", "devbox"]));
    assert_eq!(done["complete"], true);
    assert_eq!(decide(&parent, &receipt_retry, "--confirm"), done);
    assert_eq!(decide(&parent, &original, "--confirm"), done);

    assert_eq!(panes(&tm, &old), old_panes);
    assert_eq!(panes(&tm, &replacement), new_panes);
    assert_eq!(
        owner.run(&["session", "buildbox/replacement"])["session_name"],
        "OAuth"
    );
    assert_eq!(
        parent.run(&["--thread", &survivor, "status"])["draft"],
        "Preserve me"
    );
    assert_eq!(git(&checkout, &["show", ":tracked"]), "staged");
    assert_eq!(
        fs::read_to_string(checkout.join("tracked")).unwrap(),
        "local edits"
    );
    for orb in [&owner, &remote] {
        let catalog = fs::read_to_string(orb.dir.join("state.json")).unwrap();
        assert!(!catalog.contains("Tracing the callback"));
        assert!(!catalog.contains("Inspect the callback"));
        rejected(orb, &["session", FEATURE]);
        rejected(
            orb,
            &[
                "park",
                "Late delivery",
                "--session",
                FEATURE,
                "--name",
                "Late",
            ],
        );
    }
    for orb in [&owner, &remote, &parent] {
        assert!(
            orb.run(&["list"])
                .as_array()
                .unwrap()
                .iter()
                .all(|r| r["session_id"] != "a-feature")
        );
    }
}

#[test]
fn membership_changes_and_cross_session_confirmations_require_another_preview() {
    let (parent, owner, remote) = private_chain();
    owner.run(&["create-session", FEATURE, "OAuth"]);
    owner.run(&["create-session", "buildbox/other", "OAuth"]);
    let first = park(&owner, "buildbox", FEATURE);
    let old = preview(&parent, FEATURE);
    let token = old["confirmation"].as_str().unwrap();
    rejected(
        &owner,
        &["delete-session", "buildbox/other", "--confirm", token],
    );
    let added = park(&remote, "devbox", FEATURE);
    assert!(
        rejected(&owner, &["delete-session", FEATURE, "--confirm", token])
            .contains("session changed")
    );
    assert_eq!(owner.run(&["--thread", &first, "status"])["thread"], first);
    assert_eq!(remote.run(&["--thread", &added, "status"])["thread"], added);

    let plan = preview(&parent, FEATURE);
    owner.run(&["rename-session", FEATURE, "New label"]);
    let token = plan["confirmation"].as_str().unwrap();
    assert!(
        rejected(&parent, &["delete-session", FEATURE, "--confirm", token])
            .contains("session changed")
    );
    let discarded = preview(&owner, FEATURE);
    let fresh = preview(&owner, FEATURE);
    rejected(
        &owner,
        &[
            "delete-session",
            FEATURE,
            "--confirm",
            discarded["confirmation"].as_str().unwrap(),
        ],
    );
    assert_eq!(fresh["members"]["devbox"], json!([added]));
    assert_eq!(
        decide(&owner, &fresh, "--confirm")["pending_hosts"],
        json!([])
    );
    assert_eq!(
        owner.run(&["session", "buildbox/other"])["session_name"],
        "OAuth"
    );
}

#[test]
fn deleting_the_configured_thread_survives_restart_and_an_old_delivery() {
    let mut orb = common::Orb::new();
    start_private(&mut orb);
    // Version 3 always required the configured thread to exist. Upgrade before
    // deletion and verify the new catalog can reopen without that thread.
    orb.stop();
    let path = orb.dir.join("state.json");
    let mut legacy: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    legacy["version"] = json!(3);
    fs::write(&path, serde_json::to_vec(&legacy).unwrap()).unwrap();
    start_private(&mut orb);
    let upgraded: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(upgraded["version"], 9);
    let default = "devbox/default";
    let old = preview(&orb, default);
    assert_eq!(old["members"]["devbox"], json!([default]));
    assert_eq!(decide(&orb, &old, "--confirm")["complete"], true);
    orb.stop();
    start_private(&mut orb);
    rejected(&orb, &["status"]);
    assert_eq!(orb.run(&["list"]), json!([]));
    assert_eq!(orb.run(&["list-sessions"]), json!([]));
    assert_eq!(decide(&orb, &old, "--confirm")["complete"], true);
    rejected(&orb, &["create-session", default, "Reused address"]);
    let new = park(&orb, "devbox", "devbox/replacement");
    assert_eq!(orb.run(&["--thread", &new, "status"])["thread"], new);
}

#[tokio::test]
async fn execution_cleanup_requires_the_parent_link_and_exact_thread_membership() {
    let (_parent, owner, remote) = private_chain();
    let target = park(&owner, "devbox", FEATURE);
    let other = park(&remote, "devbox", "devbox/another-feature");
    let config = hosts::config(&remote);
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let url = format!(
        "http://{}/sessions/delete/members",
        config["listen"].as_str().unwrap()
    );
    let step = json!({"session":FEATURE, "host":"devbox", "threads":[target]});
    let response = client
        .post(&url)
        .bearer_auth(config["control_token"].as_str().unwrap())
        .json(&step)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::FORBIDDEN);
    let authenticated = || {
        client
            .post(&url)
            .bearer_auth(config["parent"]["token"].as_str().unwrap())
            .header("x-orbmux-host-path", "laptop/buildbox/devbox")
    };
    for ids in [
        json!([]),
        json!([other]),
        json!([target, other]),
        json!([target, target]),
    ] {
        let response = authenticated()
            .json(&json!({"session":FEATURE, "host":"devbox", "threads":ids}))
            .send()
            .await
            .unwrap();
        assert!(!response.status().is_success());
    }
    assert_eq!(
        remote.run(&["--thread", &target, "status"])["thread"],
        target
    );
    assert_eq!(remote.run(&["--thread", &other, "status"])["thread"], other);
}

#[test]
fn duplicate_legacy_tags_have_no_effect_and_a_failed_owner_commit_preserves_members() {
    let mut orb = common::Orb::new();
    start_private(&mut orb);
    let tm = Tmux(orb.dir.join("daemon.sock"));
    let key = "devbox/uuid";
    let original = create_with_tagged_terminal(&tm, &orb, key, "feature");
    let target = park(&orb, "devbox", key);
    let copy = tm.run(&[
        "new-session",
        "-dP",
        "-F",
        "#{session_id}",
        "-s",
        "unrelated",
        "/bin/sh",
    ]);
    tm.run(&["set-option", "-t", &copy, "@orbmux-session", key]);
    let original_panes = panes(&tm, &original);
    let plan = preview(&orb, key);
    let scratch = orb.dir.join("state.json.tmp");
    fs::create_dir(&scratch).unwrap();
    rejected(
        &orb,
        &[
            "delete-session",
            key,
            "--confirm",
            plan["confirmation"].as_str().unwrap(),
        ],
    );
    fs::remove_dir(&scratch).unwrap();
    assert_eq!(orb.run(&["--thread", &target, "status"])["thread"], target);
    assert_eq!(
        tm.run(&["list-sessions", "-F", "#{session_id}"])
            .lines()
            .count(),
        2
    );
    let fresh = preview(&orb, key);
    let keep = panes(&tm, &copy);
    assert_eq!(decide(&orb, &fresh, "--confirm")["complete"], true);
    assert_eq!(panes(&tm, &copy), keep);
    assert_eq!(panes(&tm, &original), original_panes);
}

#[tokio::test]
async fn deleting_an_orb_session_leaves_the_last_tmux_session_running() {
    let mut orb = common::Orb::new();
    start_private(&mut orb);
    let tm = Tmux(orb.dir.join("last.sock"));
    let shell = create_with_tagged_terminal(&tm, &orb, "devbox/last", "last");
    let before = panes(&tm, &shell);
    let plan = preview(&orb, "devbox/last");
    let done = decide(&orb, &plan, "--confirm");
    assert_eq!(done["complete"], true, "{done}");
    assert_eq!(panes(&tm, &shell), before);
    assert_eq!(decide(&orb, &plan, "--confirm"), done);

    let config = hosts::config(&orb);
    let legacy: Value = reqwest::Client::builder().no_proxy().build().unwrap()
        .post(format!("http://{}/sessions/delete", config["listen"].as_str().unwrap()))
        .bearer_auth(config["control_token"].as_str().unwrap())
        .json(&json!({"session": "devbox/last", "action": "confirm", "confirmation": plan["confirmation"]}))
        .send().await.unwrap().error_for_status().unwrap().json().await.unwrap();
    assert_eq!(legacy["native_done"], true);
}

#[test]
fn a_recycled_tmux_handle_on_a_new_server_survives_confirmation() {
    let mut orb = common::Orb::new();
    start_private(&mut orb);
    let tm = Tmux(orb.dir.join("recycled.sock"));
    let key = "devbox/original";
    let handle = create_with_tagged_terminal(&tm, &orb, key, "feature");
    let old = preview(&orb, key);
    tm.run(&["kill-server"]);
    wait_for(|| std::os::unix::net::UnixStream::connect(&tm.0).is_err());
    let replacement = create_with_tagged_terminal(&tm, &orb, "devbox/replacement", "feature");
    assert_eq!(replacement, handle, "tmux reused the original handle");
    tm.run(&["split-window", "-dt", &replacement, "/bin/sh"]);
    let kept = panes(&tm, &replacement);
    assert_eq!(decide(&orb, &old, "--confirm")["complete"], true);
    assert_eq!(panes(&tm, &replacement), kept);
    assert_eq!(
        orb.run(&["session", "devbox/replacement"])["session_name"],
        "feature"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_host_going_offline_after_ack_cannot_resurrect_cached_members() {
    let (parent, mut owner, remote) = private_chain();
    let link = fault_link(&mut owner, &remote).await;
    let target = park(&owner, "devbox", FEATURE);
    let keep = park(&remote, "devbox", "devbox/other");
    let plan = preview(&parent, FEATURE);
    assert_eq!(plan["members"]["devbox"], json!([target]));
    link.store(OFFLINE_AFTER_ACK, Ordering::SeqCst);
    assert_eq!(decide(&parent, &plan, "--confirm")["complete"], true);
    for orb in [&owner, &parent] {
        let panels = orb.run(&["hosts", "--all"]);
        let panel = panels
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["host"] == "devbox")
            .unwrap();
        assert_eq!(panel["online"], false);
        let threads = panel["threads"].as_array().unwrap();
        assert!(threads.iter().all(|t| t["session_id"] != "a-feature"));
        assert!(
            threads
                .iter()
                .any(|t| t["thread_id"] == keep.split_once('/').unwrap().1)
        );
    }
}

#[test]
fn tmux_shutdown_does_not_remove_an_orb_session_or_validate_an_expired_confirmation() {
    let mut orb = common::Orb::new();
    start_private(&mut orb);
    let tm = Tmux(orb.dir.join("closed.sock"));
    let key = "devbox/closed";
    create_with_tagged_terminal(&tm, &orb, key, "closed");
    let plan = preview(&orb, key);
    tm.run(&["kill-server"]);
    wait_for(|| std::os::unix::net::UnixStream::connect(&tm.0).is_err());
    orb.stop();
    start_private(&mut orb);
    rejected(
        &orb,
        &[
            "delete-session",
            key,
            "--confirm",
            plan["confirmation"].as_str().unwrap(),
        ],
    );
    let fresh = preview(&orb, key);
    assert_eq!(decide(&orb, &fresh, "--confirm")["complete"], true);
}
