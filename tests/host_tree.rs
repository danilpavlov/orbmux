mod common;
#[path = "common/hosts.rs"]
mod hosts;
#[path = "common/tmux.rs"]
mod tmux;

use common::Orb;
use hosts::{chain, config, link, orb, save};
use serde_json::{Value, json};
use std::{
    fs,
    thread::sleep,
    time::{Duration, Instant},
};
use tmux::Tmux;
use uuid::Uuid;

const SESSION: &str = "buildbox/feature";

fn names(host: &Orb) -> Vec<String> {
    host.run(&["hosts"])
        .as_array()
        .unwrap()
        .iter()
        .map(|h| h["host"].as_str().unwrap().to_owned())
        .collect()
}

fn panel(host: &Orb, name: &str) -> Value {
    let panels = host.run(&["hosts", "--all"]);
    panels
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["host"] == name)
        .unwrap_or_else(|| panic!("missing {name}: {panels}"))
        .clone()
}

fn key(row: &Value) -> String {
    format!(
        "{}/{}",
        row["execution_host"].as_str().unwrap(),
        row["thread_id"].as_str().unwrap()
    )
}

fn draft_args<'a>(host: &'a str, text: &'a str) -> Vec<&'a str> {
    vec![
        "park",
        text,
        "--host",
        host,
        "--session",
        SESSION,
        "--name",
        "Callback",
    ]
}

fn rejected(orb: &Orb, args: &[&str]) -> String {
    let out = orb.command().args(args).output().unwrap();
    assert!(!out.status.success(), "unexpected success for {args:?}");
    String::from_utf8(out.stderr).unwrap()
}

fn wait_for(mut read: impl FnMut() -> Value, test: impl Fn(&Value) -> bool) -> Value {
    let until = Instant::now() + Duration::from_secs(6);
    loop {
        let value = read();
        if test(&value) {
            return value;
        }
        assert!(Instant::now() < until, "last observation: {value}");
        sleep(Duration::from_millis(30));
    }
}

fn wait_status(orb: &Orb, thread: &str, status: &str) -> Value {
    wait_for(
        || orb.run(&["--thread", thread, "status"]),
        |s| s["summary"]["status"] == status,
    )
}

#[test]
fn placement_and_operator_decisions_follow_stable_keys_through_two_hops() {
    let (laptop, build, dev) = chain();
    assert_eq!(names(&laptop), ["laptop", "buildbox", "devbox"]);
    assert_eq!(names(&build), ["buildbox", "devbox"]);
    assert_eq!(names(&dev), ["devbox"]);
    assert!(rejected(&dev, &draft_args("buildbox", "Wrong way")).contains("buildbox"));

    build.run(&["create-session", SESSION, "OAuth"]);
    let local = build.run(&draft_args("buildbox", "Stream and review"));
    let remote = build.run(&draft_args("devbox", "Stream and review"));
    assert_eq!(remote["session_host"], "buildbox");
    assert_eq!(remote["session_name"], "OAuth");
    assert_eq!(remote["session_id"], "feature");
    assert_eq!(remote["execution_host"], "devbox");
    assert_eq!(local["thread_name"], remote["thread_name"]);
    let (a, b) = (key(&local), key(&remote));
    let listed = laptop.run(&["list"]);
    let members: Vec<_> = listed
        .as_array()
        .unwrap()
        .iter()
        .filter(|s| s["session_id"] == "feature")
        .collect();
    assert_eq!(members.len(), 2);
    assert!(members.contains(&&remote) && members.contains(&&local));
    assert_eq!(dev.run(&["--thread", &b, "status"])["summary"], remote);
    assert_eq!(
        panel(&laptop, "devbox")["threads"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|s| *s == &remote)
            .count(),
        1
    );
    assert!(
        dev.run(&["--thread", &b, "status"])["turns"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    for (orb, thread) in [(&build, &a), (&dev, &b)] {
        for gate in ["step-stream", "step-review"] {
            fs::write(orb.dir.join("work").join(gate), "").unwrap();
        }
        laptop.run(&["--thread", thread, "send"]);
    }
    let local = wait_status(&build, &a, "waiting_for_you");
    let remote = wait_status(&laptop, &b, "waiting_for_you");
    let req = &remote["summary"]["pending_request"];
    let turn = req["turn_id"].as_str().unwrap();
    assert_eq!(req["id"], "review-check");
    rejected(&laptop, &["--thread", &a, "approve", turn, "review-check"]);
    laptop.run(&["--thread", &b, "approve", turn, "review-check"]);
    rejected(&laptop, &["--thread", &b, "approve", turn, "review-check"]);
    let ready = wait_status(&laptop, &b, "ready_for_review");
    let stale = ready["turns"][0]["submissions"][0]["id"].as_str().unwrap();
    let latest = ready["summary"]["result_id"].as_str().unwrap();
    assert_ne!(stale, latest);
    rejected(&laptop, &["--thread", &b, "accept", stale]);
    rejected(
        &laptop,
        &[
            "--thread",
            &b,
            "accept",
            local["result_id"].as_str().unwrap(),
        ],
    );
    laptop.run(&["--thread", &b, "accept", latest]);
    laptop.run(&["--thread", &b, "accept", latest]);
    assert_eq!(
        dev.run(&["--thread", &b, "status"])["accepted_result_id"],
        latest
    );
    assert_eq!(
        build.run(&["--thread", &a, "status"])["summary"],
        local["summary"]
    );
}

#[test]
fn losing_a_relay_preserves_last_contact_and_reconnects_to_the_same_thread() {
    let (mut laptop, mut build, dev) = chain();
    let row = laptop.run(&draft_args("devbox", "Stream and review"));
    let thread = key(&row);
    laptop.run(&["--thread", &thread, "send"]);
    let find_member = |panel: &Value| {
        panel["threads"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["thread_id"] == row["thread_id"])
            .cloned()
            .unwrap()
    };
    wait_for(
        || panel(&laptop, "devbox"),
        |p| find_member(p)["status"] == "working",
    );
    build.stop();
    let offline = panel(&laptop, "devbox");
    assert_eq!(offline["online"], false);
    assert!(offline["last_contact"].as_u64().is_some());
    assert_eq!(find_member(&offline)["status"], "working");
    assert_eq!(names(&laptop), ["laptop"]);
    let request = Uuid::new_v4().to_string();
    let mut args = draft_args("devbox", "Disconnected draft");
    args.extend(["--request-id", &request]);
    assert!(rejected(&laptop, &args).contains("devbox"));
    assert_eq!(dev.run(&["list"]).as_array().unwrap().len(), 2);
    laptop.stop();
    laptop.start();
    assert_eq!(panel(&laptop, "devbox"), offline);
    fs::write(dev.dir.join("work/step-stream"), "").unwrap();
    fs::write(dev.dir.join("work/step-review"), "").unwrap();
    wait_status(&dev, &thread, "waiting_for_you");
    dev.run(&["--thread", &thread, "rename-thread", "Renamed offline"]);
    build.start();
    let refreshed = panel(&laptop, "devbox");
    assert_eq!(refreshed["online"], true);
    assert_eq!(find_member(&refreshed)["thread_name"], "Renamed offline");
    assert_eq!(find_member(&refreshed)["status"], "waiting_for_you");
    assert_eq!(refreshed["threads"].as_array().unwrap().len(), 2);
    let created = laptop.run(&args);
    assert_eq!(created, laptop.run(&args));
    assert_eq!(dev.run(&["list"]).as_array().unwrap().len(), 3);
    assert_eq!(
        panel(&laptop, "laptop")["threads"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn a_child_rejects_a_second_parent_and_its_ancestors_cannot_be_children() {
    let (_laptop, _build, dev) = chain();
    let mut other = orb("other", &[]);
    link(&other, &dev);
    other.start();
    assert_eq!(names(&other), ["other"]);
    let inaccessible = panel(&other, "devbox");
    assert!(inaccessible["threads"].as_array().unwrap().is_empty());
    assert_eq!(inaccessible["last_contact"], Value::Null);
    assert!(rejected(&other, &draft_args("devbox", "Must stay unsent")).contains("devbox"));
    assert_eq!(dev.run(&["list"]).as_array().unwrap().len(), 1);
    let invalid = orb("branch", &["root", "middle"]);
    for child in ["branch", "middle", "root"] {
        let mut cfg = config(&invalid);
        cfg["children"] = json!([{"host":child, "address":config(&dev)["listen"], "token":"another-test-link-token"}]);
        save(&invalid, cfg);
        assert!(rejected(&invalid, &["hosts"]).contains("cycle"));
    }
}

#[tokio::test]
async fn remote_command_menu_uses_the_execution_host_and_only_changes_the_addressed_thread() {
    let (laptop, _build, dev) = chain();
    let root = config(&laptop);
    let url = format!("http://{}/commands", root["listen"].as_str().unwrap());
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let token = root["control_token"].as_str().unwrap();
    let target = [("thread", "devbox/main"), ("session", "devbox/main")];
    let preview = |thread: &str| {
        let req = client
            .get(format!(
                "http://{}/status",
                root["listen"].as_str().unwrap()
            ))
            .bearer_auth(token)
            .query(&[
                ("thread", thread),
                ("session", "devbox/main"),
                ("command_menu", "true"),
            ]);
        async move {
            let snapshot = req
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .json::<Value>()
                .await
                .unwrap();
            snapshot["command_menu"].clone()
        }
    };
    let cold = preview("devbox/main").await;
    assert!(
        cold["commands"]
            .as_array()
            .is_some_and(|list| list.iter().any(|cmd| cmd["name"] == "pwd"))
    );
    assert_eq!(cold["cache_for_ms"], 0);
    assert!(
        !dev.dir.join("work/processes").exists(),
        "opening the reader should not launch Codex"
    );
    let other = key(&dev.run(&[
        "park",
        "Other draft",
        "--session",
        "devbox/main",
        "--name",
        "Other",
    ]));
    let load = |thread: &str, refresh: bool| {
        let mut req = client
            .get(&url)
            .bearer_auth(token)
            .query(&[("thread", thread), ("session", "devbox/main")]);
        if refresh {
            req = req.header("Cache-Control", "no-cache");
        }
        async move {
            req.send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .json::<Value>()
                .await
                .unwrap()
        }
    };
    let (menu, other_menu) = tokio::join!(load("devbox/main", false), load(&other, false));
    assert_eq!(menu["provider"], "codex");
    assert_eq!(menu["commands"], other_menu["commands"]);
    let discoveries = || {
        fs::read_to_string(dev.dir.join("work/calls"))
            .unwrap()
            .lines()
            .filter(|line| *line == "model/list")
            .count()
    };
    assert_eq!(
        discoveries(),
        1,
        "concurrent readers should share model discovery"
    );
    for (level, valid) in [("unavailable", false), ("low", true)] {
        let response = client
            .post(&url)
            .bearer_auth(token)
            .query(&target)
            .json(&json!({"provider":"codex","name":"effort","arguments":level}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status().is_success(), valid);
    }
    let saved = dev.run(&["status"]);
    assert_eq!(saved["codex_effort"], "low");
    assert_eq!(saved["turns"], json!([]));
    assert!(laptop.run(&["status"])["codex_effort"].is_null());
    assert!(!laptop.dir.join("work/processes").exists());
    let effort = |menu: Value| {
        menu["commands"]
            .as_array()
            .unwrap()
            .iter()
            .find(|cmd| cmd["name"] == "effort")
            .unwrap()["current"]
            .clone()
    };
    assert_eq!(effort(load("devbox/main", false).await), "low");
    assert_eq!(effort(load(&other, false).await), "high");
    let warm = preview(&other).await;
    assert!(warm["cache_for_ms"].as_u64().unwrap() > 0);
    assert!(
        warm["commands"]
            .as_array()
            .unwrap()
            .iter()
            .any(|cmd| cmd["name"] == "fast")
    );
    assert_eq!(effort(warm), "high");
    assert_eq!(effort(preview("devbox/main").await), "low");
    assert_eq!(discoveries(), 1, "thread settings should reuse the catalog");
    assert_eq!(effort(load(&other, true).await), "high");
    assert_eq!(discoveries(), 2, "refresh should reach the execution host");
}

#[tokio::test]
async fn forwarded_controls_require_an_operator_and_both_stable_addresses() {
    let (laptop, _build, dev) = chain();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let cfg = config(&dev);
    let url = format!("http://{}/control", cfg["listen"].as_str().unwrap());
    let rename = json!({"action":"rename_thread", "name":"Wrong target"});
    let parent_token = cfg["parent"]["token"].as_str().unwrap();
    for (token, query) in [
        (parent_token, vec![]),
        (parent_token, vec![("thread", "devbox/main")]),
        (parent_token, vec![("session", "devbox/main")]),
        (
            "unrelated-peer-token",
            vec![("thread", "devbox/main"), ("session", "devbox/main")],
        ),
    ] {
        let response = client
            .post(&url)
            .header("x-orbmux-host-path", "laptop/buildbox/devbox")
            .bearer_auth(token)
            .query(&query)
            .json(&rename)
            .send()
            .await
            .unwrap();
        assert!(
            response.status().is_client_error(),
            "accepted incomplete or unauthorized action: {query:?}"
        );
    }
    let root = config(&laptop);
    let response = client
        .post(format!(
            "http://{}/control",
            root["listen"].as_str().unwrap()
        ))
        .bearer_auth(root["control_token"].as_str().unwrap())
        .query(&[("thread", "devbox/main"), ("session", "buildbox/main")])
        .json(&rename)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::CONFLICT);
    let response = client
        .post(format!(
            "http://{}/threads",
            cfg["listen"].as_str().unwrap()
        ))
        .header("x-orbmux-host-path", "laptop/buildbox/devbox")
        .bearer_auth(parent_token)
        .json(&json!({"session":SESSION,"text":"Misaddressed","name":"Callback"}))
        .send()
        .await
        .unwrap();
    assert!(
        response.status().is_client_error(),
        "a delegated placement must name its execution host"
    );
    assert_eq!(dev.run(&["status"])["summary"]["thread_name"], "main");
}

#[test]
fn an_unresponsive_leaf_does_not_take_its_relay_offline() {
    let (laptop, build, mut dev) = chain();
    let row = build.run(&draft_args("devbox", "Stream and review"));
    let thread = key(&row);
    build.run(&["--thread", &thread, "send"]);
    wait_for(
        || panel(&laptop, "devbox"),
        |p| {
            p["threads"]
                .as_array()
                .unwrap()
                .iter()
                .any(|s| s["thread_id"] == row["thread_id"] && s["status"] == "working")
        },
    );
    dev.stop();
    // An SSH forward can still accept a connection after the far side stops replying.
    let stalled = std::net::TcpListener::bind(config(&dev)["listen"].as_str().unwrap()).unwrap();
    assert_eq!(panel(&laptop, "buildbox")["online"], true);
    let offline = wait_for(|| panel(&laptop, "devbox"), |p| p["online"] == false);
    assert!(
        offline["threads"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["thread_id"] == row["thread_id"] && s["status"] == "working")
    );
    assert_eq!(names(&laptop), ["laptop", "buildbox"]);
    assert_eq!(
        laptop.run(&["--thread", "buildbox/main", "status"])["thread"],
        "buildbox/main"
    );
    assert_eq!(
        panel(&laptop, "devbox")["last_contact"],
        offline["last_contact"]
    );
    drop(stalled);
    dev.start();
    let refreshed = wait_status(&laptop, &thread, "interrupted");
    assert_eq!(refreshed["turns"].as_array().unwrap().len(), 1);
    assert_eq!(refreshed["summary"]["thread_id"], row["thread_id"]);
}

#[test]
fn a_placement_ack_is_cached_before_disconnect_and_concurrent_retries_create_one_thread() {
    let (laptop, mut build, dev) = chain();
    let id = Uuid::new_v4().to_string();
    let mut args = draft_args("devbox", "Follow up");
    args.extend(["--request-id", &id]);
    args.extend(["--provider", "pi", "--model", "remote-model"]);
    let (a, b) = std::thread::scope(|scope| {
        let first = scope.spawn(|| laptop.run(&args));
        (laptop.run(&args), first.join().unwrap())
    });
    assert_eq!(a, b);
    assert_eq!(a["provider"], "Pi");
    build.stop();
    assert!(
        panel(&laptop, "devbox")["threads"]
            .as_array()
            .unwrap()
            .contains(&a)
    );
    assert_eq!(dev.run(&["list"]).as_array().unwrap().len(), 2);
    build.start();
    laptop.run(&["--thread", &key(&a), "rename-thread", "Reopened"]);
    assert_eq!(laptop.run(&args)["thread_id"], a["thread_id"]);
    let mut changed_model = args.clone();
    *changed_model.last_mut().unwrap() = "a-different-model";
    rejected(&laptop, &changed_model);
    assert_eq!(
        dev.run(&["--thread", &key(&a), "status"])["provider_settings"],
        json!({"provider":"pi","model":"remote-model"})
    );
    args[1] = "Another prompt";
    rejected(&laptop, &args);
    assert_eq!(
        dev.run(&["--thread", &key(&a), "status"])["draft"],
        "Follow up"
    );
}

#[test]
fn a_reader_caches_its_last_observed_failure_when_the_link_drops() {
    let (laptop, mut build, dev) = chain();
    let row = laptop.run(&draft_args("devbox", "Follow up"));
    let thread = key(&row);
    assert!(
        panel(&laptop, "devbox")["threads"]
            .as_array()
            .unwrap()
            .contains(&row)
    );
    dev.run(&["--thread", &thread, "send"]);
    wait_status(&dev, &thread, "failed");
    let failed = laptop.run(&["--thread", &thread, "status"])["summary"].clone();
    assert_eq!(failed["status"], "failed");
    build.stop();
    let panel = panel(&laptop, "devbox");
    assert_eq!(panel["online"], false);
    assert!(panel["threads"].as_array().unwrap().contains(&failed));
}

#[test]
fn the_dashboard_keeps_the_picker_open_on_disconnect_and_shows_both_panels() {
    let (_laptop, build, mut dev) = chain();
    let tm = Tmux(build.dir.join("tree.sock"));
    tm.run(&[
        "-f",
        "/dev/null",
        "new-session",
        "-d",
        "-x",
        "115",
        "-y",
        "40",
        "/bin/sh",
    ]);
    let pane = tm.dashboard(&build, &[]);
    tm.shows(&pane, "n new thread");
    tm.keys(&pane, &["n"]);
    tm.run(&["send-keys", "-t", &pane, "-l", "Read remote callback"]);
    tm.keys(&pane, &["F5"]);
    tm.shows(&pane, "Run this thread on");
    tm.keys(&pane, &["Down"]);
    dev.stop();
    tm.keys(&pane, &["Enter"]);
    tm.shows(&pane, "unavailable");
    tm.shows(&pane, "Run this thread on");
    assert_eq!(build.run(&["list"]).as_array().unwrap().len(), 2);
    dev.start();
    tm.keys(&pane, &["Enter"]);
    tm.shows(&pane, "n new thread");
    tm.shows(&pane, "Read remote callback");
    tm.keys(&pane, &["Tab"]);
    tm.shows(&pane, "Host devbox");
    tm.keys(&pane, &["Enter"]);
    tm.shows(&pane, "Enter send draft");
    tm.keys(&pane, &["Escape"]);
    dev.stop();
    tm.shows(&pane, "offline");
    tm.shows(&pane, "last contact");
    tm.shows(&pane, "Parked");
}
