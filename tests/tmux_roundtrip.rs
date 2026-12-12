mod common;
#[path = "common/native.rs"]
mod native;
#[path = "common/tmux.rs"]
#[allow(dead_code)]
mod tmux;

use common::Orb;
use native::{Rig, session_named, until};
use serde_json::{Value, json};
use std::fs;

#[test]
fn remapped_keys_native_chooser_and_two_clients_returning_from_the_same_thread() {
    let mut orb = Orb::new();
    orb.start();
    let rig = Rig::start(&orb);
    let tm = &rig.server;
    tm.run(&["set", "-g", "prefix", "C-a"]);
    tm.run(&["set", "-g", "@orbmux-key", "F2"]);
    tm.run(&["set", "-g", "@orbmux-reply-key", "r"]);
    tm.run(&["unbind", "-T", "prefix", "c"]);
    tm.run(&["bind", "-r", "-T", "prefix", "F6",
        "new-window -c '#{pane_current_path}' -n 'custom shell' ; set-option -w @native-argument 'two words'"]);
    let new_window = tm.run(&["list-keys", "-T", "prefix", "F6"]);
    tm.run(&["bind", "-T", "prefix", "F9", "select-pane", "-R"]);
    tm.run(&[
        "bind",
        "-T",
        "prefix",
        "s",
        "choose-tree",
        "-s",
        "-O",
        "name",
        "-Z",
    ]);
    let chooser = tm.run(&["list-keys", "-T", "prefix", "s"]);
    let first = rig.attach("plain");
    rig.install_thread_tabs();
    rig.install_thread_tabs();
    assert_eq!(tm.run(&["list-keys", "-T", "prefix", "s"]), chooser);
    first.keys(&["C-a", "F6"]);
    until(|| rig.windows("plain"), |n| *n == 2);
    assert_eq!(
        tm.run(&["display", "-p", "-t", "plain:", "#{window_name}"]),
        "custom shell"
    );
    assert_eq!(
        tm.run(&["display", "-p", "-t", "plain:", "#{@native-argument}"]),
        "two words"
    );
    first.prompt("C-a", ":", "new -s alpha");
    let alpha = orb.run(&["create-session", "devbox/alpha", "Catalog Alpha"]);
    let alpha_editor = first.where_am_i();
    let second = rig.attach("plain");
    second.prompt("C-a", ":", "new -s bravo");
    orb.run(&["create-session", "devbox/bravo", "Catalog Bravo"]);
    let bravo_editor = second.where_am_i();

    first.keys(&["C-a", "T"]);
    first.shows("[0] Catalog Alpha");
    first.keys(&["Down", "0"]);
    first.shows("Session Catalog Alpha on devbox");
    first.keys(&["Enter"]);
    first.shows("Ctrl+a F2");
    let reader = first.where_am_i();
    assert_ne!(reader, alpha_editor);
    until(
        || {
            rig.terminals
                .run(&["capture-pane", "-p", "-t", &first.pane])
        },
        |frame| !frame.contains("┌─Orbmux"),
    );
    first.prompt("C-a", ",", "shared tab");
    first.shows("shared tab / Catalog Alpha");
    first.shows("Parked");
    let key = until(
        || {
            orb.run(&["list"])
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["thread_name"] == "shared tab")
                .cloned()
        },
        Option::is_some,
    )
    .unwrap();
    assert_eq!(key["session_id"], alpha["session_id"]);
    let key = format!("devbox/{}", key["thread_id"].as_str().unwrap());
    first.text("ac");
    first.shows("› ac");
    first.keys(&["Enter"]);
    first.shows("Proceed?");
    let turn = orb.run(&["--thread", &key, "status"])["active"]["id"].clone();
    assert!(turn.is_string());
    tm.run(&["switch-client", "-c", &first.tty, "-t", &alpha_editor]);
    first.keys(&["C-a", "s"]);
    first.shows("bravo");
    first.keys(&["q"]);
    first.at(&alpha_editor);
    first.keys(&["C-a", "s"]);
    first.shows("bravo");
    first.keys(&["Down", "Enter"]);
    first.at(&bravo_editor);
    first.keys(&["C-a", "s"]);
    first.shows("alpha");
    first.keys(&["Up", "Enter"]);
    first.at(&alpha_editor);
    assert_eq!(orb.run(&["--thread", &key, "status"])["active"]["id"], turn);
    assert_eq!(
        fs::read_to_string(orb.dir.join("launches"))
            .unwrap()
            .lines()
            .count(),
        1
    );

    first.keys(&["C-a", "F2"]);
    first.shows("Ctrl+a F6");
    first.keys(&["?"]);
    first.shows("r compose a reply");
    first.keys(&["Escape"]);
    first.shows("Enter open");
    assert!(first.where_am_i().is_empty());
    second.keys(&["C-a", "F2"]);
    second.shows("Ctrl+a F2");
    first.select_row(&orb, "shared tab");
    first.shows("Proceed?");
    second.select_row(&orb, "shared tab");
    second.shows("Proceed?");
    assert_eq!(rig.windows("alpha"), 2);
    second.keys(&["C-a", "F2"]);
    second.at(&bravo_editor);
    first.shows("Proceed?");
    first.keys(&["C-a", "F2"]);
    first.at(&alpha_editor);
    assert_eq!(rig.windows("bravo"), 1);
    fs::write(orb.dir.join("finish"), "").unwrap();
    until(
        || orb.run(&["--thread", &key, "status"]),
        |s| s["summary"]["status"] == "failed",
    );
    first.keys(&["C-a", "F2"]);
    first.shows("Provider disconnected");
    first.keys(&["r"]);
    first.text("a cat");
    first.shows("› a cat");
    first.keys(&["Escape"]);
    first.shows("Esc dashboard");
    first.keys(&["C-a", "F2"]);
    first.at(&alpha_editor);
    tm.run(&["set", "-g", "@orbmux-thread-key", "F8"]);
    rig.install();
    assert_eq!(tm.run(&["list-keys", "-T", "prefix", "F6"]), new_window);
    first.keys(&["C-a", "F8"]);
    first.shows("Enter confirm");
    first.keys(&["Escape"]);
    first.at(&alpha_editor);
}

#[test]
fn concurrent_reopen_distinguishes_a_same_named_shell_and_a_closed_return_pane() {
    let mut orb = Orb::new();
    orb.start();
    let rig = Rig::start(&orb);
    let tm = &rig.server;
    let a = rig.attach("plain");
    let b = rig.attach("plain");
    rig.install_thread_tabs();
    tm.run(&["set", "-gw", "remain-on-exit", "on"]);
    a.prompt("C-b", ":", "new -s first");
    let first = orb.run(&["create-session", "devbox/first", "First project"]);
    let source = a.where_am_i();
    b.prompt("C-b", ":", "new -s second");
    orb.run(&["create-session", "devbox/second", "Second project"]);
    let other = b.where_am_i();
    let title = "O'Brien #{pane_id};";
    let shell = tm.run(&[
        "new-window",
        "-dP",
        "-F",
        "#{pane_id}",
        "-t",
        "first:",
        "-n",
        "O'Brien ##{pane_id}\\;",
        "/bin/sh",
    ]);
    let row = orb.run(&[
        "park",
        "Only in the thread reader",
        "--name",
        title,
        "--session",
        &format!("devbox/{}", first["session_id"].as_str().unwrap()),
    ]);
    let address = format!("devbox/{}", row["thread_id"].as_str().unwrap());
    a.keys(&["C-b", "a"]);
    b.keys(&["C-b", "a"]);
    b.shows("devbox / Second project");
    b.shows("No threads");
    a.highlight_row(&orb, title);
    b.highlight_row(&orb, title);
    std::thread::scope(|scope| {
        scope.spawn(|| a.keys(&["Enter"]));
        scope.spawn(|| b.keys(&["Enter"]));
    });
    a.shows("Enter send draft");
    b.shows("Enter send draft");
    assert!(a.where_am_i().is_empty());
    assert!(b.where_am_i().is_empty());
    assert_eq!(
        orb.run(&["--thread", &address, "status"])["draft"],
        "Only in the thread reader"
    );
    assert_eq!(
        tm.run(&["display", "-p", "-t", &shell, "#{window_name}"]),
        title
    );
    assert_eq!(rig.windows("first"), 2);
    b.keys(&["C-b", "a"]);
    b.at(&other);
    a.keys(&["C-b", "a"]);
    a.at(&source);
    a.keys(&["C-b", "a"]);
    a.shows("Enter send draft");
    tm.run(&["kill-pane", "-t", &source]);
    a.keys(&["C-b", "a"]);
    a.at(&shell);
    a.keys(&["C-b", "a"]);
    a.shows("Enter send draft");
    a.keys(&["q"]);
    a.keys(&["?"]);
    a.shows("Keyboard shortcuts");
    a.keys(&["C-b", "a"]);
    a.at(&shell);
    b.at(&other);
}

#[test]
fn selected_host_disconnects_before_confirmation_then_reconnects_without_a_duplicate() {
    let mut parent = Orb::new();
    let mut child = Orb::new();
    let mut root: Value = serde_json::from_slice(&fs::read(&parent.config).unwrap()).unwrap();
    let mut remote: Value = serde_json::from_slice(&fs::read(&child.config).unwrap()).unwrap();
    remote["thread"] = json!("worker/main");
    remote["parent"] = json!({"path":["devbox"], "token":"native-fixture-link-token"});
    root["children"] =
        json!([{"host":"worker", "address":remote["listen"], "token":"native-fixture-link-token"}]);
    fs::write(&parent.config, root.to_string()).unwrap();
    fs::write(&child.config, remote.to_string()).unwrap();
    child.start();
    parent.start();
    let rig = Rig::start(&parent);
    let client = rig.attach("plain");
    rig.install_thread_tabs();
    client.prompt("C-b", ":", "new -s remote-feature");
    let session = parent.run(&["create-session", "devbox/remote", "Remote work"]);
    let origin = client.where_am_i();
    let before = child.run(&["list"]);
    client.thread_picker(&parent, "C-b", "T", "devbox/remote");
    client.shows("worker");
    client.keys(&["Down"]);
    client.shows("› worker");
    child.stop();
    client.keys(&["Enter"]);
    client.shows("worker unavailable");
    assert_eq!(rig.windows("remote-feature"), 1);
    client.at(&origin);
    assert!(
        parent
            .run(&["list"])
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["session_id"] != session["session_id"])
    );
    child.start();
    assert_eq!(child.run(&["list"]), before);
    client.keys(&["Enter", "Enter"]);
    client.shows("F5 draft");
    assert_eq!(rig.windows("remote-feature"), 2);
    client.text("remote idea");
    client.keys(&["F2", "Down", "Down", "Enter"]);
    client.shows("F2 provider · Pi");
    client.shows("remote idea");
    client.keys(&["F5"]);
    client.shows("Enter send draft");
    let rows = child.run(&["list"]);
    assert_eq!(
        rows.as_array().unwrap().len(),
        before.as_array().unwrap().len() + 1
    );
    let row = rows
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["session_id"] == session["session_id"])
        .unwrap();
    let key = format!("worker/{}", row["thread_id"].as_str().unwrap());
    let state = child.run(&["--thread", &key, "status"]);
    assert_eq!(state["draft"], "remote idea");
    assert_eq!(state["provider_settings"], json!({"provider":"pi"}));
    assert_eq!(
        state["context"]["directory"],
        child.dir.join("work").to_str().unwrap()
    );
    assert_eq!(state["turns"], json!([]));
    assert!(!parent.dir.join("launches").exists());
    assert!(!child.dir.join("launches").exists());
}

#[test]
fn thread_tab_uses_the_chosen_orb_session_across_tmux_renames_and_handoffs() {
    let mut orb = Orb::new();
    orb.start();
    let rig = Rig::start(&orb);
    let client = rig.attach("plain");
    rig.install_thread_tabs();
    client.prompt("C-b", ":", "new");
    let session = orb.run(&["create-session", "devbox/feature", "First draft"]);
    client.prompt("C-b", "$", "feature one");
    until(
        || {
            rig.server.run(&[
                "display",
                "-p",
                "-t",
                &client.where_am_i(),
                "#{session_name}",
            ])
        },
        |s| s == "feature one",
    );
    assert_eq!(
        orb.run(&["session", "devbox/feature"])["session_name"],
        "First draft"
    );
    orb.run(&["rename-session", "devbox/feature", "Catalog feature"]);
    assert_eq!(
        session_named(&orb, "Catalog feature")["session_id"],
        session["session_id"]
    );
    let project = orb.dir.join("a user's workspace");
    fs::create_dir(&project).unwrap();
    let editor = rig.split_editor("=feature one:", &project);
    client.at(&editor);
    client.text("iunsaved editor buffer");
    client.shows("unsaved editor buffer");
    let original_threads = orb.run(&["list"]).as_array().unwrap().len();
    client.thread_picker(&orb, "C-b", "T", "devbox/feature");
    client.shows("devbox (this machine)");
    assert_eq!(rig.windows("=feature one"), 1);
    assert_eq!(
        orb.run(&["list"]).as_array().unwrap().len(),
        original_threads
    );
    client.keys(&["Escape"]);
    client.shows("unsaved editor buffer");
    client.at(&editor);
    assert_eq!(rig.windows("=feature one"), 1);

    client.thread_picker(&orb, "C-b", "T", "devbox/feature");
    client.shows("Enter confirm");
    client.keys(&["Enter"]);
    client.shows("F5");
    let tab = client.where_am_i();
    assert_ne!(tab, editor);
    assert_eq!(rig.windows("=feature one"), 2);
    client.text("a cat checks the callback");
    client.shows("a cat checks the callback");
    client.keys(&["F5"]);
    client.shows("Enter send draft");
    client.prompt("C-b", ",", "Callback retries");
    client.shows("Callback retries / Catalog feature");
    client.shows("Parked");
    rig.server
        .run(&["rename-window", "-t", &tab, "a user's callback"]);
    client.shows("a user's callback");
    let rows = until(
        || orb.run(&["list"]),
        |rows| {
            rows.as_array()
                .unwrap()
                .iter()
                .any(|r| r["thread_name"] == "a user's callback")
        },
    );
    assert_eq!(rows.as_array().unwrap().len(), original_threads + 1);
    let row = rows
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["thread_name"] == "a user's callback")
        .unwrap();
    let key = format!("devbox/{}", row["thread_id"].as_str().unwrap());
    let state = orb.run(&["--thread", &key, "status"]);
    assert_eq!(row["session_id"], session["session_id"]);
    assert_eq!(state["draft"], "a cat checks the callback");
    assert_eq!(state["context"]["directory"], project.to_str().unwrap());
    assert_eq!(state["turns"], json!([]));

    for recreate in [false, true] {
        if recreate {
            rig.server.run(&["kill-window", "-t", &tab]);
        }
        rig.server
            .run(&["switch-client", "-c", &client.tty, "-t", &editor]);
        client.keys(&["C-b", "a"]);
        client.shows("Enter open");
        client.select_row(&orb, "a user's callback");
        client.shows("Enter send draft");
        assert!(client.where_am_i().is_empty());
        assert_eq!(rig.windows("=feature one"), if recreate { 1 } else { 2 });
        client.keys(&["C-b", "a"]);
        client.at(&editor);
        client.shows("unsaved editor buffer");
        client.keys(&["C-b", "a"]);
        client.shows("Enter send draft");
        client.keys(&["Escape"]);
        client.shows("Enter open");
        client.keys(&["C-b", "a"]);
        client.at(&editor);
    }
    client.prompt("C-b", ":", "new-window");
    until(|| rig.windows("=feature one"), |n| *n == 2);
    client.prompt("C-b", ",", "regular shell");
    until(
        || {
            rig.server
                .run(&["list-windows", "-t", "=feature one", "-F", "#{window_name}"])
        },
        |s| s.contains("regular shell"),
    );
    assert_eq!(
        orb.run(&["--thread", &key, "status"])["summary"]["thread_name"],
        "a user's callback"
    );

    rig.server
        .run(&["switch-client", "-c", &client.tty, "-t", &editor]);
    client.keys(&["C-b", "a"]);
    client.shows("Enter open");
    client.keys(&["n"]);
    client.shows("Enter send");
    client.keys(&["Escape"]);
    client.shows("Enter open");
    client.keys(&["C-b", "c"]);
    client.text("A second independent thread");
    client.keys(&["F5"]);
    client.shows("A second independent thread");
    assert_eq!(rig.windows("=feature one"), 2);
    client.keys(&["C-b", "a"]);
    client.at(&editor);
}

#[test]
fn archiving_from_a_thread_tab_closes_the_reader_and_preserves_its_draft() {
    let mut orb = Orb::new();
    orb.start();
    let rig = Rig::start(&orb);
    rig.install_thread_tabs();
    let client = rig.attach("plain");
    let editor = client.where_am_i();
    client.thread_picker(&orb, "C-b", "T", "devbox/default");
    client.shows("Enter confirm");
    client.keys(&["Enter"]);
    client.shows("F5");
    client.text("Archive this draft");
    client.keys(&["F5"]);
    client.shows("Enter send draft");
    client.keys(&["F6"]);
    client.at(&editor);
    let rows = orb.run(&["list"]);
    let row = rows
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["archived"] == true)
        .unwrap();
    let key = format!("devbox/{}", row["thread_id"].as_str().unwrap());
    orb.run(&["--thread", &key, "restore-thread"]);
    let state = orb.run(&["--thread", &key, "status"]);
    assert_eq!(state["summary"]["archived"], false);
    assert_eq!(state["draft"], "Archive this draft");
}
