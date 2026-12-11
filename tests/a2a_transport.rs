mod common;

use axum::{
    Json, Router,
    body::Body,
    http::HeaderMap,
    response::{IntoResponse, Response as PeerResponse},
    routing::{get, post},
};
use common::Orb;
use reqwest::{Client, Response, StatusCode};
use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::{fs, time::Duration};
use tokio::{net::TcpListener, sync::mpsc, time::timeout};
use uuid::Uuid;

const LOCAL: &str = "devbox/default";
const PEER: &str = "buildbox/peer";
const TOKEN: &str = "paired-test-token";
const CARD: &str = "/.well-known/agent-card.json";

fn config(orb: &Orb) -> Value {
    serde_json::from_slice(&fs::read(&orb.config).unwrap()).unwrap()
}

fn base(orb: &Orb) -> String {
    format!("http://{}", config(orb)["listen"].as_str().unwrap())
}

fn http() -> Client {
    Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(6))
        .build()
        .unwrap()
}

fn call(id: Value, method: &str, params: Value) -> Value {
    json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
}

fn message(id: &str) -> Value {
    json!({"message":{
        "messageId":id, "contextId":LOCAL, "role":"ROLE_USER",
        "parts":[{"text":"Check the callback"}],
        "metadata":{"from":PEER,"to":LOCAL,"hops":1}
    }})
}

async fn rpc(orb: &Orb, body: &Value) -> Response {
    http()
        .post(format!("{}/a2a", base(orb)))
        .bearer_auth(TOKEN)
        .header("A2A-Version", "1.0")
        .json(body)
        .send()
        .await
        .unwrap()
}

async fn reply(orb: &Orb, body: &Value) -> Value {
    let response = rpc(orb, body).await;
    assert_eq!(response.status(), StatusCode::OK);
    let value: Value = response.json().await.unwrap();
    assert_eq!(value["jsonrpc"], "2.0");
    assert_eq!(value["id"], body["id"]);
    value
}

async fn wait_status(orb: &Orb, predicate: impl Fn(&Value) -> bool) -> Value {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
    loop {
        let status = orb.run(&["status"]);
        if predicate(&status) {
            return status;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out: {status}"
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
}

async fn frames(response: Response, id: &Value) -> Vec<Value> {
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["content-type"], "text/event-stream");
    response
        .text()
        .await
        .unwrap()
        .lines()
        .filter_map(|line| line.strip_prefix("data:"))
        .map(|line| {
            let frame: Value = serde_json::from_str(line).unwrap();
            assert_eq!(frame["id"], *id);
            assert_eq!(frame["jsonrpc"], "2.0");
            frame["result"].clone()
        })
        .collect()
}

#[tokio::test]
async fn discovery_and_durable_receipts_through_both_bindings() {
    let mut orb = Orb::new();
    orb.start();
    let card = http()
        .get(format!("{}{CARD}", base(&orb)))
        .send()
        .await
        .unwrap();
    assert_eq!(card.status(), StatusCode::OK, "missing A2A discovery");
    let card: Value = card.json().await.unwrap();
    assert_eq!(card["capabilities"]["streaming"], true);
    assert_eq!(
        card["supportedInterfaces"][0],
        json!({
            "protocolBinding":"JSONRPC", "protocolVersion":"1.0", "url":format!("{}/a2a",base(&orb))
        })
    );
    assert_eq!(
        card["securitySchemes"]["peer"]["httpAuthSecurityScheme"]["scheme"],
        "Bearer"
    );
    assert!(card["securityRequirements"][0]["schemes"]["peer"].is_object());

    orb.run(&["pause"]);
    let id = Uuid::new_v4().to_string();
    let send = call(json!("rpc-one"), "SendMessage", message(&id));
    let scratch = orb.dir.join("state.json.tmp");
    fs::create_dir(&scratch).unwrap();
    assert_eq!(reply(&orb, &send).await["error"]["code"], -32603);
    assert_eq!(orb.run(&["status"])["seen"], json!([]));
    fs::remove_dir(scratch).unwrap();
    let receipt = reply(&orb, &send).await["result"]["message"].clone();
    assert_eq!(receipt["role"], "ROLE_AGENT");
    assert!(
        receipt["messageId"]
            .as_str()
            .is_some_and(|s| !s.is_empty() && s != id)
    );
    assert_eq!(receipt["contextId"], LOCAL);
    assert_eq!(
        receipt["metadata"],
        json!({"receiptFor":id,"from":LOCAL,"to":PEER})
    );

    orb.stop();
    orb.start();
    let resend = call(json!(81), "SendMessage", message(&id));
    assert_eq!(reply(&orb, &resend).await["result"]["message"], receipt);
    let legacy = http()
        .post(format!("{}/peer/messages", base(&orb)))
        .bearer_auth(TOKEN)
        .json(&json!({"id":id,"from":PEER,"to":LOCAL,"hops":1,"text":"Check the callback"}))
        .send()
        .await
        .unwrap();
    assert_eq!(
        legacy.json::<Value>().await.unwrap(),
        json!({"id":id,"recipient":LOCAL})
    );
    let state = orb.run(&["status"]);
    assert_eq!(state["seen"], json!([id]));
    assert_eq!(
        state["inbox"],
        json!([{"source":"peer","text":"Check the callback","hops":1}])
    );
    assert_eq!(
        state["history"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["kind"] == "peer_received")
            .count(),
        1
    );
}

#[tokio::test]
async fn duplicate_sends_racing_with_a_stream_commit_one_opaque_message() {
    let mut orb = Orb::new();
    orb.start();
    orb.run(&["pause"]);
    let id = "scripted-peer/42";
    let mut params = message(id);
    params["message"]
        .as_object_mut()
        .unwrap()
        .remove("contextId");
    params["message"]["parts"] =
        json!([{"text":"first"},{"text":"second","mediaType":"text/plain"}]);
    let regular = call(json!(1), "SendMessage", params.clone());
    let streaming = call(json!("s"), "SendStreamingMessage", params.clone());
    let (a, b, c) = tokio::join!(
        reply(&orb, &regular),
        rpc(&orb, &streaming),
        reply(&orb, &regular)
    );
    assert_eq!(a, c);
    assert_eq!(a["result"]["message"]["contextId"], LOCAL);
    assert_eq!(frames(b, &json!("s")).await, vec![a["result"].clone()]);
    params["message"]["parts"] = json!([{"text":"conflicting content"}]);
    assert_eq!(
        reply(&orb, &call(json!(3), "SendMessage", params)).await["error"]["code"],
        -32602
    );
    let saved = orb.run(&["status"]);
    assert_eq!(saved["seen"], json!([id]));
    assert_eq!(
        saved["inbox"],
        json!([{"source":"peer","text":"first\nsecond","hops":1}])
    );
}

#[tokio::test]
async fn rejects_bad_envelopes_wrong_addresses_and_operator_credentials_without_side_effects() {
    let mut orb = Orb::new();
    orb.start();
    let other = orb.run(&[
        "park",
        "Private draft",
        "--session",
        "devbox/s",
        "--name",
        "Private",
    ]);
    let private = format!("devbox/{}", other["thread_id"].as_str().unwrap());
    let id = "delivery";
    let make = |params| call(json!(15), "SendMessage", params);
    let valid = make(message(id));
    let url = format!("{}/a2a", base(&orb));
    let operator = config(&orb)["control_token"].as_str().unwrap().to_owned();
    assert_eq!(
        http()
            .post(&url)
            .bearer_auth(operator)
            .header("A2A-Version", "1.0")
            .json(&valid)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        http()
            .post(format!("{}/control", base(&orb)))
            .bearer_auth(TOKEN)
            .json(&json!({"action":"pause"}))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    for version in [None, Some("0.3"), Some("2.0")] {
        let mut request = http().post(&url).bearer_auth(TOKEN).json(&valid);
        if let Some(v) = version {
            request = request.header("A2A-Version", v);
        }
        let error: Value = request.send().await.unwrap().json().await.unwrap();
        assert_eq!(error["error"]["code"], -32009);
    }
    let parsed: Value = http()
        .post(&url)
        .bearer_auth(TOKEN)
        .header("A2A-Version", "1.0")
        .header("Content-Type", "application/json")
        .body("{")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        (parsed["id"].clone(), parsed["error"]["code"].clone()),
        (Value::Null, json!(-32700))
    );
    let malformed =
        json!({"jsonrpc":"1.0","method":"SendMessage","id":"invalid","params":message(id)});
    assert_eq!(reply(&orb, &malformed).await["error"]["code"], -32600);
    assert_eq!(
        reply(&orb, &call(json!("?"), "message/send", json!({}))).await["error"]["code"],
        -32601
    );
    for (path, value, expected) in [
        ("/message/messageId", json!(""), -32602),
        ("/message/metadata/from", json!("other/peer"), -32602),
        ("/message/metadata/to", json!(private), -32602),
        ("/message/contextId", json!("different/context"), -32602),
        ("/message/metadata/hops", json!(0), -32602),
        ("/message/metadata/hops", json!(5), -32602),
        ("/message/role", json!("ROLE_AGENT"), -32602),
        ("/message/parts", json!([]), -32602),
        ("/message/parts", json!([{"text":"   "}]), -32602),
        (
            "/message/parts",
            json!([{"text":"x".repeat(16_385)}]),
            -32602,
        ),
        (
            "/message/parts",
            json!([{"text":"one","data":{"two":2}}]),
            -32602,
        ),
        ("/message/parts", json!([{"url":"file:///fixture"}]), -32005),
    ] {
        let mut params = message(id);
        *params.pointer_mut(path).unwrap() = value;
        let error = reply(&orb, &make(params)).await;
        assert_eq!(error["error"]["code"], expected, "{path} {error}");
    }
    let mut params = message(id);
    params["message"]["taskId"] = json!("unknown");
    assert_eq!(reply(&orb, &make(params)).await["error"]["code"], -32001);
    for (options, code) in [
        (json!({"acceptedOutputModes":["image/jpeg"]}), -32005),
        (
            json!({"taskPushNotificationConfig":{"url":"http://example.invalid"}}),
            -32003,
        ),
        (json!({"returnImmediately":"false"}), -32602),
    ] {
        let mut params = message(id);
        params["configuration"] = options;
        assert_eq!(reply(&orb, &make(params)).await["error"]["code"], code);
    }
    let mut unpaired = message(id);
    unpaired["message"]["metadata"]["to"] = json!(private);
    unpaired["message"]["contextId"] = json!(private);
    assert_eq!(reply(&orb, &make(unpaired)).await["error"]["code"], -32602);
    assert_eq!(
        orb.run(&["--thread", &private, "status"])["inbox"],
        json!([])
    );
    for method in ["GetTask", "SubscribeToTask"] {
        assert_eq!(
            reply(&orb, &call(json!(5), method, json!({"id":"unknown"}))).await["error"]["code"],
            -32001
        );
    }
    let saved = orb.run(&["status"]);
    assert_eq!(saved["inbox"], json!([]));
    assert_eq!(saved["seen"], json!([]));
    assert_eq!(saved["turns"], json!([]));
}

const STATUS_WORKER: &str = r#"
import json, pathlib, sys, time
request = json.load(sys.stdin)
def emit(event, **fields):
    print(json.dumps(dict(event=event, **fields)), flush=True)
def wait(name):
    path = pathlib.Path(sys.argv[1], name)
    deadline = time.monotonic() + 12
    while not path.exists():
        if time.monotonic() >= deadline:
            sys.exit("timed out waiting for test driver")
        time.sleep(0.01)
if request["input"]["text"] == "Fail":
    emit("failed", error="Fixture failed")
    sys.exit(0)
emit("activity", text="Reading fixture")
wait("ask")
emit("request", id=7, kind="approval", text="Run the check?")
wait("finish")
emit("request_resolved", id=7)
emit("activity", text="Running the check")
emit("completed")
"#;

#[tokio::test]
async fn task_lookup_retains_failures_and_interruptions_and_hides_unpaired_turns() {
    let mut orb = Orb::new();
    let mut cfg = config(&orb);
    cfg["worker"] = json!(["python3", "-c", STATUS_WORKER, orb.dir]);
    fs::write(&orb.config, cfg.to_string()).unwrap();
    orb.start();
    let draft = orb.run(&[
        "park",
        "Fail",
        "--session",
        "devbox/private",
        "--name",
        "Private",
    ]);
    let private = format!("devbox/{}", draft["thread_id"].as_str().unwrap());
    orb.run(&["--thread", &private, "send"]);
    let hidden = timeout(Duration::from_secs(5), async {
        loop {
            let state = orb.run(&["--thread", &private, "status"]);
            if let Some(id) = state["turns"][0]["id"].as_str() {
                break id.to_owned();
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .unwrap();
    for method in ["GetTask", "SubscribeToTask", "CancelTask"] {
        assert_eq!(
            reply(&orb, &call(json!(1), method, json!({"id":hidden}))).await["error"]["code"],
            -32001
        );
    }
    orb.run(&["say", "Fail"]);
    let failed =
        wait_status(&orb, |s| s["status_label"] == "Failed").await["turns"][0]["id"].clone();
    let get = call(json!(2), "GetTask", json!({"id":failed}));
    assert_eq!(
        reply(&orb, &get).await["result"]["status"]["state"],
        "TASK_STATE_FAILED"
    );
    orb.run(&["say", "Hold turn"]);
    let active =
        wait_status(&orb, |s| s["summary"]["activity"] == "Reading fixture").await["active"]["id"]
            .clone();
    assert_eq!(
        reply(&orb, &call(json!(3), "CancelTask", json!({"id":active}))).await["error"]["code"],
        -32002
    );
    orb.stop();
    orb.start();
    let interrupted = call(json!(4), "GetTask", json!({"id":active}));
    assert_eq!(
        reply(&orb, &interrupted).await["result"]["status"]["state"],
        "TASK_STATE_CANCELED"
    );
    assert_eq!(
        reply(&orb, &get).await["result"]["status"]["state"],
        "TASK_STATE_FAILED"
    );
    let list = |params| call(json!("list"), "ListTasks", params);
    let page = reply(&orb, &list(json!({"pageSize":1}))).await["result"].clone();
    assert_eq!(page["totalSize"], 2);
    assert_eq!(page["pageSize"], 1);
    assert!(page["tasks"][0].get("artifacts").is_none());
    let next = reply(
        &orb,
        &list(json!({"pageSize":1,"pageToken":page["nextPageToken"]})),
    )
    .await;
    assert_eq!(next["result"]["nextPageToken"], "");
    let ids = [&page["tasks"][0]["id"], &next["result"]["tasks"][0]["id"]];
    assert!(ids.contains(&&active) && ids.contains(&&failed));
    let filtered = reply(
        &orb,
        &list(json!({"contextId":LOCAL,"status":"TASK_STATE_FAILED","includeArtifacts":true})),
    )
    .await;
    assert_eq!(filtered["result"]["totalSize"], 1);
    assert_eq!(filtered["result"]["tasks"][0]["artifacts"], json!([]));
    for query in [
        json!({"pageSize":0}),
        json!({"pageToken":"invalid"}),
        json!({"statusTimestampAfter":"invalid"}),
    ] {
        assert_eq!(reply(&orb, &list(query)).await["error"]["code"], -32602);
    }
}

#[tokio::test]
async fn prototype_seen_ids_survive_adoption_without_a_second_inbox_entry() {
    let mut orb = Orb::new();
    let id = Uuid::new_v4();
    let old = json!({
        "thread":LOCAL, "peer":PEER, "paused":true, "waiting_for_peer":false,
        "seen":[id], "inbox":[{"source":"peer","text":"Check the callback","hops":1}],
        "outbox":[], "history":[]
    });
    let path = orb.dir.join("state.json");
    fs::write(&path, old.to_string()).unwrap();
    orb.start();
    let snapshot = fs::read(&path).unwrap();
    let mut params = message(&id.to_string());
    let received = reply(&orb, &call(json!(1), "SendMessage", params.clone())).await;
    assert_eq!(
        received["result"]["message"]["metadata"]["receiptFor"],
        json!(id)
    );
    params["message"]["taskId"] = json!("unrelated-task");
    assert_eq!(
        reply(&orb, &call(json!(2), "SendMessage", params)).await["error"]["code"],
        -32602
    );
    assert_eq!(fs::read(&path).unwrap(), snapshot);
}

#[tokio::test]
async fn subscriptions_follow_the_exact_turn_through_approval_completion_and_restart() {
    let mut orb = Orb::new();
    let mut cfg = config(&orb);
    cfg["worker"] = json!(["python3", "-c", STATUS_WORKER, orb.dir]);
    fs::write(&orb.config, cfg.to_string()).unwrap();
    orb.start();
    orb.run(&["pause"]);
    orb.run(&["say", "Begin"]);
    let state = wait_status(&orb, |s| s["summary"]["activity"] == "Reading fixture").await;
    let task = &state["active"]["id"];
    let get = call(json!(3), "GetTask", json!({"id":task,"historyLength":0}));
    let first = reply(&orb, &get).await["result"].clone();
    assert_eq!(first["id"], *task);
    assert_eq!(first["contextId"], LOCAL);
    assert_eq!(
        first["metadata"],
        json!({"executionHost":"devbox","threadId":"default","sessionHost":"devbox","sessionId":"default"})
    );
    assert_eq!(first["status"]["state"], "TASK_STATE_WORKING");
    let sub = call(json!("sub-a"), "SubscribeToTask", json!({"id":task}));
    let other = call(json!(73), "SubscribeToTask", json!({"id":task}));
    let (a, b) = tokio::join!(rpc(&orb, &sub), rpc(&orb, &other));
    fs::write(orb.dir.join("ask"), "").unwrap();
    wait_status(&orb, |s| s["summary"]["pending_request"]["id"] == 7).await;
    let mut directed = message("during-approval");
    directed["message"]["taskId"] = task.clone();
    let send = call(json!(90), "SendMessage", directed.clone());
    let receipt = reply(&orb, &send).await["result"].clone();
    assert_eq!(receipt["message"]["taskId"], *task);
    assert_eq!(orb.run(&["status"])["summary"]["pending_request"]["id"], 7);
    fs::write(orb.dir.join("finish"), "").unwrap();
    let (one, two) = tokio::join!(frames(a, &sub["id"]), frames(b, &other["id"]));
    assert_eq!(one, two);
    assert_eq!(one.first().unwrap(), &json!({"task":first}));
    let changes: Vec<_> = one
        .iter()
        .skip(1)
        .map(|frame| &frame["statusUpdate"])
        .collect();
    for update in &changes {
        assert_eq!(update["taskId"], *task);
        assert_eq!(update["contextId"], LOCAL);
        assert_eq!(update["status"]["message"]["role"], "ROLE_AGENT");
        assert!(
            update["status"]["timestamp"]
                .as_str()
                .unwrap()
                .ends_with('Z')
        );
    }
    let statuses: Vec<_> = changes
        .iter()
        .map(|u| u["status"]["state"].as_str().unwrap())
        .collect();
    assert_eq!(
        statuses,
        [
            "TASK_STATE_INPUT_REQUIRED",
            "TASK_STATE_WORKING",
            "TASK_STATE_WORKING",
            "TASK_STATE_COMPLETED"
        ]
    );
    assert_eq!(
        changes[2]["status"]["message"]["parts"][0]["text"],
        "Running the check"
    );
    let completed = reply(&orb, &get).await["result"].clone();
    assert_eq!(completed["status"], changes.last().unwrap()["status"]);
    assert_eq!(reply(&orb, &sub).await["error"]["code"], -32004);
    directed["message"]["messageId"] = json!("late-new-message");
    assert_eq!(
        reply(&orb, &call(json!(1), "SendMessage", directed)).await["error"]["code"],
        -32004
    );
    assert_eq!(reply(&orb, &send).await["result"], receipt);
    orb.run(&["say", "Next turn"]);
    wait_status(&orb, |s| {
        s["turns"].as_array().unwrap().len() == 2 && s["active"].is_null()
    })
    .await;
    orb.stop();
    orb.start();
    assert_eq!(reply(&orb, &get).await["result"], completed);
    assert_eq!(orb.run(&["status"])["turns"].as_array().unwrap().len(), 2);
}

fn sender_at(orb: &Orb, address: std::net::SocketAddr) {
    let mut cfg = config(orb);
    cfg["peer"]["address"] = json!(address.to_string());
    cfg["worker"] = json!([
        "python3",
        "-c",
        r#"
import json, sys
json.load(sys.stdin)
print(json.dumps({"outcome":"wait_for_peer","text":"Requested check","peer_message":"Check the callback"}))
"#
    ]);
    fs::write(&orb.config, cfg.to_string()).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn independent_thread_outboxes_drain_in_order_while_another_receipt_is_stalled() {
    let mut sender = Orb::new();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    sender_at(&sender, listener.local_addr().unwrap());
    sender.start();
    let draft = sender.run(&[
        "park",
        "Unsent",
        "--session",
        "devbox/s",
        "--name",
        "Second",
    ]);
    let second = format!("devbox/{}", draft["thread_id"].as_str().unwrap());
    sender.stop();
    // Pre-existing queues let this transport test run independently of the pairing UI.
    let path = sender.dir.join("state.json");
    let mut catalog: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let outgoing = |from: &str, text: &str| json!({"id":Uuid::new_v4(),"from":from,"to":PEER,"text":text,"hops":1});
    let stalled = outgoing(LOCAL, "Hold receipt");
    let a = outgoing(&second, "First");
    let b = outgoing(&second, "Second");
    catalog["threads"][LOCAL]["outbox"] = json!([stalled]);
    catalog["threads"][&second]["peer"] = json!(PEER);
    catalog["threads"][&second]["outbox"] = json!([a, b]);
    fs::write(path, catalog.to_string()).unwrap();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let app = Router::new().route(
        "/peer/messages",
        post(move |Json(msg): Json<Value>| {
            let tx = tx.clone();
            async move {
                tx.send(msg.clone()).unwrap();
                if msg["from"] == LOCAL {
                    std::future::pending::<()>().await;
                }
                Json(json!({"id":msg["id"],"recipient":msg["to"]}))
            }
        }),
    );
    let proxy = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    sender.start();
    let mut received = Vec::new();
    for _ in 0..3 {
        received.push(
            timeout(Duration::from_secs(3), rx.recv())
                .await
                .unwrap()
                .unwrap(),
        );
    }
    assert!(received.contains(&stalled));
    received.retain(|msg| msg["from"] == second);
    assert_eq!(received, vec![a, b]);
    assert_eq!(sender.run(&["status"])["outbox"], json!([stalled]));
    timeout(Duration::from_secs(3), async {
        while sender.run(&["--thread", &second, "status"])["outbox"] != json!([]) {
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .unwrap();
    proxy.abort();
}

struct Attempt {
    stage: usize,
    headers: HeaderMap,
    body: Value,
    receipt: Value,
}

async fn attempt(rx: &mut mpsc::UnboundedReceiver<Attempt>, stage: usize) -> Attempt {
    timeout(Duration::from_secs(6), async {
        loop {
            let next = rx.recv().await.unwrap();
            if next.stage == stage {
                return next;
            }
        }
    })
    .await
    .expect("scripted peer did not receive the expected retry")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dropped_ack_and_invalid_receipts_retry_the_same_delivery_after_both_orbs_restart() {
    let mut sender = Orb::new();
    let mut receiver = Orb::new();
    let mut cfg = config(&receiver);
    cfg["thread"] = json!(PEER);
    cfg["peer"]["thread"] = json!(LOCAL);
    cfg["peer"]["address"] = config(&sender)["listen"].clone();
    fs::write(&receiver.config, cfg.to_string()).unwrap();
    receiver.start();
    receiver.run(&["pause"]);
    let backend = format!("{}/a2a", base(&receiver));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    sender_at(&sender, listener.local_addr().unwrap());
    let (tx, mut rx) = mpsc::unbounded_channel();
    let stage = Arc::new(AtomicUsize::new(0));
    let current = stage.clone();
    let app = Router::new()
        .route(CARD,get(|| async {Json(json!({
            "supportedInterfaces":[
                {"url":"http://127.0.0.1:1/v0","protocolBinding":"JSONRPC","protocolVersion":"0.3"},
                {"url":"http://127.0.0.1:1/peer-rpc","protocolBinding":"JSONRPC","protocolVersion":"1.0"}],
            "capabilities":{"streaming":true}
        }))}))
        .route("/peer-rpc",post(move |headers:HeaderMap,Json(body):Json<Value>| {
            let (backend,tx,stage) = (backend.clone(),tx.clone(),current.load(Ordering::SeqCst));
            async move {
                let response = http().post(backend).bearer_auth(TOKEN).header("A2A-Version","1.0")
                    .json(&body).send().await.unwrap();
                let mut receipt:Value = response.json().await.unwrap();
                tx.send(Attempt {stage, headers,body,receipt:receipt.clone()}).unwrap();
                match stage {
                    0 => {
                        let dropped = futures_util::stream::iter([Err::<String,_>(
                            std::io::Error::new(std::io::ErrorKind::ConnectionReset, "acknowledgment dropped")
                        )]);
                        PeerResponse::new(Body::from_stream(dropped))
                    }
                    1 => {receipt["id"]=json!("another-rpc"); Json(receipt).into_response()}
                    2 => {receipt["result"]["message"]["metadata"]["receiptFor"]=json!("another-delivery"); Json(receipt).into_response()}
                    3 => {receipt["result"]["message"]["metadata"]["from"]=json!("other/thread"); Json(receipt).into_response()}
                    _ => Json(receipt).into_response(),
                }
            }
        }));
    let proxy = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    sender.start();
    sender.run(&["say", "Send a question"]);
    let first = attempt(&mut rx, 0).await;
    assert_eq!(first.headers["authorization"], format!("Bearer {TOKEN}"));
    assert_eq!(first.headers["a2a-version"], "1.0");
    assert_eq!(first.body["jsonrpc"], "2.0");
    assert_eq!(first.body["method"], "SendMessage");
    let msg = &first.body["params"]["message"];
    let id = msg["messageId"].as_str().unwrap();
    assert!(Uuid::parse_str(id).is_ok());
    assert_eq!(
        msg,
        &json!({"messageId":id,"role":"ROLE_USER","contextId":PEER,
        "parts":[{"text":"Check the callback"}],"metadata":{"from":LOCAL,"to":PEER,"hops":1}})
    );
    assert_eq!(
        first.body["params"]["configuration"]["returnImmediately"],
        true
    );
    assert_eq!(
        first.receipt["result"]["message"]["metadata"]["receiptFor"],
        id
    );
    let queued = wait_status(&sender, |s| s["delivery_error"].is_string()).await["outbox"].clone();
    assert_eq!(queued[0]["id"], id);
    let committed: Value =
        serde_json::from_slice(&fs::read(receiver.dir.join("state.json")).unwrap()).unwrap();
    assert_eq!(committed["threads"][PEER]["seen"], json!([id]));
    assert_eq!(
        committed["threads"][PEER]["inbox"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    sender.stop();
    receiver.stop();
    receiver.start();
    stage.store(1, Ordering::SeqCst);
    sender.start();
    for mode in 1..=4 {
        let next = attempt(&mut rx, mode).await;
        assert_eq!(next.body["params"], first.body["params"]);
        assert_ne!(next.body["id"], first.body["id"]);
        assert_eq!(next.receipt["result"], first.receipt["result"]);
        if mode < 4 {
            let error = if mode == 1 {
                "mismatched A2A RPC response"
            } else {
                "different A2A delivery receipt"
            };
            let state = wait_status(&sender, |s| {
                s["delivery_error"]
                    .as_str()
                    .is_some_and(|e| e.contains(error))
            })
            .await;
            assert_eq!(state["outbox"], queued);
            stage.store(mode + 1, Ordering::SeqCst);
        }
    }
    let final_sender = wait_status(&sender, |s| s["outbox"] == json!([])).await;
    assert!(final_sender["delivery_error"].is_null());
    assert_eq!(
        final_sender["history"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["kind"] == "peer_delivered")
            .count(),
        1
    );
    let final_receiver = receiver.run(&["status"]);
    assert_eq!(final_receiver["seen"], json!([id]));
    assert_eq!(final_receiver["inbox"], committed["threads"][PEER]["inbox"]);
    assert_eq!(
        final_receiver["history"],
        committed["threads"][PEER]["history"]
    );
    proxy.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_missing_discovery_selects_the_prototype_endpoint() {
    let mut sender = Orb::new();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    sender_at(&sender, listener.local_addr().unwrap());
    let (tx, mut rx) = mpsc::unbounded_channel();
    let stage = Arc::new(AtomicUsize::new(0));
    let current = stage.clone();
    let app = Router::new()
        .route(
            CARD,
            get(move || {
                let mode = current.load(Ordering::SeqCst);
                async move {
                    match mode {
                        0 => Json(json!({"supportedInterfaces":[]})).into_response(),
                        1 => StatusCode::UNAUTHORIZED.into_response(),
                        _ => StatusCode::NOT_FOUND.into_response(),
                    }
                }
            }),
        )
        .route(
            "/peer/messages",
            post(move |headers: HeaderMap, Json(msg): Json<Value>| {
                tx.send((headers, msg.clone())).unwrap();
                async move { Json(json!({"id":msg["id"],"recipient":msg["to"]})) }
            }),
        );
    let proxy = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    sender.start();
    sender.run(&[
        "autopilot",
        "Send a question",
        "--every",
        "60",
        "--turns",
        "2",
    ]);
    let before = wait_status(&sender, |s| {
        s["delivery_error"]
            .as_str()
            .is_some_and(|e| e.contains("JSONRPC interface"))
    })
    .await;
    stage.store(1, Ordering::SeqCst);
    wait_status(&sender, |s| {
        s["delivery_error"]
            .as_str()
            .is_some_and(|e| e.contains("401"))
    })
    .await;
    assert!(rx.try_recv().is_err());
    stage.store(2, Ordering::SeqCst);
    let (headers, msg) = timeout(Duration::from_secs(5), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(headers["authorization"], format!("Bearer {TOKEN}"));
    let queued = &before["outbox"][0];
    assert_eq!(
        msg,
        json!({"id":queued["id"],"from":LOCAL,"to":PEER,"hops":1,"text":"Check the callback"})
    );
    wait_status(&sender, |s| s["outbox"] == json!([])).await;
    proxy.abort();
}

#[tokio::test]
async fn configured_peers_follow_activity_and_recover_completion_without_host_tree_links() {
    let mut worker = Orb::new();
    let mut observer = Orb::new();
    let mut sender = config(&worker);
    let mut receiver = config(&observer);
    sender["worker"] = json!(["python3", "-c", STATUS_WORKER, worker.dir]);
    sender["peer"]["address"] = receiver["listen"].clone();
    receiver["thread"] = json!(PEER);
    receiver["peer"]["thread"] = json!(LOCAL);
    receiver["peer"]["address"] = sender["listen"].clone();
    fs::write(&worker.config, sender.to_string()).unwrap();
    fs::write(&observer.config, receiver.to_string()).unwrap();
    worker.start();
    observer.start();
    worker.run(&["say", "Inspect"]);
    let started = wait_status(&observer, |s| {
        s["teammate_status"][LOCAL]["activity"] == "Reading fixture"
    })
    .await;
    let id = started["teammate_status"][LOCAL]["task_id"].clone();
    observer.stop();
    fs::write(worker.dir.join("ask"), "").unwrap();
    fs::write(worker.dir.join("finish"), "").unwrap();
    wait_status(&worker, |s| s["summary"]["status"] == "turn_finished").await;
    observer.start();
    let finished = wait_status(&observer, |s| {
        s["teammate_status"][LOCAL]["state"] == "TASK_STATE_COMPLETED"
    })
    .await;
    assert_eq!(finished["teammate_status"][LOCAL]["task_id"], id);
    assert_eq!(finished["turns"], json!([]));
}
