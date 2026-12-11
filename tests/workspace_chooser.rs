mod common;
#[path = "common/hosts.rs"]
#[allow(dead_code)]
mod hosts;
#[path = "common/native.rs"]
#[allow(dead_code)]
mod native;
#[path = "common/tmux.rs"]
#[allow(dead_code)]
mod tmux;

use common::Orb;
use native::{Client, Rig, session_named, until};

fn open(client: &Client<'_>, prefix: &str, key: &str) {
    client.keys(&[prefix, key]);
    client.shows("New workspace…");
}

fn create_workspace(client: &Client<'_>, name: &str) {
    client.keys(&["End", "Enter"]);
    client.shows("Workspace name");
    client.text(name);
    client.keys(&["Enter"]);
    client.shows(&format!("{name} · No sessions"));
}

fn create_session(client: &Client<'_>, host: &str, name: &str) {
    client.keys(&["C-b", "s"]);
    client.shows("Active sessions");
    client.keys(&["n"]);
    client.shows("Session name");
    client.text(name);
    client.keys(&["Enter"]);
    client.shows(&format!("{host} / {name}"));
}

#[test]
fn two_clients_organize_orb_sessions_independently_while_a_remote_thread_runs() {
    let mut build = hosts::orb("buildbox", &[]);
    let mut dev = hosts::orb("devbox", &["buildbox"]);
    hosts::link(&build, &dev);
    dev.start();
    build.start();
    let rig = Rig::start(&build);
    rig.install();
    let first = rig.attach("plain");
    let second = rig.attach("plain");
    let editor = first.where_am_i();
    for client in [&first, &second] {
        client.keys(&["C-b", "a"]);
        client.shows("Enter open");
        open(client, "C-b", "w");
        client.shows("All sessions (current)");
    }
    create_workspace(&first, "Atlas");
    create_workspace(&second, "Billing");
    std::thread::scope(|scope| {
        scope.spawn(|| create_session(&first, "buildbox", "OAuth"));
        scope.spawn(|| create_session(&second, "buildbox", "Invoices"));
    });
    let oauth = session_named(&build, "OAuth");
    let feature = format!("buildbox/{}", oauth["session_id"].as_str().unwrap());
    let row = build.run(&[
        "park",
        "Interactions",
        "--session",
        &feature,
        "--host",
        "devbox",
        "--name",
        "Callback",
    ]);
    let address = format!("devbox/{}", row["thread_id"].as_str().unwrap());
    build.run(&["--thread", &address, "send"]);
    let active = until(
        || dev.run(&["--thread", &address, "status"]),
        |s| s["summary"]["pending_request"].is_object(),
    );
    build.run(&["rename-session", &feature, "Authentication"]);
    first.shows("buildbox / Authentication");

    create_session(&first, "buildbox", "Sync");
    open(&first, "C-b", "w");
    first.shows("Atlas (current)");
    first.shows("Authentication");
    first.shows("Sync");
    first.shows("[3] Billing");
    first.keys(&["3"]);
    first.shows("buildbox / Invoices");
    first.keys(&["C-b", "s"]);
    first.shows("[0] Invoices");
    first.keys(&["0"]);
    first.shows("buildbox / Invoices");
    open(&second, "C-b", "w");
    second.shows("Billing (current)");
    second.keys(&["Up", "Enter"]);
    second.shows("Callback");
    for client in [&first, &second] {
        client.keys(&["C-b", "a"]);
        client.at(&editor);
    }
    assert_eq!(
        rig.server.run(&["list-sessions", "-F", "#{session_name}"]),
        "plain"
    );
    assert_eq!(rig.windows("plain"), 1);
    let status = dev.run(&["--thread", &address, "status"]);
    assert_eq!(status["active"]["id"], active["active"]["id"]);
    assert_eq!(status["summary"]["session_id"], oauth["session_id"]);
    assert_eq!(
        status["summary"]["pending_request"],
        active["summary"]["pending_request"]
    );
}

#[test]
fn remapped_workspace_key_groups_an_existing_orb_session_across_restarts() {
    let mut orb = Orb::new();
    orb.start();
    orb.run(&["create-session", "devbox/a-legacy", "Old tmux"]);
    orb.run(&["archive-session", "devbox/a-legacy"]);
    let rig = Rig::start(&orb);
    let tm = &rig.server;
    tm.run(&["set", "-g", "prefix", "C-a"]);
    tm.run(&["bind", "F7", "set-option", "-w", "@outside", "yes"]);
    let original = tm.run(&["list-keys", "-T", "prefix", "F7"]);
    tm.run(&["set", "-g", "@orbmux-workspace-key", "F7"]);
    let client = rig.attach("plain");
    let peer = rig.attach("plain");
    rig.install();
    rig.install();
    client.keys(&["C-a", "F7"]);
    until(
        || tm.run(&["show-options", "-wqv", "-t", "plain:", "@outside"]),
        |s| s == "yes",
    );
    client.keys(&["C-a", "a"]);
    client.shows("Enter open");
    open(&client, "C-a", "F7");
    client.keys(&["Down"]);
    client.shows("Sessions: default");
    client.keys(&["End", "Enter"]);
    client.shows("Workspace name");
    client.text("abandoned");
    client.keys(&["Escape"]);
    client.shows("Enter switch");
    client.keys(&["q"]);
    client.shows("Enter open");
    open(&client, "C-a", "F7");
    create_workspace(&client, "Existing work");
    open(&client, "C-a", "F7");
    client.keys(&["Home", "Enter"]);
    client.shows("Enter open");
    open(&client, "C-a", "F7");
    client.keys(&["Down", "Down"]);
    client.shows("m add current session");
    client.keys(&["m"]);
    client.shows("devbox / default");

    peer.prompt("C-a", ":", "new -s peer-feature");
    orb.stop();
    orb.start();
    orb.run(&["rename-session", "devbox/default", "Team work"]);
    client.shows("devbox / Team work");
    open(&client, "C-a", "F7");
    client.shows("Existing work (current)");
    client.shows("Sessions: Team work");
    assert_eq!(orb.run(&["list-sessions"]).as_array().unwrap().len(), 1);
    tm.run(&["set", "-gu", "@orbmux-workspace-key"]);
    rig.install();
    assert_eq!(tm.run(&["list-keys", "-T", "prefix", "F7"]), original);
}

#[test]
fn reusing_a_session_name_does_not_inherit_the_deleted_sessions_workspace() {
    let mut orb = Orb::new();
    orb.start();
    let rig = Rig::start(&orb);
    let client = rig.attach("plain");
    rig.install();
    client.keys(&["C-b", "a"]);
    client.shows("Enter open");
    open(&client, "C-b", "w");
    create_workspace(&client, "Project");
    create_session(&client, "devbox", "Temporary");
    let old = session_named(&orb, "Temporary");
    let key = format!("devbox/{}", old["session_id"].as_str().unwrap());
    let plan = orb.run(&["delete-session", &key]);
    orb.run(&[
        "delete-session",
        &key,
        "--confirm",
        plan["confirmation"].as_str().unwrap(),
    ]);
    orb.run(&["create-session", "devbox/replacement", "Temporary"]);
    client.shows("Project · No sessions");
    open(&client, "C-b", "w");
    client.shows("No sessions");
    client.keys(&["Up", "Enter"]);
    client.shows("devbox / Temporary");
}
