mod common;

use common::{Orb, port};
use serde_json::{Value, json};
use std::{
    fs,
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

#[test]
fn empty_sessions_keep_their_identity_when_threads_join_after_restart() {
    let mut orb = Orb::new();
    orb.start();
    for host in ["buildbox", "devbox"] {
        let key = format!("{host}/oauth");
        let created = orb.run(&["create-session", &key, "Callbacks"]);
        assert_eq!(created["session_host"], host);
        assert_eq!(created["session_id"], "oauth");
    }
    orb.run(&["rename-session", "buildbox/oauth", "Auth"]);
    orb.run(&["create-session", "devbox/manual", "Callbacks"]);
    orb.stop();
    let path = orb.dir.join("state.json");
    let mut previous: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    previous["version"] = json!(6);
    previous["native_sessions"] = json!({
        "devbox/oauth": {"socket": "/retired/tmux.sock", "pid": 42, "handle": "$0"},
        "devbox/default": {"socket": "/retired/tmux.sock", "pid": 42, "handle": "$1"}
    });
    fs::write(&path, previous.to_string()).unwrap();
    orb.start();
    let upgraded: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    assert_eq!(upgraded["version"], 9);
    assert!(upgraded.get("native_sessions").is_none());
    assert!(upgraded.get("pending_tmux_imports").is_none());
    assert_eq!(orb.run(&["list-sessions"]).as_array().unwrap().len(), 3);
    assert_eq!(
        orb.run(&["list-sessions", "--all"])
            .as_array()
            .unwrap()
            .len(),
        4
    );
    assert_eq!(orb.run(&["session", "devbox/oauth"])["archived"], true);
    assert_eq!(orb.run(&["session", "devbox/default"])["archived"], false);
    assert_eq!(orb.run(&["session", "devbox/manual"])["archived"], false);
    assert_eq!(
        orb.run(&["session", "buildbox/oauth"])["session_name"],
        "Auth"
    );
    assert_eq!(
        orb.run(&["session", "devbox/oauth"])["session_name"],
        "Callbacks"
    );
    assert_eq!(orb.run(&["list"]).as_array().unwrap().len(), 1);

    let member = orb.run(&[
        "park",
        "Saved idea",
        "--session",
        "buildbox/oauth",
        "--name",
        "Callback",
    ]);
    assert_eq!(member["session_name"], "Auth");
    let thread = format!("devbox/{}", member["thread_id"].as_str().unwrap());
    orb.run(&["rename-session", "buildbox/oauth", "Sign-in"]);
    orb.run(&["restore-session", "devbox/oauth"]);
    orb.stop();
    orb.start();
    assert_eq!(orb.run(&["session", "devbox/oauth"])["archived"], false);
    let saved = orb.run(&["--thread", &thread, "status"]);
    assert_eq!(saved["draft"], "Saved idea");
    assert_eq!(saved["summary"]["session_name"], "Sign-in");
    assert_eq!(
        orb.run(&["session", "devbox/oauth"])["session_name"],
        "Callbacks"
    );
    assert_eq!(orb.run(&["status"])["thread"], "devbox/default");
    assert!(!orb.dir.join("launches").exists());
}

fn rejected_start(config: &Path) -> String {
    let mut child = Command::new(env!("CARGO_BIN_EXE_orbmux"))
        .arg("-c")
        .arg(config)
        .arg("serve")
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let until = Instant::now() + Duration::from_secs(3);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= until {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("unexpectedly started an orb");
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    let result = child.wait_with_output().unwrap();
    assert!(!result.status.success());
    String::from_utf8(result.stderr).unwrap()
}

#[test]
fn migrates_the_locked_prototype_once_and_retries_failed_commits() {
    let mut orb = Orb::new();
    let message_id = "f25818be-9257-48fe-beb2-32a262d71697";
    let pilot_id = "caf5c225-1b95-432f-8f43-240c05b81982";
    let input = json!({"source":"peer","text":"Keep this receipt","hops":1});
    let legacy = json!({
        "thread":"devbox/default", "peer":"buildbox/peer", "paused":true, "needs_you":null,
        "pilot":{"id":pilot_id,"goal":"Check fixtures","directive":"","turns_left":3,"every_seconds":10,"next_at":100},
        "active":{"input":{"source":"user","text":"Unfinished work","hops":0},"pilot_id":pilot_id},
        "waiting_for_peer":false,"inbox":[input],
        "outbox":[{"id":message_id,"from":"devbox/default","to":"buildbox/peer","text":"Pending delivery","hops":2}],
        "delivery_error":"Link offline","seen":[message_id],
        "history":[{"at":50,"kind":"user_turn","text":"Unfinished work"}]
    });
    let path = orb.dir.join("state.json");
    let temp = orb.dir.join("state.json.tmp");
    fs::write(&path, legacy.to_string()).unwrap();
    fs::create_dir(&temp).unwrap();
    rejected_start(&orb.config);
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(&path).unwrap()).unwrap(),
        legacy
    );
    fs::remove_dir(&temp).unwrap();
    orb.start();
    let status = orb.run(&["status"]);
    assert_eq!(status["status_label"], "Interrupted");
    assert_eq!(status["summary"]["execution_host"], "devbox");
    assert_eq!(status["summary"]["thread_id"], "default");
    assert_eq!(status["peer"], "buildbox/peer");
    assert_eq!(status["pilot"]["id"], pilot_id);
    assert_eq!(status["pilot"]["turns_left"], 3);
    assert_eq!(status["inbox"], legacy["inbox"]);
    assert_eq!(status["outbox"], legacy["outbox"]);
    assert_eq!(status["seen"], legacy["seen"]);
    assert_eq!(status["history"][0]["text"], "Unfinished work");
    assert!(status["active"].is_null());
    assert_eq!(status["turns"][0]["input"], legacy["active"]["input"]);
    assert_eq!(status["turns"][0]["pilot_id"], pilot_id);
    assert_eq!(status["needs_you"]["reason"], "interrupted");

    // Use another port so it is the directory lock that denies the second writer.
    let second_config = orb.dir.join("second.json");
    let mut config: Value = serde_json::from_slice(&fs::read(&orb.config).unwrap()).unwrap();
    config["listen"] = json!(format!("127.0.0.1:{}", port()));
    fs::write(&second_config, config.to_string()).unwrap();
    assert!(rejected_start(&second_config).contains("already own"));

    fs::create_dir(&temp).unwrap();
    assert!(
        !orb.command()
            .args(["rename-thread", "Retried name"])
            .output()
            .unwrap()
            .status
            .success()
    );
    assert_eq!(orb.run(&["status"])["summary"]["thread_name"], "default");
    fs::remove_dir(&temp).unwrap();
    orb.run(&["rename-thread", "Retried name"]);
    orb.stop();
    orb.start();
    let reopened = orb.run(&["status"]);
    assert_eq!(reopened["summary"]["thread_name"], "Retried name");
    assert_eq!(reopened["history"], status["history"]);
    assert_eq!(reopened["turns"], status["turns"]);
    assert_eq!(reopened["outbox"], legacy["outbox"]);
    assert!(!orb.dir.join("launches").exists());
}

#[test]
fn a_member_thread_cannot_replace_the_configured_default_on_restart() {
    let mut orb = Orb::new();
    orb.start();
    let member = orb.run(&[
        "park",
        "Keep this draft",
        "--session",
        "buildbox/s1",
        "--name",
        "Default",
    ]);
    orb.stop();
    let path = orb.dir.join("state.json");
    let original = fs::read(&path).unwrap();
    let mut config: Value = serde_json::from_slice(&fs::read(&orb.config).unwrap()).unwrap();
    config["thread"] = json!(format!("devbox/{}", member["thread_id"].as_str().unwrap()));
    config.as_object_mut().unwrap().remove("peer");
    fs::write(&orb.config, config.to_string()).unwrap();
    rejected_start(&orb.config);
    assert_eq!(fs::read(path).unwrap(), original);
}

#[test]
fn unreadable_catalogs_leave_the_original_file_available_for_recovery() {
    let mut orb = Orb::new();
    orb.start();
    orb.stop();
    let path = orb.dir.join("state.json");
    let original = fs::read(&path).unwrap();
    let catalog: Value = serde_json::from_slice(&original).unwrap();
    let mut future = catalog.clone();
    future["version"] = json!(999);
    let mut bad_key = catalog.clone();
    bad_key["threads"]["devbox/default"]["thread"] = json!("other/default");
    let mut bad_session = catalog;
    bad_session["sessions"] = json!({});

    for bytes in [
        original[..original.len() / 2].to_vec(),
        serde_json::to_vec(&future).unwrap(),
        serde_json::to_vec(&bad_key).unwrap(),
        serde_json::to_vec(&bad_session).unwrap(),
    ] {
        fs::write(&path, &bytes).unwrap();
        assert!(rejected_start(&orb.config).contains("reading saved threads"));
        assert_eq!(fs::read(&path).unwrap(), bytes);
    }
    fs::write(&path, &original).unwrap();
    orb.start();
    assert_eq!(orb.run(&["status"])["thread"], "devbox/default");
    assert_eq!(fs::read(&path).unwrap(), original);
}

#[test]
fn identical_thread_ids_and_titles_on_two_execution_hosts_stay_distinct() {
    let mut dev = Orb::new();
    let mut build = Orb::new();
    let mut config: Value = serde_json::from_slice(&fs::read(&build.config).unwrap()).unwrap();
    config["thread"] = json!("buildbox/default");
    config.as_object_mut().unwrap().remove("peer");
    fs::write(&build.config, config.to_string()).unwrap();
    dev.start();
    build.start();
    for orb in [&dev, &build] {
        orb.run(&["rename-thread", "Callback"]);
    }
    assert!(
        !dev.command()
            .args(["--thread", "buildbox/default", "rename-thread", "Remote"])
            .output()
            .unwrap()
            .status
            .success()
    );
    build.run(&["--thread", "buildbox/default", "rename-thread", "Remote"]);
    assert_eq!(dev.run(&["status"])["summary"]["thread_name"], "Callback");
    assert_eq!(build.run(&["status"])["summary"]["thread_name"], "Remote");
    assert_eq!(dev.run(&["list"])[0]["execution_host"], "devbox");
    assert_eq!(build.run(&["list"])[0]["execution_host"], "buildbox");
}

#[test]
fn migrating_a_structured_single_thread_keeps_the_submitted_result_and_session() {
    let mut orb = Orb::new();
    let result_id = "e50b767e-8722-405f-8bde-437a71eef5cb";
    let context = json!({
        "session_host":"buildbox","session_id":"s1","session_name":"Authentication",
        "thread_name":"Verify callbacks","directory":orb.dir.join("work")
    });
    let turns = json!([{
        "id":"existing-turn","input":{"source":"user","text":"Verify the change","hops":0},
        "pilot_id":null,"superseded":false,"reply":"All tests passed","requests":[],
        "outcome":{"kind":"completed"},"activity":"Turn finished","activity_at":46,
        "submissions":[{"id":result_id,"key":"worker-report","text":"All tests passed"}]
    }]);
    let history = json!([
        {"at":43,"kind":"user_turn","text":"Verify the change","turn_id":"existing-turn"},
        {"at":46,"kind":"agent","text":"All tests passed","turn_id":"existing-turn"}
    ]);
    let legacy = json!({
        "thread":"devbox/default","peer":"buildbox/peer","context":context,
        "provider":"Codex","provider_thread_id":"provider-thread","paused":false,
        "needs_you":{"reason":"goal_reported","text":"All tests passed"},
        "result_id":result_id,"turns":turns, "readings":{"model":"m","context_used":0},
        "waiting_for_peer":false,"inbox":[],"outbox":[],"seen":[],"history":history
    });
    fs::write(orb.dir.join("state.json"), legacy.to_string()).unwrap();
    for _ in 0..2 {
        orb.start();
        let status = orb.run(&["status"]);
        assert_eq!(status["result_id"], result_id);
        assert_eq!(status["turns"], turns);
        assert_eq!(status["history"], history);
        assert_eq!(status["context"], context);
        assert_eq!(status["summary"]["status"], "ready_for_review");
        assert_eq!(status["summary"]["context_used"], 0);
        assert_eq!(status["provider_thread_id"], "provider-thread");
        orb.stop();
    }
    assert!(!orb.dir.join("launches").exists());
}

async fn check_receipt(request: reqwest::RequestBuilder, id: uuid::Uuid) {
    let response = request.send().await.unwrap().error_for_status().unwrap();
    assert_eq!(
        response.json::<Value>().await.unwrap(),
        json!({"id":id,"recipient":"devbox/default"})
    );
}

#[tokio::test]
async fn peer_receipts_survive_migration_failed_writes_and_concurrent_replays() {
    let mut orb = Orb::new();
    let previous_id = uuid::Uuid::new_v4();
    let previous_input = json!({"source":"peer","text":"Already queued","hops":1});
    let legacy = json!({
        "thread":"devbox/default","peer":"buildbox/peer","paused":true,
        "waiting_for_peer":false,"inbox":[previous_input],"seen":[previous_id],
        "outbox":[],"history":[{"at":50,"kind":"peer_received","text":"Already queued"}]
    });
    let path = orb.dir.join("state.json");
    fs::write(&path, legacy.to_string()).unwrap();
    orb.start();
    let config: Value = serde_json::from_slice(&fs::read(&orb.config).unwrap()).unwrap();
    let url = format!(
        "http://{}/peer/messages",
        config["listen"].as_str().unwrap()
    );
    let client = reqwest::Client::builder()
        .no_proxy()
        .pool_max_idle_per_host(0)
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    let post = |id, text: &str| {
        client
            .post(&url)
            .bearer_auth(config["peer"]["token"].as_str().unwrap())
            .json(
                &json!({"id":id,"from":"buildbox/peer","to":"devbox/default","text":text,"hops":1}),
            )
    };
    let saved = fs::read(&path).unwrap();
    check_receipt(post(previous_id, "Already queued"), previous_id).await;
    assert_eq!(fs::read(&path).unwrap(), saved);

    let ids: Vec<_> = (0..8).map(|_| uuid::Uuid::new_v4()).collect();
    let blocked = orb.dir.join("state.json.tmp");
    fs::create_dir(&blocked).unwrap();
    let refused = post(ids[0], "Replay 0").send().await.unwrap();
    assert_eq!(refused.status(), reqwest::StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(fs::read(&path).unwrap(), saved);
    assert_eq!(orb.run(&["status"])["seen"], json!([previous_id]));
    fs::remove_dir(blocked).unwrap();

    let mut requests = tokio::task::JoinSet::new();
    for (i, id) in ids.iter().copied().enumerate() {
        for _ in 0..3 {
            let request = post(id, &format!("Replay {i}"));
            requests.spawn(check_receipt(request, id));
        }
    }
    while let Some(result) = requests.join_next().await {
        result.unwrap();
    }
    orb.stop();
    orb.start();
    let reopened = orb.run(&["status"]);
    assert_eq!(reopened["inbox"][0], previous_input);
    for field in ["seen", "history", "inbox"] {
        assert_eq!(
            reopened[field].as_array().unwrap().len(),
            ids.len() + 1,
            "{field}"
        );
    }
    for (i, id) in ids.iter().copied().enumerate() {
        let text = format!("Replay {i}");
        assert!(reopened["seen"].as_array().unwrap().contains(&json!(id)));
        assert!(
            reopened["inbox"]
                .as_array()
                .unwrap()
                .contains(&json!({"source":"peer","text":text,"hops":1}))
        );
        check_receipt(post(id, &text), id).await;
    }
    assert_eq!(orb.run(&["status"]), reopened);
    assert!(!orb.dir.join("launches").exists());
}

#[test]
fn a_migrated_outbox_replays_the_same_id_when_receipt_storage_fails() {
    let mut dev = Orb::new();
    let mut build = Orb::new();
    let mut dev_config: Value = serde_json::from_slice(&fs::read(&dev.config).unwrap()).unwrap();
    let mut build_config: Value =
        serde_json::from_slice(&fs::read(&build.config).unwrap()).unwrap();
    dev_config["peer"]["address"] = build_config["listen"].clone();
    build_config["thread"] = json!("buildbox/peer");
    build_config["peer"]["address"] = dev_config["listen"].clone();
    build_config["peer"]["thread"] = dev_config["thread"].clone();
    fs::write(&dev.config, dev_config.to_string()).unwrap();
    fs::write(&build.config, build_config.to_string()).unwrap();

    let id = uuid::Uuid::new_v4();
    let message = json!({
        "id":id,"from":"devbox/default","to":"buildbox/peer","text":"Run callback tests","hops":1
    });
    let mut legacy = json!({
        "thread":"devbox/default","peer":"buildbox/peer","paused":true,
        "waiting_for_peer":false,"inbox":[],"outbox":[message],"seen":[],"history":[]
    });
    fs::write(dev.dir.join("state.json"), legacy.to_string()).unwrap();
    legacy["thread"] = build_config["thread"].clone();
    legacy["peer"] = dev_config["thread"].clone();
    legacy["outbox"] = json!([]);
    fs::write(build.dir.join("state.json"), legacy.to_string()).unwrap();

    dev.start();
    let deadline = Instant::now() + Duration::from_secs(6);
    while dev.run(&["status"])["delivery_error"].is_null() {
        assert!(
            Instant::now() < deadline,
            "sender did not observe its offline peer"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
    let blocked = dev.dir.join("state.json.tmp");
    fs::create_dir(&blocked).unwrap();
    build.start();
    let deadline = Instant::now() + Duration::from_secs(6);
    while build.run(&["status"])["seen"] != json!([id])
        || !fs::read_to_string(dev.dir.join("orb.log"))
            .unwrap()
            .contains("saving peer receipt")
    {
        assert!(
            Instant::now() < deadline,
            "first receipt did not reach the blocked sender"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
    assert_eq!(dev.run(&["status"])["outbox"], json!([message]));
    dev.stop();
    build.stop();
    fs::remove_dir(blocked).unwrap();
    build.start();
    dev.start();

    let deadline = Instant::now() + Duration::from_secs(6);
    while dev.run(&["status"])["outbox"] != json!([]) {
        assert!(
            Instant::now() < deadline,
            "sender did not commit the recovered receipt"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
    dev.stop();
    dev.start();
    let sender = dev.run(&["status"]);
    assert_eq!(sender["outbox"], json!([]));
    assert!(sender["delivery_error"].is_null());
    assert_eq!(sender["history"].as_array().unwrap().len(), 1);
    assert_eq!(sender["history"][0]["kind"], "peer_delivered");
    assert!(
        sender["history"][0]["text"]
            .as_str()
            .unwrap()
            .contains(&id.to_string())
    );
    let receiver = build.run(&["status"]);
    assert_eq!(receiver["seen"], json!([id]));
    assert_eq!(
        receiver["inbox"],
        json!([{"source":"peer","text":message["text"],"hops":1}])
    );
    assert_eq!(receiver["history"].as_array().unwrap().len(), 1);
    assert!(!build.dir.join("launches").exists());
}
