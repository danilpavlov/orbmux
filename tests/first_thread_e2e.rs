mod common;
#[path = "common/hosts.rs"]
#[allow(dead_code)]
mod hosts;
#[path = "common/native.rs"]
mod native;
#[path = "common/tmux.rs"]
mod tmux;

use common::Orb;
use hosts::{config, link, orb, save};
use native::{Client, Rig, session_named, until};
use serde_json::json;
use std::{fs, process::Command};
use tmux::Tmux;

const FEATURE: &str = "Callback work";
const TITLE: &str = "Callback check";
const NOTE: &str = "unsaved editor note";

// These readers use a separate tmux socket so observing either orb cannot
// change the attached buildbox client's current window or acknowledge an alert.
struct Dashboards<'a> {
    terminal: &'a Tmux,
    panels: [(String, &'static str); 3],
}

impl<'a> Dashboards<'a> {
    fn open(terminal: &'a Tmux, build: &Orb, dev: &Orb) -> Self {
        let session = terminal.dashboard(build, &[]);
        let host_panel = |orb| {
            let pane = terminal.dashboard(orb, &[]);
            terminal.shows(&pane, "Tab host");
            terminal.keys(&pane, &["Tab"]);
            terminal.shows(&pane, "Host devbox");
            pane
        };
        Self {
            terminal,
            panels: [
                (session, "buildbox / Callback work"),
                (host_panel(build), "Host devbox"),
                (host_panel(dev), "Host devbox"),
            ],
        }
    }

    #[track_caller]
    fn shows(&self, status: &str) {
        for (pane, heading) in &self.panels {
            until(
                || self.terminal.run(&["capture-pane", "-p", "-t", pane]),
                |frame| {
                    frame
                        .lines()
                        .skip_while(|line| line.trim() != *heading)
                        .skip(1)
                        .take_while(|line| !line.trim().is_empty())
                        .any(|line| {
                            let row = tmux::table_text(line);
                            row.split_once("] ")
                                .and_then(|(_, cells)| cells.strip_prefix(TITLE))
                                .and_then(|rest| rest.trim_start().split_once(' '))
                                .is_some_and(|(_, fields)| {
                                    fields == status || fields.starts_with(&format!("{status} "))
                                })
                        })
                },
            );
        }
    }
}

fn watch_navigation_and_alerts(tm: &Tmux) {
    for hook in [
        "client-session-changed",
        "session-window-changed",
        "window-pane-changed",
        "alert-activity",
        "alert-bell",
        "alert-silence",
    ] {
        tm.run(&[
            "set-hook",
            "-g",
            hook,
            &format!("set-option -ag @orb07-events '{hook} '"),
        ]);
    }
    tm.run(&["set", "-s", "message-limit", "10000"]);
}

fn messages(tm: &Tmux, client: &Client<'_>) -> Vec<String> {
    tm.run(&["show-messages", "-t", &client.tty])
        .lines()
        .filter(|line| !line.contains(" command: "))
        .map(str::to_owned)
        .collect()
}

fn open_from_editor(client: &Client<'_>, build: &Orb, title: &str) {
    client.keys(&["C-b", "a"]);
    // A toggle resumes the previous Orbmux screen. Escape from a reader
    // before selecting a different thread on the dashboard.
    let frame = client.orbmux_frame();
    if frame.contains("Esc dashboard") {
        client.keys(&["Escape"]);
    }
    client.select_row(build, title);
    client.shows("Esc dashboard");
}

fn reply(client: &Client<'_>, prompt: &str) {
    client.keys(&["i"]);
    client.text(prompt);
    client.shows(&format!("› {prompt}"));
    client.keys(&["Enter"]);
}

#[test]
fn buildbox_editor_follows_one_devbox_thread_from_draft_to_acceptance() {
    let mut build = orb("buildbox", &[]);
    let mut dev = orb("devbox", &["buildbox"]);
    let mut cfg = config(&build);
    cfg["worker"]
        .as_array_mut()
        .unwrap()
        .push(json!("model-only"));
    save(&build, cfg);
    link(&build, &dev);
    let work = dev.dir.join("work");
    assert!(
        Command::new("git")
            .current_dir(&work)
            .args(["init", "-q", "--template=", "-b", "callback"])
            .status()
            .unwrap()
            .success()
    );
    dev.start();
    build.start();
    let rig = Rig::start(&build);
    let tm = &rig.server;
    let client = rig.attach("plain");
    rig.install_thread_tabs();
    client.keys(&["C-b", "a"]);
    client.shows("Enter open");
    client.keys(&["s", "n"]);
    client.shows("Session name");
    client.text(FEATURE);
    client.keys(&["Enter"]);
    client.shows("buildbox / Callback work");
    let session = session_named(&build, FEATURE);
    let feature = format!("buildbox/{}", session["session_id"].as_str().unwrap());
    client.keys(&["Escape"]);
    client.shows("Active sessions");
    client.keys(&["Escape"]);
    client.shows("Enter open");
    client.keys(&["C-b", "a"]);
    client.at(&tm.run(&["display", "-p", "-t", "plain:", "#{pane_id}"]));
    let editor = rig.split_editor(&client.where_am_i(), &build.dir.join("work"));
    client.at(&editor);
    client.text(&format!("i{NOTE}"));
    client.shows(NOTE);

    client.thread_picker(&build, "C-b", "T", &feature);
    client.shows("buildbox (this machine)");
    client.keys(&["Down"]);
    client.shows("› devbox");
    client.keys(&["Enter"]);
    client.shows("F5 draft");
    client.text("Inspect the callback");
    client.keys(&["F5"]);
    client.shows("Enter send draft");
    client.prompt("C-b", ",", TITLE);
    client.shows("Callback check / Callback work");
    client.shows("Parked");
    let tab = client.where_am_i();
    let address = tm.run(&["display", "-p", "-t", &tab, "#{@orbmux-reader}"]);
    let thread_id = address.strip_prefix("devbox/").unwrap();
    let state = |orb: &Orb| orb.run(&["--thread", &address, "status"]);
    let parked = state(&dev);
    assert_eq!(parked["summary"]["session_host"], "buildbox");
    assert_eq!(parked["summary"]["session_id"], session["session_id"]);
    assert_eq!(parked["summary"]["thread_id"], thread_id);
    assert_eq!(parked["summary"], state(&build)["summary"]);
    assert_eq!(
        parked["checkout"],
        json!({"root": work, "branch": "callback"})
    );
    assert_eq!(parked["draft"], "Inspect the callback");
    assert_eq!(parked["turns"], json!([]));
    let boards = Dashboards::open(&rig.terminals, &build, &dev);
    let dashboards_show = |status: &str| {
        boards.shows(status);
        // The first submission already makes the row reviewable. For this
        // scripted turn the operator waits for Codex to finish its revision.
        let owner = until(
            || state(&dev),
            |s| {
                s["status_label"] == status
                    && (status != "Ready for review" || s["active"].is_null())
            },
        );
        for host in [&build, &dev] {
            let rows = host.run(&["list"]);
            let mut named = rows
                .as_array()
                .unwrap()
                .iter()
                .filter(|r| r["thread_name"] == TITLE);
            let row = named.next().expect("missing callback thread");
            for field in [
                "session_host",
                "session_id",
                "execution_host",
                "thread_id",
                "status",
                "result_id",
            ] {
                assert_eq!(
                    row[field], owner["summary"][field],
                    "wrong {field} at {status}"
                );
            }
            assert!(named.next().is_none(), "duplicate thread at {status}");
        }
    };
    dashboards_show("Parked");

    client.keys(&["q"]);
    client.at(&editor);
    open_from_editor(&client, &build, TITLE);
    client.shows("Enter send draft");
    assert!(!work.join("processes").exists());
    assert!(!build.dir.join("work/processes").exists());
    client.keys(&["Enter"]);
    client.shows("Tracing the callback");
    dashboards_show("working...");
    let active = state(&dev)["active"]["id"].clone();
    assert!(active.is_string());
    client.keys(&["i"]);
    client.text("unsent question");
    client.shows("› unsent question");
    client.shows("25% used");
    client.keys(&["Escape"]);
    client.shows("Esc dashboard");
    client.keys(&["C-b", "a"]);
    client.at(&editor);
    assert_eq!(rig.windows("plain"), 1);
    open_from_editor(&client, &build, TITLE);
    client.shows("Tracing the callback");
    assert!(client.where_am_i().is_empty());
    assert_eq!(rig.windows("plain"), 1);
    assert_eq!(state(&dev)["active"]["id"], active);
    assert_eq!(
        fs::read_to_string(work.join("calls")).unwrap(),
        "thread/start\nturn/start\n"
    );
    assert_eq!(
        fs::read_to_string(work.join("processes"))
            .unwrap()
            .lines()
            .count(),
        1
    );

    watch_navigation_and_alerts(tm);
    let background = |gate: &str, expected: &str| {
        client.at(&editor);
        client.shows(NOTE);
        tm.run(&["set", "-g", "@orb07-events", ""]);
        let before = messages(tm, &client);
        fs::write(work.join(format!("step-{gate}")), "").unwrap();
        dashboards_show(expected);
        assert_eq!(client.where_am_i(), editor);
        assert_eq!(
            tm.run(&["show", "-gv", "@orb07-events"]),
            "",
            "tmux event during {expected}"
        );
        assert_eq!(
            messages(tm, &client),
            before,
            "tmux message during {expected}"
        );
        assert_eq!(
            tm.run(&["display", "-p", "-t", &editor, "#{session_alerts}"]),
            ""
        );
    };

    client.keys(&["C-b", "a"]);
    background("inspection", "Turn finished");
    assert!(state(&dev)["result_id"].is_null());

    // Switch away to a thread with independent readings and return to the callback.
    build.run(&["rename-thread", "Local model"]);
    build.run(&["say", "Message snapshots"]);
    open_from_editor(&client, &build, "Local model");
    client.shows("local-model");
    client.shows("effort —");
    client.shows("context —");
    client.keys(&["C-b", "a"]);
    client.at(&editor);
    open_from_editor(&client, &build, TITLE);
    client.shows("16k / 128k");
    client.shows("12.5% used");
    assert_eq!(rig.windows("plain"), 1);
    client.shows("Callback route found");
    reply(&client, "Run the callback check");
    client.shows("Preparing the check");
    client.keys(&["C-b", "a"]);
    background("approval", "* Waiting for you");
    open_from_editor(&client, &build, TITLE);
    client.shows("1 Allow once");
    client.keys(&["1"]);
    client.shows("Started the callback check");
    client.keys(&["C-b", "a"]);
    background("failure", "Failed");
    open_from_editor(&client, &build, TITLE);
    client.shows("Started the callback check");
    client.shows("Callback check failed");
    assert!(
        client
            .orbmux_frame()
            .lines()
            .any(|line| line.trim() == "Failed")
    );
    reply(&client, "Submit the callback report");
    client.shows("Preparing the report");
    client.keys(&["C-b", "a"]);
    background("submission", "Ready for review");
    let ready = state(&dev);
    let result = ready["result_id"].as_str().unwrap();
    let submitted = ready["turns"][2]["submissions"]
        .as_array()
        .unwrap()
        .last()
        .unwrap();
    assert_eq!(submitted["id"], result);
    assert_eq!(submitted["text"], "Revised result");
    assert!(ready["accepted_result_id"].is_null());
    assert_eq!(state(&build)["summary"]["result_id"], result);
    open_from_editor(&client, &build, TITLE);
    client.shows("Revised result");
    client.shows("[Accept]");
    client.keys(&["Enter"]);
    dashboards_show("Done");
    let done = state(&dev);
    assert_eq!(done["accepted_result_id"], result);
    assert_eq!(done["summary"], state(&build)["summary"]);
    assert_eq!(done["turns"].as_array().unwrap().len(), 3);
    client.keys(&["C-b", "a"]);
    client.at(&editor);
    client.shows(NOTE);
}
