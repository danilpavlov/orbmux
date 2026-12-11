mod common;
#[allow(dead_code)]
#[path = "common/hosts.rs"]
mod hosts;

use axum::{
    Router,
    body::{Body, to_bytes},
    extract::Request,
    response::{IntoResponse, Response},
};
use common::Orb;
use hosts::{config, link, orb, save};
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use std::{
    fs,
    sync::{Arc, Mutex},
    thread::sleep,
    time::{Duration, Instant},
};
use tokio::{net::TcpListener, sync::watch};

const FEATURE: &str = "buildbox/feature";

fn configured(name: &str, ancestors: &[&str], provider: &str) -> Orb {
    let host = orb(name, ancestors);
    let mut cfg = config(&host);
    cfg["provider"] = json!(provider);
    cfg["worker"] = json!([
        "python3",
        "-B",
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/teammate_provider.py"
        ),
        host.dir,
        provider
    ]);
    save(&host, cfg);
    host
}

fn park(owner: &Orb, host: &str, session: &str, prompt: &str) -> String {
    let row = owner.run(&[
        "park",
        prompt,
        "--host",
        host,
        "--session",
        session,
        "--name",
        prompt,
    ]);
    format!("{host}/{}", row["thread_id"].as_str().unwrap())
}

fn wait_for(read: impl Fn() -> Value, matches: impl Fn(&Value) -> bool) -> Value {
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        let value = read();
        if matches(&value) {
            return value;
        }
        assert!(Instant::now() < until, "last observation: {value}");
        sleep(Duration::from_millis(30));
    }
}

fn state(host: &Orb, key: &str) -> Value {
    host.run(&["--thread", key, "status"])
}

fn wait_state(host: &Orb, key: &str, predicate: impl Fn(&Value) -> bool) -> Value {
    wait_for(|| state(host, key), predicate)
}

fn pending(host: &Orb, key: &str) -> Value {
    wait_state(host, key, |s| {
        s["summary"]["pending_request"]["id"] == "human-only"
    })
}

fn events(host: &Orb, provider_thread: &str, event: &str) -> Value {
    let log = fs::read_to_string(host.dir.join("provider.jsonl")).unwrap_or_default();
    Value::Array(
        log.lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter(|row| row["thread"] == provider_thread && row["event"] == event)
            .map(|row| row["data"].clone())
            .collect(),
    )
}

fn count_matching(events: &Value, needles: &[&str]) -> usize {
    events
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| {
            let text = row.to_string();
            needles.iter().all(|needle| text.contains(needle))
        })
        .count()
}

fn observed(host: &Orb, thread: &str, event: &str, needles: &[&str]) {
    wait_for(
        || events(host, thread, event),
        |rows| count_matching(rows, needles) == 1,
    );
}

async fn pair(owner: &Orb, a: &str, b: &str, paired: bool) -> StatusCode {
    let cfg = config(owner);
    Client::new()
        .post(format!("http://{}/pairs", cfg["listen"].as_str().unwrap()))
        .bearer_auth(cfg["control_token"].as_str().unwrap())
        .json(&json!({"first":a, "second":b, "paired":paired}))
        .send()
        .await
        .unwrap()
        .status()
}

fn advance(dev: &Orb, task: &str, stage: &str) {
    fs::write(dev.dir.join(format!("{task}-{stage}")), "").unwrap();
}

#[tokio::test]
async fn feature_status_reaches_live_and_joining_providers_once_without_spending_a_turn() {
    let mut build = configured("buildbox", &[], "codex");
    let mut dev = configured("devbox", &["buildbox"], "command");
    link(&build, &dev);
    dev.start();
    build.start();

    build.run(&["create-session", FEATURE, "OAuth"]);
    dev.run(&["create-session", "devbox/feature", "OAuth"]);
    let reader = park(&build, "buildbox", FEATURE, "Review work");
    let sender = park(&build, "devbox", FEATURE, "callback");
    // Identical feature IDs and names under different owning hosts are unrelated.
    let unrelated = park(&dev, "devbox", "devbox/feature", "private");
    build.run(&[
        "--thread",
        &reader,
        "autopilot",
        "Review the callback",
        "--every",
        "86400",
        "--turns",
        "4",
    ]);
    let original = pending(&build, &reader);
    let provider = original["provider_thread_id"].as_str().unwrap();
    let budget = original["pilot"]["turns_left"].as_u64().unwrap();
    assert_eq!(budget, 3);
    assert_eq!(original["peers"], json!([]));
    dev.run(&["--thread", &sender, "send"]);
    let sending = wait_state(&dev, &sender, |s| {
        s["summary"]["activity"] == "callback editing"
    });
    let task = sending["active"]["id"].as_str().unwrap();

    observed(
        &build,
        provider,
        "status",
        &[&sender, task, "callback editing"],
    );
    let reader_state = state(&build, &reader);
    let report = &reader_state["teammate_status"][&sender];
    assert_eq!(report["sender"], sender);
    assert_eq!(report["task_id"], task);
    assert_eq!(report["state"], "TASK_STATE_WORKING");
    assert!(report["reported_at"].as_u64().is_some());
    assert_eq!(report["reported_at"], sending["summary"]["activity_at"]);

    let joined = park(&build, "buildbox", FEATURE, "Join review");
    build.run(&["--thread", &joined, "send"]);
    let joining = pending(&build, &joined);
    let join_provider = joining["provider_thread_id"].as_str().unwrap();
    observed(
        &build,
        join_provider,
        "start",
        &[&reader, &sender, task, "callback editing"],
    );
    // Owner-routed placement on the other host includes both the remote
    // reader's report and the command worker already on the chosen host.
    let remote_join = park(&build, "devbox", FEATURE, "another command worker");
    dev.run(&["--thread", &remote_join, "send"]);
    observed(
        &dev,
        &remote_join,
        "start",
        &[&reader, &sender, task, "callback editing"],
    );

    // The command adapter can receive a new neighbor during its existing task as well.
    observed(
        &dev,
        &sender,
        "status",
        &[&joined, "TASK_STATE_INPUT_REQUIRED"],
    );

    assert!(pair(&build, &sender, &reader, true).await.is_success());
    advance(&dev, "callback", "testing");
    observed(&build, provider, "status", &[task, "callback testing"]);
    assert!(pair(&build, &sender, &reader, false).await.is_success());
    advance(&dev, "callback", "finished");
    observed(&build, provider, "status", &[task, "TASK_STATE_COMPLETED"]);
    wait_state(&dev, &sender, |s| s["active"].is_null());

    dev.run(&["--thread", &sender, "say", "replacement"]);
    let new_task = wait_state(&dev, &sender, |s| {
        s["summary"]["activity"] == "replacement editing"
    });
    let new_id = new_task["active"]["id"].as_str().unwrap();
    assert_ne!(task, new_id);
    observed(&build, provider, "status", &[new_id, "replacement editing"]);
    let final_state = state(&build, &reader);
    assert_eq!(final_state["active"], original["active"]);
    assert_eq!(final_state["turns"].as_array().unwrap().len(), 1);
    assert_eq!(final_state["pilot"]["turns_left"], budget);
    assert_eq!(
        final_state["summary"]["pending_request"],
        original["summary"]["pending_request"]
    );
    assert_eq!(final_state["teammate_status"][&sender]["task_id"], new_id);
    let live = events(&build, provider, "status");
    for activity in [
        "callback editing",
        "callback testing",
        "TASK_STATE_COMPLETED",
    ] {
        assert_eq!(count_matching(&live, &[task, activity]), 1, "{live}");
    }
    let isolated = state(&dev, &unrelated);
    assert!(
        isolated["teammate_status"]
            .as_object()
            .is_none_or(|reports| reports.is_empty())
    );
    assert_eq!(isolated["turns"], json!([]));
    build.run(&[
        "--thread",
        &reader,
        "approve",
        original["active"]["id"].as_str().unwrap(),
        "human-only",
    ]);
    wait_state(&build, &reader, |s| s["active"].is_null());
}

/// Interrupt the enrolled host link while both orbs and all their providers keep running.
struct LinkProxy {
    offline: watch::Sender<bool>,
    methods: Arc<Mutex<Vec<Value>>>,
    frozen_panels: Arc<Mutex<Option<Value>>>,
    server: tokio::task::JoinHandle<()>,
}

impl LinkProxy {
    async fn install(build: &Orb, dev: &Orb) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut cfg = config(build);
        cfg["children"][0]["address"] = json!(listener.local_addr().unwrap());
        save(build, cfg);
        let backend = format!("http://{}", config(dev)["listen"].as_str().unwrap());
        let (offline, _) = watch::channel(false);
        let link = offline.clone();
        let methods = Arc::new(Mutex::new(Vec::new()));
        let log = methods.clone();
        let frozen_panels = Arc::new(Mutex::new(None::<Value>));
        let discovery = frozen_panels.clone();
        let http = Client::builder().no_proxy().build().unwrap();
        let app = Router::new().fallback(move |req: Request| {
            let (http, backend, log, mut offline) =
                (http.clone(), backend.clone(), log.clone(), link.subscribe());
            let discovery = discovery.clone();
            async move {
                if *offline.borrow() {
                    return StatusCode::SERVICE_UNAVAILABLE.into_response();
                }
                if req.uri().path() == "/hosts"
                    && let Some(panels) = discovery.lock().unwrap().clone()
                {
                    return axum::Json(panels).into_response();
                }
                let (parts, body) = req.into_parts();
                let bytes = to_bytes(body, 1024 * 1024).await.unwrap();
                if let Ok(rpc) = serde_json::from_slice::<Value>(&bytes)
                    && rpc.get("method").is_some()
                {
                    log.lock().unwrap().push(rpc);
                }
                let req = http.request(parts.method, format!("{backend}{}", parts.uri))
                    .headers(parts.headers).body(bytes);
                let reply = tokio::select! {
                    _ = offline.changed() => return StatusCode::SERVICE_UNAVAILABLE.into_response(),
                    reply = req.send() => reply.unwrap(),
                };
                let mut response = Response::builder().status(reply.status());
                *response.headers_mut().unwrap() = reply.headers().clone();
                let chunks = futures_util::stream::try_unfold((reply, offline), |(mut reply, mut offline)| async move {
                    tokio::select! {
                        biased;
                        _ = offline.changed() => Ok(None),
                        result = reply.chunk() => result.map(|chunk| chunk.map(|bytes| (bytes, (reply, offline)))),
                    }
                });
                response.body(Body::from_stream(chunks)).unwrap()
            }
        });
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self {
            offline,
            methods,
            frozen_panels,
            server,
        }
    }

    fn called(&self, method: &str, task: &str) -> bool {
        self.methods
            .lock()
            .unwrap()
            .iter()
            .any(|rpc| rpc["method"] == method && rpc["params"]["id"] == task)
    }
}

impl Drop for LinkProxy {
    fn drop(&mut self) {
        self.server.abort();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reconnect_fetches_the_offline_completion_only_for_still_authorized_teammates() {
    let mut build = configured("buildbox", &[], "codex");
    let mut dev = configured("devbox", &["buildbox"], "command");
    link(&build, &dev);
    let proxy = LinkProxy::install(&build, &dev).await;
    dev.start();
    build.start();
    build.run(&["create-session", FEATURE, "OAuth"]);
    let sender = park(&build, "devbox", FEATURE, "offline");
    let member = park(&build, "buildbox", FEATURE, "Member");
    let outsider = park(&build, "buildbox", "buildbox/other", "Outside feature");
    assert!(pair(&build, &sender, &outsider, true).await.is_success());
    let open_provider = |key: &str| {
        build.run(&["--thread", key, "send"]);
        pending(&build, key)["provider_thread_id"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let member_provider = open_provider(&member);
    let outside_provider = open_provider(&outsider);
    dev.run(&["--thread", &sender, "send"]);
    let working = wait_state(&dev, &sender, |s| {
        s["summary"]["activity"] == "offline editing"
    });
    let task = working["active"]["id"].as_str().unwrap();
    for provider in [&member_provider, &outside_provider] {
        observed(&build, provider, "status", &[task, "offline editing"]);
    }
    assert!(proxy.called("SubscribeToTask", task));
    let cached = state(&build, &member)["teammate_status"][&sender].clone();
    proxy.offline.send_replace(true);
    // The owner saves the revocation even while the remote side cannot acknowledge it.
    assert!(!pair(&build, &sender, &outsider, false).await.is_success());
    assert_eq!(state(&build, &outsider)["peers"], json!([]));
    advance(&dev, "offline", "testing");
    advance(&dev, "offline", "finished");
    let finished = wait_state(&dev, &sender, |s| s["summary"]["status"] == "turn_finished");
    dev.run(&["--thread", &sender, "say", "replacement"]);
    let latest = wait_state(&dev, &sender, |s| {
        s["summary"]["activity"] == "replacement editing"
    });
    let new_id = latest["active"]["id"].as_str().unwrap();
    assert_eq!(state(&build, &member)["teammate_status"][&sender], cached);
    proxy.methods.lock().unwrap().clear();
    proxy.offline.send_replace(false);
    observed(
        &build,
        &member_provider,
        "status",
        &[task, "TASK_STATE_COMPLETED"],
    );
    assert!(
        proxy.called("GetTask", task),
        "missing reconnect lookup for {task}"
    );
    observed(
        &build,
        &member_provider,
        "status",
        &[new_id, "replacement editing"],
    );
    let records = events(&build, &member_provider, "status");
    let received = records.as_array().unwrap();
    let terminal = received
        .iter()
        .position(|r| r["task_id"] == task && r["state"] == "TASK_STATE_COMPLETED")
        .unwrap();
    assert_eq!(
        received[terminal]["reported_at"],
        finished["summary"]["activity_at"]
    );
    let replacement = received
        .iter()
        .position(|r| r["task_id"] == new_id)
        .unwrap();
    assert!(terminal < replacement, "{records}");
    assert_eq!(count_matching(&records, &[task, "TASK_STATE_COMPLETED"]), 1);
    assert_eq!(
        state(&build, &member)["teammate_status"][&sender]["task_id"],
        new_id
    );
    let private = events(&build, &outside_provider, "status");
    for forbidden in [
        "offline testing",
        "TASK_STATE_COMPLETED",
        "replacement editing",
    ] {
        assert_eq!(
            count_matching(&private, &[&sender, forbidden]),
            0,
            "{private}"
        );
    }
    for reader in [&member, &outsider] {
        let state = pending(&build, reader);
        assert_eq!(state["turns"].as_array().unwrap().len(), 1);
        assert_eq!(state["inbox"], json!([]));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reconnecting_thread_changes_feature_and_only_its_explicit_pair_retains_access() {
    let mut build = configured("buildbox", &[], "codex");
    let mut dev = configured("devbox", &["buildbox"], "command");
    link(&build, &dev);
    let proxy = LinkProxy::install(&build, &dev).await;
    dev.start();
    build.start();
    build.run(&["create-session", FEATURE, "OAuth"]);
    dev.run(&["create-session", "devbox/feature", "OAuth"]);
    let sender = park(&build, "devbox", FEATURE, "old-feature");
    let paired = park(&build, "buildbox", FEATURE, "Paired observer");
    let member = park(&build, "buildbox", FEATURE, "Feature observer");
    assert!(pair(&build, &paired, &sender, true).await.is_success());
    let open = |key: &str| {
        build.run(&["--thread", key, "send"]);
        pending(&build, key)
    };
    let paired_state = open(&paired);
    let member_state = open(&member);
    let paired_provider = paired_state["provider_thread_id"].as_str().unwrap();
    let member_provider = member_state["provider_thread_id"].as_str().unwrap();
    dev.run(&["--thread", &sender, "send"]);
    for recipient in [paired_provider, member_provider] {
        observed(
            &build,
            recipient,
            "status",
            &[&sender, "old-feature editing"],
        );
    }

    wait_state(&dev, &sender, |s| {
        [&member, &paired]
            .iter()
            .all(|key| s["teammate_status"][*key]["state"] == "TASK_STATE_INPUT_REQUIRED")
    });
    proxy.offline.send_replace(true);
    dev.stop();
    // Simulate a membership change in the execution orb's durable state while disconnected.
    // Both sessions have the same ID and display name; only the session owner changes.
    let path = dev.dir.join("state.json");
    let mut saved: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    saved["threads"][&sender]["context"]["session_host"] = json!("devbox");
    fs::write(&path, saved.to_string()).unwrap();
    dev.start();
    dev.run(&["--thread", &sender, "say", "new-feature"]);
    wait_state(&dev, &sender, |s| {
        s["summary"]["activity"] == "new-feature editing"
    });
    let launches = events(&dev, &sender, "start");
    let resumed_context = launches.as_array().unwrap().last().unwrap().to_string();
    assert!(
        resumed_context.contains(&paired),
        "paired report missing on launch: {launches}"
    );
    assert!(
        !resumed_context.contains(&member),
        "left feature was replayed on launch: {launches}"
    );
    proxy.offline.send_replace(false);
    observed(
        &build,
        paired_provider,
        "status",
        &[&sender, "new-feature editing"],
    );
    wait_state(&build, &member, |s| s["teammate_status"][&sender].is_null());
    let events_before_resume = events(&build, member_provider, "status");
    for forbidden in ["TASK_STATE_CANCELED", "new-feature editing"] {
        assert_eq!(
            count_matching(&events_before_resume, &[&sender, forbidden]),
            0
        );
    }
    build.run(&[
        "--thread",
        &member,
        "approve",
        member_state["active"]["id"].as_str().unwrap(),
        "human-only",
    ]);
    wait_state(&build, &member, |s| s["active"].is_null());
    build.run(&["--thread", &member, "say", "Read the current status"]);
    pending(&build, &member);
    let starts = events(&build, member_provider, "start");
    let turns = starts.as_array().unwrap();
    assert_eq!(turns.len(), 2);
    assert!(
        !turns[1].to_string().contains(&sender),
        "removed status was replayed: {starts}"
    );
    assert!(
        turns[1].to_string().contains(&paired),
        "another feature teammate was lost: {starts}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_teammates_receive_fast_task_replacements_and_their_intermediate_activity_in_order() {
    let mut build = configured("buildbox", &[], "codex");
    let mut dev = configured("devbox", &["buildbox"], "command");
    link(&build, &dev);
    let proxy = LinkProxy::install(&build, &dev).await;
    dev.start();
    build.start();
    build.run(&["create-session", FEATURE, "OAuth"]);
    let reader = park(&build, "buildbox", FEATURE, "Watch progress");
    let sender = park(&build, "devbox", FEATURE, "initial");
    build.run(&["--thread", &reader, "send"]);
    let open = pending(&build, &reader);
    let provider = open["provider_thread_id"].as_str().unwrap();
    dev.run(&["--thread", &sender, "send"]);
    observed(&build, provider, "status", &[&sender, "initial editing"]);

    // Keep the link and existing subscription open. Discovery sees only the first
    // task while five more tasks emit enough updates to span a replay page.
    *proxy.frozen_panels.lock().unwrap() = Some(dev.run(&["hosts", "--all"]));
    let rapid = [
        "rapid-one",
        "rapid-two",
        "rapid-three",
        "rapid-four",
        "rapid-five",
    ];
    for task in rapid {
        advance(&dev, task, "testing");
        advance(&dev, task, "finished");
        dev.run(&["--thread", &sender, "say", task]);
    }
    advance(&dev, "initial", "testing");
    advance(&dev, "initial", "finished");
    let finished = wait_state(&dev, &sender, |s| {
        s["active"].is_null() && s["turns"].as_array().unwrap().len() == rapid.len() + 1
    });
    *proxy.frozen_panels.lock().unwrap() = None;
    let last = finished["turns"][rapid.len()]["id"].as_str().unwrap();
    observed(&build, provider, "status", &[last, "TASK_STATE_COMPLETED"]);

    let mut expected = Vec::new();
    for turn in finished["turns"].as_array().unwrap() {
        let id = &turn["id"];
        let task = turn["input"]["text"].as_str().unwrap();
        for activity in [
            format!("{task} editing"),
            format!("{task} testing"),
            "Turn finished".to_owned(),
        ] {
            expected.push((id.clone(), json!(activity)));
        }
    }
    let received = events(&build, provider, "status");
    let progress: Vec<_> = received
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["sender"] == sender && r["activity"] != "Turn started")
        .map(|r| (r["task_id"].clone(), r["activity"].clone()))
        .collect();
    assert_eq!(progress, expected);
    assert_eq!(
        pending(&build, &reader)["active"]["id"],
        open["active"]["id"]
    );

    // A newly granted observer joins at the latest status, after the rapid tasks.
    let late = park(&build, "buildbox", "buildbox/other", "Late observer");
    build.run(&["--thread", &late, "send"]);
    let late_state = pending(&build, &late);
    let late_provider = late_state["provider_thread_id"].as_str().unwrap();
    assert!(pair(&build, &late, &sender, true).await.is_success());
    observed(
        &build,
        late_provider,
        "status",
        &[last, "TASK_STATE_COMPLETED"],
    );
    let delivered = events(&build, late_provider, "status");
    assert_eq!(count_matching(&delivered, &[&sender]), 1, "{delivered}");
}
