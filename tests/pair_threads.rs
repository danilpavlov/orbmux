mod common;
#[path = "common/hosts.rs"]
#[allow(dead_code)]
mod host_fixtures;
use host_fixtures::{config, link, orb, save};
#[path = "common/tmux.rs"]
mod tmux;

use common::Orb;
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use std::{
    fs,
    thread::sleep,
    time::{Duration, Instant},
};
use tmux::Tmux;

const BUILD: &str = "buildbox/main";
const DEV: &str = "devbox/main";
const WORKER: &str = r#"
import json, sys
r = json.load(sys.stdin)
i = r["input"]
text = i["text"]
message = None
if text.startswith("ask "):
    to = text[4:]
    message = {"to":to, "kind":"question", "text":"Which test failed?"}
elif text == "Which test failed?":
    assert i["kind"] == "question" and i["from"] in r["peers"]
    message = {"to":i["from"], "kind":"finding", "text":"The callback test failed."}
elif text == "Keep talking":
    message = "Keep talking"
print(json.dumps({"text":"Checked the report", "outcome":"continue", "peer_message":message}))
"#;

fn command_orb(name: &str, ancestors: &[&str]) -> Orb {
    let orb = orb(name, ancestors);
    let mut cfg = config(&orb);
    cfg["provider"] = json!("command");
    cfg["worker"] = json!(["python3", "-c", WORKER]);
    save(&orb, cfg);
    orb
}

fn hosts(codex: bool) -> (Orb, Orb) {
    let mut build = if codex {
        orb("buildbox", &[])
    } else {
        command_orb("buildbox", &[])
    };
    let mut dev = command_orb("devbox", &["buildbox"]);
    link(&build, &dev);
    dev.start();
    build.start();
    (build, dev)
}

fn status(orb: &Orb, key: &str, predicate: impl Fn(&Value) -> bool) -> Value {
    let until = Instant::now() + Duration::from_secs(8);
    loop {
        let value = orb.run(&["--thread", key, "status"]);
        if predicate(&value) {
            return value;
        }
        assert!(Instant::now() < until, "last status of {key}: {value}");
        sleep(Duration::from_millis(40));
    }
}

async fn set_pair(orb: &Orb, a: &str, b: &str, paired: bool) -> reqwest::Response {
    let cfg = config(orb);
    Client::new()
        .post(format!("http://{}/pairs", cfg["listen"].as_str().unwrap()))
        .bearer_auth(cfg["control_token"].as_str().unwrap())
        .json(&json!({"first":a,"second":b,"paired":paired}))
        .send()
        .await
        .unwrap()
}

#[test]
fn dashboard_pairs_across_features_and_both_agents_finish_the_exchange_with_the_views_closed() {
    let (mut build, mut dev) = hosts(false);
    let tm = Tmux(build.dir.join("tmux.sock"));
    tm.run(&[
        "-f",
        "/dev/null",
        "new-session",
        "-d",
        "-x",
        "120",
        "-y",
        "36",
        "sleep 60",
    ]);
    let board = tm.dashboard(&build, &[]);
    tm.shows(&board, "p pairs");
    tm.keys(&board, &["p"]);
    tm.shows(&board, BUILD);
    tm.shows(&board, DEV);
    tm.keys(&board, &["Enter"]);
    status(&build, BUILD, |s| s["peers"] == json!([DEV]));
    status(&dev, DEV, |s| s["peers"] == json!([BUILD]));
    tm.keys(&board, &["q"]);
    let a = tm.dashboard(&build, &["--thread", BUILD]);
    let b = tm.dashboard(&build, &["--thread", DEV]);
    tm.shows(&a, "Parked");
    tm.shows(&b, "Parked");
    tm.keys(&a, &["q"]);
    tm.keys(&b, &["q"]);
    let until = Instant::now() + Duration::from_secs(4);
    while tm
        .run(&["list-panes", "-a", "-F", "#{pane_id}"])
        .lines()
        .count()
        != 1
    {
        assert!(
            Instant::now() < until,
            "the two readers and dashboard must close before sending"
        );
        sleep(Duration::from_millis(25));
    }

    dev.stop();
    build.run(&["say", &format!("ask {DEV}")]);
    let pending = status(&build, BUILD, |s| s["outbox"][0]["to"] == DEV);
    let id = pending["outbox"][0]["id"].clone();
    let offline_reader = tm.dashboard(&build, &["--thread", BUILD]);
    tm.shows(&offline_reader, "Question to devbox/main · undelivered");
    tm.keys(&offline_reader, &["q"]);
    build.stop();
    build.start();
    assert_eq!(build.run(&["status"])["outbox"][0]["id"], id);
    dev.start();
    let answered = status(&build, BUILD, |s| s["turns"][1]["input"]["from"] == DEV);
    assert_eq!(answered["turns"][1]["input"]["kind"], "finding");
    assert_eq!(
        answered["turns"][1]["input"]["text"],
        "The callback test failed."
    );
    let checked = status(&dev, DEV, |s| s["outbox"] == json!([]));
    assert_eq!(checked["seen"], json!([id]));
    assert_eq!(checked["turns"].as_array().unwrap().len(), 1);

    let a = tm.dashboard(&build, &["--thread", BUILD]);
    let b = tm.dashboard(&build, &["--thread", DEV]);
    tm.shows(&a, "Finding from devbox/main");
    tm.shows(&b, "Question from buildbox/main");
    tm.shows(&a, "Question to devbox/main");
    tm.shows(&b, "Finding to buildbox/main");
    assert_eq!(
        tm.run(&["capture-pane", "-p", "-t", &a])
            .matches("The callback test failed.")
            .count(),
        1
    );
    tm.keys(&a, &["q"]);
    tm.keys(&b, &["q"]);
    let board = tm.dashboard(&build, &[]);
    tm.shows(&board, "p pairs");
    tm.keys(&board, &["p"]);
    tm.shows(&board, "unpair");
    tm.keys(&board, &["u"]);
    status(&build, BUILD, |s| s["peers"] == json!([]));
    status(&dev, DEV, |s| s["peers"] == json!([]));
    dev.stop();
    dev.start();
    assert_eq!(dev.run(&["status"])["peers"], json!([]));
}

#[tokio::test]
async fn a_replayed_codex_question_gets_one_finding_while_approval_stays_with_the_user() {
    let (build, dev) = hosts(true);
    assert_eq!(
        set_pair(&build, BUILD, DEV, true).await.status(),
        StatusCode::NO_CONTENT
    );
    build.run(&["say", "Ask the paired tester"]);
    let waiting = status(&build, BUILD, |s| {
        s["inbox"][0]["text"] == "The callback test failed."
            && s["summary"]["pending_request"]["id"] == "publish"
    });
    assert_eq!(waiting["turns"].as_array().unwrap().len(), 1);
    assert_eq!(waiting["seen"].as_array().unwrap().len(), 1);
    assert_eq!(dev.run(&["status"])["turns"].as_array().unwrap().len(), 1);
    let turn = waiting["active"]["id"].as_str().unwrap();
    build.run(&["approve", turn, "publish"]);
    let done = status(&build, BUILD, |s| {
        s["turns"][1]["reply"]
            .as_str()
            .is_some_and(|r| r.ends_with("Finding recorded."))
    });
    assert_eq!(done["turns"][1]["input"]["from"], DEV);
}

#[tokio::test]
async fn a_sender_needs_an_explicit_pair_and_replies_stop_at_four_hops() {
    let (build, dev) = hosts(false);
    let row = dev.run(&[
        "park",
        "Unsent",
        "--session",
        "devbox/main",
        "--name",
        "main",
    ]);
    let other = format!("devbox/{}", row["thread_id"].as_str().unwrap());
    assert_eq!(
        set_pair(&build, BUILD, DEV, true).await.status(),
        StatusCode::NO_CONTENT
    );
    assert!(!set_pair(&build, DEV, DEV, true).await.status().is_success());
    assert!(
        !set_pair(&build, BUILD, "devbox/missing", true)
            .await
            .status()
            .is_success()
    );
    dev.run(&["--thread", &other, "say", &format!("ask {BUILD}")]);
    status(&dev, &other, |s| s["summary"]["status"] == "failed");
    assert_eq!(build.run(&["status"])["seen"], json!([]));

    build.run(&["say", "Keep talking"]);
    let stopped = status(&build, BUILD, |s| s["needs_you"]["reason"] == "reply_limit");
    assert_eq!(stopped["turns"][2]["input"]["hops"], 4);
    assert_eq!(stopped["outbox"], json!([]));
    assert_eq!(dev.run(&["status"])["turns"].as_array().unwrap().len(), 2);
    assert_eq!(
        set_pair(&build, DEV, BUILD, false).await.status(),
        StatusCode::NO_CONTENT
    );
    dev.run(&["say", &format!("ask {BUILD}")]);
    status(&dev, DEV, |s| s["summary"]["status"] == "failed");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_lost_wire_receipt_replays_once_and_the_pair_credential_is_bound_to_both_addresses() {
    use axum::{
        Router,
        body::{Body, to_bytes},
        extract::Request,
        response::{IntoResponse, Response},
    };
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    use tokio::{net::TcpListener, sync::mpsc, time::timeout};

    let (mut build, dev) = hosts(false);
    build.stop();
    let backend = format!("http://{}", config(&dev)["listen"].as_str().unwrap());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut cfg = config(&build);
    cfg["children"][0]["address"] = json!(listener.local_addr().unwrap().to_string());
    save(&build, cfg);
    let (tx, mut rx) = mpsc::unbounded_channel();
    let drop_receipt = Arc::new(AtomicBool::new(true));
    let dropping = drop_receipt.clone();
    let http = Client::builder().no_proxy().build().unwrap();
    let client = http.clone();
    let proxy = Router::new().fallback(move |req: Request| {
        let (http, backend, tx, dropping) = (
            client.clone(),
            backend.clone(),
            tx.clone(),
            dropping.clone(),
        );
        async move {
            let (parts, body) = req.into_parts();
            let bytes = to_bytes(body, 128 * 1024).await.unwrap();
            let delivery = parts.uri.path() == "/pairs/a2a";
            let request = http
                .request(parts.method, format!("{backend}{}", parts.uri))
                .headers(parts.headers.clone())
                .body(bytes.clone());
            let response = request.send().await.unwrap();
            let status = response.status();
            let answer = response.bytes().await.unwrap();
            if delivery {
                let bearer = parts.headers["x-orbmux-peer-authorization"]
                    .to_str()
                    .unwrap()
                    .to_owned();
                let msg: Value = serde_json::from_slice(&bytes).unwrap();
                let receipt: Value = serde_json::from_slice(&answer).unwrap();
                tx.send((bearer, msg, receipt)).unwrap();
                if dropping.load(Ordering::SeqCst) {
                    return StatusCode::BAD_GATEWAY.into_response();
                }
            }
            Response::builder()
                .status(status)
                .header("content-type", "application/json")
                .body(Body::from(answer))
                .unwrap()
        }
    });
    let serving = tokio::spawn(async move { axum::serve(listener, proxy).await.unwrap() });
    build.start();
    assert_eq!(
        set_pair(&build, BUILD, DEV, true).await.status(),
        StatusCode::NO_CONTENT
    );
    build.run(&["say", "ask devbox/main"]);
    let (bearer, first, receipt) = timeout(Duration::from_secs(6), rx.recv())
        .await
        .unwrap()
        .unwrap();
    let id = &first["params"]["message"]["messageId"];
    assert_eq!(&receipt["result"]["message"]["metadata"]["receiptFor"], id);
    assert_eq!(&build.run(&["status"])["outbox"][0]["id"], id);
    build.stop();
    drop_receipt.store(false, Ordering::SeqCst);
    build.start();
    let (_, replay, again) = timeout(Duration::from_secs(6), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first["params"], replay["params"]);
    assert_ne!(first["id"], replay["id"]);
    assert_eq!(receipt["result"], again["result"]);
    let result = status(&build, BUILD, |s| {
        s["turns"][1]["input"]["kind"] == "finding" && s["outbox"] == json!([])
    });
    assert_eq!(result["seen"].as_array().unwrap().len(), 1);
    let received = dev.run(&["status"]);
    assert_eq!(received["seen"], json!([id]));
    assert_eq!(received["turns"].as_array().unwrap().len(), 1);

    let dev_cfg = config(&dev);
    let target = format!("http://{}", dev_cfg["listen"].as_str().unwrap());
    let rpc = |body: Value| {
        http.post(format!("{target}/a2a"))
            .header("authorization", &bearer)
            .header("A2A-Version", "1.0")
            .json(&body)
            .send()
    };
    let mut forged = first.clone();
    forged["params"]["message"]["metadata"]["from"] = json!("buildbox/unrelated");
    let rejected: Value = rpc(forged).await.unwrap().json().await.unwrap();
    assert_eq!(rejected["error"]["code"], -32602);
    let mut altered = first.clone();
    altered["params"]["message"]["parts"][0]["text"] = json!("A different question");
    let conflict: Value = rpc(altered).await.unwrap().json().await.unwrap();
    assert_eq!(conflict["error"]["code"], -32602);
    let wrong = http
        .post(format!("{target}/pairs"))
        .header("authorization", &bearer)
        .json(&json!({"first":DEV,"second":BUILD,"paired":false}))
        .send()
        .await
        .unwrap();
    assert_eq!(wrong.status(), StatusCode::UNAUTHORIZED);
    let visible = dev.run(&["status"]).to_string();
    assert!(!visible.contains(bearer.strip_prefix("Bearer ").unwrap()));
    for paired in [false, true] {
        assert_eq!(
            set_pair(&build, DEV, BUILD, paired).await.status(),
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            rpc(first.clone()).await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
    }
    assert_eq!(dev.run(&["status"])["seen"], json!([id]));
    serving.abort();
}

#[tokio::test]
async fn revoking_an_offline_pair_keeps_its_queue_and_other_pairs_can_still_exchange_messages() {
    let (build, mut dev) = hosts(false);
    let row = build.run(&[
        "park",
        "Local draft",
        "--session",
        "buildbox/other",
        "--name",
        "main",
    ]);
    let local = format!("buildbox/{}", row["thread_id"].as_str().unwrap());
    for peer in [DEV, &local] {
        assert_eq!(
            set_pair(&build, BUILD, peer, true).await.status(),
            StatusCode::NO_CONTENT
        );
    }
    dev.stop();
    build.run(&["say", "ask devbox/main"]);
    let held = status(&build, BUILD, |s| s["outbox"][0]["to"] == DEV)["outbox"][0].clone();
    build.run(&["say", &format!("ask {local}")]);
    status(&build, BUILD, |s| s["turns"][2]["input"]["from"] == local);
    assert_eq!(build.run(&["status"])["outbox"], json!([held]));
    let revoke = set_pair(&build, BUILD, DEV, false).await;
    assert!(!revoke.status().is_success());
    assert_eq!(build.run(&["status"])["peers"], json!([local]));
    dev.start();
    status(&dev, DEV, |s| s["peers"] == json!([]));
    assert_eq!(
        set_pair(&build, BUILD, DEV, true).await.status(),
        StatusCode::NO_CONTENT
    );
    build.run(&["say", "ask devbox/main"]);
    status(&build, BUILD, |s| s["turns"][4]["input"]["from"] == DEV);
    assert_eq!(build.run(&["status"])["outbox"], json!([held]));
    let remote = dev.run(&["status"]);
    assert_eq!(remote["seen"].as_array().unwrap().len(), 1);
    assert_ne!(remote["seen"][0], held["id"]);
}

#[tokio::test]
async fn a_saved_codex_session_can_send_after_pairing_with_its_original_tool_set() {
    let (mut build, dev) = hosts(true);
    build.stop();
    let path = build.dir.join("state.json");
    let mut catalog: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let saved = &mut catalog["threads"][BUILD];
    saved["provider"] = json!("Codex");
    saved["provider_adapter"] = json!("codex");
    saved["provider_thread_id"] = json!("codex-thread-id");
    fs::write(&path, catalog.to_string()).unwrap();
    fs::write(build.dir.join("work/thread-id"), "codex-thread-id").unwrap();
    build.start();
    assert_eq!(
        set_pair(&build, BUILD, DEV, true).await.status(),
        StatusCode::NO_CONTENT
    );
    build.run(&["say", "Ask from an older session"]);
    let replied = status(&build, BUILD, |s| s["turns"][1]["input"]["from"] == DEV);
    assert_eq!(replied["provider_thread_id"], "codex-thread-id");
    assert_eq!(
        dev.run(&["status"])["turns"][0]["input"]["text"],
        "Which test failed?"
    );
}

#[tokio::test]
async fn ancestor_dashboards_reach_nested_pairs_and_share_one_membership_record() {
    let mut laptop = command_orb("laptop", &[]);
    let mut build = command_orb("buildbox", &["laptop"]);
    let mut dev = command_orb("devbox", &["laptop", "buildbox"]);
    link(&laptop, &build);
    link(&build, &dev);
    dev.start();
    build.start();
    laptop.start();
    for sender in ["laptop/main", BUILD] {
        assert_eq!(
            set_pair(&laptop, sender, DEV, true).await.status(),
            StatusCode::NO_CONTENT
        );
        laptop.run(&["--thread", sender, "say", "ask devbox/main"]);
        status(&laptop, sender, |s| s["turns"][1]["input"]["from"] == DEV);
    }
    assert_eq!(dev.run(&["status"])["peers"], json!([BUILD, "laptop/main"]));
    assert_eq!(
        set_pair(&build, DEV, BUILD, false).await.status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        laptop.run(&["--thread", DEV, "status"])["peers"],
        json!(["laptop/main"])
    );
}

#[tokio::test]
async fn confirming_a_configured_pair_preserves_its_queued_input_until_explicit_revocation() {
    let mut build = command_orb("buildbox", &[]);
    let mut dev = command_orb("devbox", &["buildbox"]);
    link(&build, &dev);
    let mut a = config(&build);
    let mut b = config(&dev);
    let token = "prototype-pair-secret";
    a["peer"] = json!({"thread":DEV,"address":b["listen"],"token":token});
    b["peer"] = json!({"thread":BUILD,"address":a["listen"],"token":token});
    save(&build, a);
    save(&dev, b);
    dev.start();
    build.start();
    dev.run(&["pause"]);
    let url = format!(
        "http://{}/peer/messages",
        config(&dev)["listen"].as_str().unwrap()
    );
    let client = Client::new();
    let message = |text: &str| {
        client
            .post(&url)
            .bearer_auth(token)
            .json(&json!({"id":uuid::Uuid::new_v4(),"from":BUILD,"to":DEV,"hops":1,"text":text}))
            .send()
    };
    assert!(
        message("Before dashboard pairing")
            .await
            .unwrap()
            .status()
            .is_success()
    );
    assert_eq!(
        set_pair(&build, BUILD, DEV, true).await.status(),
        StatusCode::NO_CONTENT
    );
    assert!(
        message("While still paired")
            .await
            .unwrap()
            .status()
            .is_success()
    );
    dev.run(&["resume"]);
    status(&dev, DEV, |s| {
        s["turns"][1]["input"]["text"] == "While still paired"
    });
    for paired in [false, true] {
        assert_eq!(
            set_pair(&build, BUILD, DEV, paired).await.status(),
            StatusCode::NO_CONTENT
        );
        assert!(
            !message("Revoked credential")
                .await
                .unwrap()
                .status()
                .is_success()
        );
    }
    assert_eq!(dev.run(&["status"])["seen"].as_array().unwrap().len(), 2);
}
