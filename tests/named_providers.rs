mod common;

use common::Orb;
use serde_json::{Value, json};
use std::{
    env, fs,
    os::unix::fs::PermissionsExt,
    path::Path,
    thread::sleep,
    time::{Duration, Instant},
};

const ACP_FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/acp_stdio.py");

fn finished(orb: &Orb, thread: &str, count: usize, status: &str) -> Value {
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let state = orb.run(&["--thread", thread, "status"]);
        if state["turns"].as_array().unwrap().len() == count && state["active"].is_null() {
            assert_eq!(state["summary"]["status"], status, "{state}");
            return state;
        }
        assert!(Instant::now() < deadline, "{state}");
        sleep(Duration::from_millis(25));
    }
}

fn install_launcher(bin: &Path, name: &str, args: &[&str]) {
    let path = bin.join(name);
    let args = serde_json::to_string(args).unwrap();
    let script = format!(
        r#"#!/usr/bin/env python3
import os, sys
assert sys.argv[1:] == {args}, sys.argv
agent = os.path.basename(sys.argv[0])
if agent == "muse":
    assert os.environ["MUSE_EXPERIMENTAL_ACP"] == "on"
mode = {{"grok": "grok-key", "agy": "agy-key"}}.get(agent, "smoke")
os.execvp("python3", ["python3", "-B", os.environ["ORBMUX_TEST_ACP"], mode])
"#
    );
    fs::write(&path, script).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn each_acp_provider_launches_from_its_draft_and_resumes_after_restart() {
    let cases: &[(&str, &str, &str, &[&str])] = &[
        ("opencode", "OpenCode", "opencode", &["acp"]),
        ("grok", "Grok", "grok", &["agent", "stdio"]),
        ("muse", "Muse", "muse", &["acp"]),
        (
            "deepseek-harness",
            "DeepSeek Harness",
            "dsh",
            &["--profile", "acp"],
        ),
        ("qwen-code", "Qwen Code", "qwen", &["--acp"]),
        ("antigravity", "Antigravity", "agy", &["acp"]),
        ("hermes-agent", "Hermes Agent", "hermes", &["acp"]),
        ("mimo-code", "MiMo Code", "mimo", &["acp"]),
    ];
    let mut orb = Orb::new();
    let bin = orb.dir.join("bin");
    fs::create_dir(&bin).unwrap();
    for &(_, _, name, args) in cases {
        install_launcher(&bin, name, args);
    }
    let path = env::join_paths(
        std::iter::once(bin).chain(env::split_paths(&env::var_os("PATH").unwrap())),
    )
    .unwrap();
    let start = |orb: &mut Orb| {
        let mut command = orb.command();
        command
            .env("PATH", &path)
            .env("ORBMUX_TEST_ACP", ACP_FIXTURE)
            .env("XAI_API_KEY", "fixture-key")
            .env("GEMINI_API_KEY", "fixture-key");
        orb.start_command(command);
    };
    start(&mut orb);
    let mut saved = Vec::new();
    for &(id, label, _, _) in cases {
        let prompt = format!("First turn for {label}");
        let row = orb.run(&[
            "park",
            &prompt,
            "--session",
            "devbox/default",
            "--name",
            label,
            "--provider",
            id,
        ]);
        let key = format!("devbox/{}", row["thread_id"].as_str().unwrap());
        orb.run(&["--thread", &key, "send"]);
        let state = finished(&orb, &key, 1, "turn_finished");
        assert_eq!(state["provider_adapter"], id);
        assert_eq!(state["summary"]["provider"], label);
        assert!(
            state["turns"][0]["reply"]
                .as_str()
                .unwrap()
                .contains(&prompt)
        );
        saved.push((
            key,
            state["provider_thread_id"].as_str().unwrap().to_owned(),
        ));
    }
    orb.stop();
    start(&mut orb);
    for (key, session_id) in saved {
        orb.run(&["--thread", &key, "say", "Follow-up from the reader"]);
        let state = finished(&orb, &key, 2, "turn_finished");
        assert_eq!(state["provider_thread_id"], session_id);
        assert!(
            state["turns"][1]["reply"]
                .as_str()
                .unwrap()
                .contains("Follow-up from the reader")
        );
    }
}

#[test]
fn missing_configured_launcher_fails_the_selected_providers_turn() {
    let mut orb = Orb::new();
    let mut config: Value = serde_json::from_slice(&fs::read(&orb.config).unwrap()).unwrap();
    config["provider"] = json!("muse");
    config["worker"] = json!([orb.dir.join("missing-muse"), "acp"]);
    fs::write(&orb.config, config.to_string()).unwrap();
    orb.start();
    orb.run(&["say", "Hello"]);
    let state = finished(&orb, "devbox/default", 1, "failed");
    assert_eq!(state["summary"]["provider"], "Muse");
    assert!(
        state["turns"][0]["outcome"]["error"]
            .as_str()
            .unwrap()
            .contains("missing-muse")
    );
    assert!(state["provider_thread_id"].is_null());
}
