mod common;
#[path = "common/native.rs"]
#[allow(dead_code)]
mod native;
#[path = "common/tmux.rs"]
#[allow(dead_code)]
mod tmux;

use common::Orb;
use native::Rig;
use std::{fs, os::unix::fs::PermissionsExt, process::Command};

#[test]
fn prefix_alone_focuses_the_current_threads_session_and_selects_its_row() {
    let mut orb = Orb::new();
    orb.start();
    orb.run(&["create-session", "devbox/project", "Project"]);
    for (name, prompt) in [("Alpha", "First task"), ("Beta", "Second task")] {
        orb.run(&[
            "park",
            prompt,
            "--session",
            "devbox/project",
            "--name",
            name,
        ]);
    }

    let rig = Rig::start(&orb);
    rig.server.run(&["set", "-g", "prefix2", "C-g"]);
    rig.install();
    let client = rig.attach("plain");
    client.keys(&["C-g", "a"]);
    client.shows("[2] Beta");
    client.keys(&["2"]);
    client.shows("Second task");
    client.keys(&["C-g"]);
    client.shows("[0] Alpha");
    client.shows("[1] Beta");
    assert!(
        !rig.terminals
            .run(&["capture-pane", "-p", "-t", &client.pane])
            .contains("devbox / default")
    );
    client.keys(&["Enter"]);
    client.shows("Second task");

    client.keys(&["C-b", "Up", "Enter"]);
    client.shows("First task");
    client.keys(&["C-b"]);
    client.shows("[1] Beta");
    client.keys(&["Down", "C-b", ","]);
    client.shows("› Beta");
    client.keys(&["C-u", "Gamma", "Enter"]);
    client.shows("[1] Gamma");
    client.keys(&["Enter"]);
    client.shows("[Project]  Gamma*");
    client.shows("Second task");
    assert_eq!(orb.run(&["status"])["summary"]["thread_name"], "default");
}

#[test]
fn numbers_open_sessions_and_threads_with_the_viewing_sessions_base_index() {
    let mut orb = Orb::new();
    orb.start();
    orb.run(&["create-session", "devbox/a", "Archived project"]);
    orb.run(&["archive-session", "devbox/a"]);
    orb.run(&["create-session", "devbox/b", "Billing"]);
    for (name, prompt) in [("First", "Check totals"), ("Second", "Check invoices")] {
        orb.run(&["park", prompt, "--session", "devbox/b", "--name", name]);
    }

    let rig = Rig::start(&orb);
    rig.server.run(&["set", "-t", "plain:", "base-index", "1"]);
    rig.server.run(&["set", "-g", "prefix2", "C-g"]);
    rig.install();
    let client = rig.attach("plain");
    client.keys(&["C-g", "a"]);
    client.shows("[3] default");
    client.keys(&["3", "i", "4"]);
    client.shows("› 4");
    client.keys(&["C-g", "2"]);
    client.shows("Check invoices");
    client.keys(&["C-g", "3"]);
    client.shows("› 4");
    client.keys(&["Escape"]);
    client.shows("Esc dashboard");
    client.keys(&["C-g", "s"]);
    client.shows("[1] Billing");
    client.keys(&["0", "9", "1"]);
    client.shows("Esc sessions");
    client.shows("[2] Second");
    client.keys(&["2"]);
    client.shows("Check invoices");
    client.keys(&["C-g", "1"]);
    client.shows("Check totals");
    client.keys(&["Escape"]);
    client.shows("Esc sessions");
    client.keys(&["Escape"]);
    client.shows("Active sessions");
    client.keys(&["Tab"]);
    client.shows("[1] Archived project");
    client.keys(&["1"]);
    client.shows("No threads");
    client.keys(&["Escape"]);
    client.shows("Archived sessions");
    client.keys(&["Tab", "2"]);
    client.shows("[1] default");
    client.keys(&["1", "i", "123"]);
    client.shows("› 123");
    client.keys(&["C-g", "s", "1", "2"]);
    client.shows("Check invoices");
    client.keys(&["C-g", "s", "2", "1"]);
    client.shows("› 123");
}

#[test]
fn only_the_switch_shortcut_returns_the_dashboard_to_tmux() {
    let mut orb = Orb::new();
    orb.start();
    let rig = Rig::start(&orb);
    rig.install();
    let client = rig.attach("plain");
    let source = client.where_am_i();
    client.keys(&["C-b", "a"]);
    client.shows("Enter open");

    for key in ["Escape", "q", "C-c"] {
        client.keys(&[key]);
        client.keys(&["Enter"]);
        client.shows("Esc dashboard");
        assert!(client.where_am_i().is_empty(), "{key} returned to tmux");
        client.keys(&["Escape"]);
        client.shows("Enter open");
    }

    client.keys(&["C-b", "a"]);
    client.at(&source);
}

#[test]
fn switching_views_gives_the_terminal_to_orbmux_and_resumes_each_client() {
    let mut orb = Orb::new();
    orb.start();
    let rig = Rig::start(&orb);
    let tm = &rig.server;
    rig.terminals.run(&["set-environment", "-gu", "NO_COLOR"]);
    tm.run(&["set", "-g", "prefix", "C-a"]);
    tm.run(&["set", "-g", "@orbmux-key", "F2"]);
    tm.run(&["set", "-g", "@orbmux-reply-key", "r"]);
    tm.run(&["set", "-gw", "pane-active-border-style", "fg=colour201"]);
    tm.run(&["new-session", "-ds", "other", "/bin/sh"]);
    let a = rig.attach("plain");
    let b = rig.attach("other");
    let editor = a.where_am_i();
    let other = b.where_am_i();
    let panes = || {
        tm.run(&[
            "list-panes",
            "-a",
            "-F",
            "#{session_id} #{window_id} #{pane_id}",
        ])
    };
    let before = panes();
    rig.install();
    a.keys(&["C-a", "F2"]);
    a.shows("Enter open");
    assert_eq!(panes(), before);
    assert!(a.where_am_i().is_empty(), "tmux still owns the terminal");
    b.at(&other);
    a.keys(&["Enter", "r"]);
    a.text("unsent reply");
    a.shows("› unsent reply");
    assert!(
        rig.terminals
            .run(&["capture-pane", "-ep", "-t", &a.pane])
            .contains("38;5;201")
    );
    a.keys(&["C-a", "F2"]);
    a.at(&editor);
    b.keys(&["C-a", "F2"]);
    b.shows("Enter open");
    a.keys(&["C-a", "F2"]);
    a.shows("› unsent reply");
    b.keys(&["C-a", "F2"]);
    b.at(&other);
    a.keys(&["C-a", "F2"]);
    a.at(&editor);
    assert_eq!(panes(), before);
}

#[test]
fn cold_start_survives_tmux_shutdown_and_standalone_clients_reuse_the_daemon() {
    let orb = Orb::new();
    let rig = Rig::start(&orb);
    let client = rig.attach("plain");
    rig.install();
    let start = || orb.command().arg("start").status().unwrap();
    client.keys(&["C-b", "a"]);
    std::thread::scope(|scope| {
        let other = scope.spawn(start);
        assert!(start().success());
        assert!(other.join().unwrap().success());
    });
    let log = || fs::read_to_string(orb.dir.join("orb.log")).unwrap();
    let startup = log();
    let (_, pid) = startup.trim_end().rsplit_once("(pid ").unwrap();
    let pid: i32 = pid.trim_end_matches(')').parse().unwrap();
    struct Daemon(i32);
    impl Drop for Daemon {
        fn drop(&mut self) {
            unsafe {
                libc::kill(self.0, libc::SIGTERM);
            }
        }
    }
    let _daemon = Daemon(pid);
    assert_eq!(unsafe { libc::getsid(pid) }, pid);
    client.shows("Enter open");
    assert_eq!(rig.windows("plain"), 1);
    assert_eq!(
        rig.server.run(&["list-sessions", "-F", "#{session_name}"]),
        "plain"
    );
    let before = orb.run(&["list"]);
    rig.server.run(&["kill-server"]);
    client.keys(&["C-b", "a"]);
    client.shows("original tmux server has closed");
    client.keys(&["Enter"]);
    client.shows("Write a prompt");
    assert_eq!(orb.run(&["list"]), before);

    let config_home = orb.dir.join("config home");
    fs::create_dir(&config_home).unwrap();
    std::os::unix::fs::symlink(&orb.dir, config_home.join("orbmux")).unwrap();
    let standalone = rig.terminals.run(&[
        "new-window",
        "-P",
        "-F",
        "#{pane_id}",
        "env",
        "-u",
        "TMUX",
        "-u",
        "TMUX_PANE",
        "PATH=/nonexistent",
        &format!("XDG_CONFIG_HOME={}", config_home.display()),
        env!("CARGO_BIN_EXE_orbmux"),
    ]);
    rig.terminals.shows(&standalone, "Enter open");
    let plan = orb.run(&["delete-session", "devbox/default"]);
    orb.run(&[
        "delete-session",
        "devbox/default",
        "--confirm",
        plan["confirmation"].as_str().unwrap(),
    ]);
    rig.terminals.shows(&standalone, "n new session");
    rig.terminals.keys(&standalone, &["n"]);
    rig.terminals.shows(&standalone, "Session name");
    rig.terminals.keys(&standalone, &["Standalone", "Enter"]);
    rig.terminals.shows(&standalone, "devbox / Standalone");
    rig.terminals.keys(&standalone, &["n"]);
    rig.terminals.shows(&standalone, "New thread / Standalone");
    rig.terminals.keys(&standalone, &["First draft", "F5"]);
    rig.terminals.shows(&standalone, "First draft");
    let session = native::session_named(&orb, "Standalone");
    assert_eq!(orb.run(&["list"])[0]["session_id"], session["session_id"]);
    rig.terminals.keys(&standalone, &["q"]);
    assert!(
        Command::new(env!("CARGO_BIN_EXE_orbmux"))
            .env("XDG_CONFIG_HOME", config_home)
            .arg("start")
            .status()
            .unwrap()
            .success()
    );
    assert_eq!(log(), startup);
}

#[test]
fn tmux_keeps_native_bindings_and_orbmux_uses_them_in_its_own_sessions() {
    let mut orb = Orb::new();
    orb.start();
    let rig = Rig::start(&orb);
    let tm = &rig.server;
    tm.run(&["set", "-g", "prefix2", "C-g"]);
    for (old, new, args) in [
        ("c", "F6", vec!["new-window"]),
        ("w", "F7", vec!["choose-tree", "-Zw"]),
        ("s", "F3", vec!["choose-tree", "-Zs"]),
    ] {
        tm.run(&["unbind", old]);
        tm.run(&[&["bind", new][..], args.as_slice()].concat());
    }
    let bindings = || ["F3", "F6", "F7"].map(|key| tm.run(&["list-keys", "-T", "prefix", key]));
    let native = bindings();
    rig.install();
    rig.install();
    assert_eq!(bindings(), native);
    let client = rig.attach("plain");
    client.prompt("C-b", ":", "new -s editor");
    client.keys(&["C-b", "F6"]);
    native::until(|| rig.windows("editor"), |n| *n == 2);
    let source = client.where_am_i();
    let layout = || {
        tm.run(&[
            "list-panes",
            "-a",
            "-F",
            "#{session_id} #{window_id} #{pane_id}",
        ])
    };
    let panes = layout();
    client.keys(&["C-g", "a"]);
    client.shows("Enter open");
    client.keys(&["C-g", "F7"]);
    client.shows("New workspace…");
    client.keys(&["End", "Enter"]);
    client.text("Orbit");
    client.keys(&["Enter"]);
    client.shows("Orbit · No sessions");
    client.keys(&["C-g", "F3", "n"]);
    client.shows("Session name");
    client.text("first feature");
    client.keys(&["Enter"]);
    client.shows("devbox / first feature");
    client.keys(&["C-g", "F6"]);
    client.text("Independent draft");
    client.keys(&["F5"]);
    client.shows("Independent draft");
    client.keys(&["Enter"]);
    client.shows("Enter send draft");
    client.keys(&["C-g", "a"]);
    client.at(&source);
    assert_eq!(layout(), panes);
    let sessions = orb.run(&["list-sessions"]);
    assert!(
        sessions
            .as_array()
            .unwrap()
            .iter()
            .all(|s| s["session_name"] != "editor")
    );
    let created = native::session_named(&orb, "first feature");
    assert!(
        orb.run(&["list"])
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["thread_name"] == "Independent draft"
                && r["session_id"] == created["session_id"])
    );
}

#[test]
fn legacy_tmux_hooks_and_tags_cannot_select_or_modify_an_orb_session() {
    let mut orb = Orb::new();
    orb.start();
    orb.run(&["create-session", "devbox/feature", "Catalog feature"]);
    let catalog = orb.run(&["list-sessions"]);
    let rig = Rig::start(&orb);
    let tm = &rig.server;
    tm.run(&["set", "-g", "@orbmux-native-sessions", "on"]);
    tm.run(&[
        "set-hook",
        "-g",
        "session-created[805]",
        "run-shell 'bash #{q:@orbmux-script} register #{q:hook_session}'",
    ]);
    tm.run(&[
        "set-hook",
        "-g",
        "session-renamed[805]",
        "run-shell 'bash #{q:@orbmux-script} sync-session #{q:hook_session}'",
    ]);
    tm.run(&[
        "set-hook",
        "-g",
        "session-renamed[99]",
        "set-option -g @user-renamed yes",
    ]);
    rig.install();
    rig.install();
    for hook in ["session-created", "session-renamed"] {
        assert!(
            !tm.run(&["show-hooks", "-g", hook])
                .contains("@orbmux-script")
        );
    }

    let client = rig.attach("plain");
    let source = client.where_am_i();
    client.keys(&["C-b", "a"]);
    client.select_row(&orb, "default");
    client.keys(&["C-b", "a"]);
    client.at(&source);
    tm.run(&["new-session", "-ds", "another"]);
    tm.run(&["set", "-t", "another:", "@orbmux-session", "devbox/feature"]);
    tm.run(&["rename-session", "-t", "another:", "editor"]);
    tm.run(&["switch-client", "-c", &client.tty, "-t", "editor:"]);
    assert_eq!(tm.run(&["show", "-gv", "@user-renamed"]), "yes");
    assert_eq!(orb.run(&["list-sessions"]), catalog);
    client.keys(&["C-b", "a"]);
    client.shows("Esc dashboard");
    client.keys(&["C-b", "c"]);
    client.shows("New thread / default");
    client.text("Draft after changing tmux sessions");
    client.keys(&["F5"]);
    client.shows("Enter open");
    client.shows("Draft after changing tmux");
    let rows = orb.run(&["list"]);
    let draft = rows
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["thread_name"] == "Draft after changing tmux sessions")
        .unwrap();
    assert_eq!(draft["session_id"], "default");
    let before_close = orb.run(&["list-sessions"]);
    tm.run(&["kill-session", "-t", "editor:"]);
    assert_eq!(orb.run(&["list-sessions"]), before_close);
}

#[test]
fn the_optional_command_shell_uses_the_same_terminal_handoff() {
    let mut orb = Orb::new();
    orb.start();
    let rig = Rig::start(&orb);
    rig.server.run(&["set", "-g", "@orbmux-view", "shell"]);
    rig.server.run(&["set", "-g", "@orbmux-key", "F2"]);
    rig.install();
    let client = rig.attach("plain");
    let source = client.where_am_i();
    client.keys(&["C-b", "F2"]);
    client.shows("Run orbmux for the dashboard");
    assert!(client.where_am_i().is_empty());
    client.keys(&["C-b", "F2"]);
    client.at(&source);
    assert_eq!(rig.windows("plain"), 1);
}

#[test]
fn a_direct_orbmux_client_can_visit_tmux_and_resume_its_reader() {
    let mut orb = Orb::new();
    orb.start();
    let rig = Rig::start(&orb);
    rig.install();
    let socket_dir = orb.dir.join(format!("tmux-{}", unsafe { libc::getuid() }));
    fs::create_dir(&socket_dir).unwrap();
    fs::set_permissions(&socket_dir, fs::Permissions::from_mode(0o700)).unwrap();
    std::os::unix::fs::symlink(&rig.server.0, socket_dir.join("default")).unwrap();
    let p = rig.terminals.run(&[
        "new-window",
        "-P",
        "-F",
        "#{pane_id}",
        "env",
        "-u",
        "TMUX",
        "-u",
        "TMUX_PANE",
        &format!("TMUX_TMPDIR={}", orb.dir.display()),
        env!("CARGO_BIN_EXE_orbmux"),
        "-c",
        orb.config.to_str().unwrap(),
    ]);
    rig.terminals.shows(&p, "Enter open");
    rig.terminals.keys(&p, &["Enter", "i", "hello"]);
    rig.terminals.shows(&p, "› hello");
    rig.terminals.keys(&p, &["C-b", "a"]);
    native::until(
        || rig.server.run(&["list-clients", "-F", "#{session_name}"]),
        |s| s == "plain",
    );
    rig.terminals.keys(&p, &["C-b", "a"]);
    rig.terminals.shows(&p, "› hello");
    assert_eq!(rig.server.run(&["list-clients"]), "");
    assert_eq!(rig.windows("plain"), 1);
    rig.terminals.keys(&p, &["C-c"]);
    native::until(
        || rig.terminals.run(&["list-panes", "-a", "-F", "#{pane_id}"]),
        |panes| !panes.lines().any(|id| id == p),
    );
}
