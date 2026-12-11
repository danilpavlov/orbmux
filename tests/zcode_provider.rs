mod common;

use common::Orb;
use serde_json::{Value, json};
use std::{
    env, fs,
    os::unix::fs::PermissionsExt,
    thread::sleep,
    time::{Duration, Instant},
};

fn orb(native: bool) -> Orb {
    let mut orb = Orb::new();
    let executable = orb.dir.join("zcode");
    fs::write(&executable, include_bytes!("fixtures/zcode.py")).unwrap();
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
    let mut config: Value = serde_json::from_slice(&fs::read(&orb.config).unwrap()).unwrap();
    config.as_object_mut().unwrap().remove("peer");
    config["provider"] = json!("zcode");
    if native {
        config["worker"] = json!([executable, "app-server", "--stdio"]);
    } else {
        config.as_object_mut().unwrap().remove("worker");
    }
    fs::write(&orb.config, config.to_string()).unwrap();
    if native {
        orb.start();
    } else {
        let mut server = orb.command();
        let path = env::var_os("PATH").unwrap();
        server.env(
            "PATH",
            env::join_paths(std::iter::once(orb.dir.clone()).chain(env::split_paths(&path)))
                .unwrap(),
        );
        orb.start_command(server);
    }
    orb
}

fn wait(orb: &Orb, ready: impl Fn(&Value) -> bool) -> Value {
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let state = orb.run(&["status"]);
        if ready(&state) {
            return state;
        }
        assert!(Instant::now() < deadline, "last ZCode state: {state}");
        sleep(Duration::from_millis(20));
    }
}

fn finished(orb: &Orb, n: usize) -> Value {
    wait(orb, |s| {
        s["turns"].as_array().unwrap().len() == n && s["active"].is_null()
    })
}

#[test]
fn standalone_streams_slash_text_resumes_and_preserves_partial_failure() {
    let orb = orb(false);
    orb.run(&["say", "/logout"]);
    let first = finished(&orb, 1);
    assert_eq!(first["provider_thread_id"], "zc-fixture");
    assert_eq!(first["summary"]["provider"], "ZCode");
    assert_eq!(first["summary"]["model"], "test/glm");
    assert_eq!(first["summary"]["context_used"], 4);
    assert_eq!(first["turns"][0]["reply"], "Partial answer");
    orb.run(&["say", "Crash"]);
    let second = finished(&orb, 2);
    assert_eq!(second["summary"]["status"], "failed");
    assert_eq!(second["turns"][1]["reply"], "Partial");
    assert!(
        second["summary"]["activity"]
            .as_str()
            .unwrap()
            .contains("local test provider failed")
    );
    let calls = fs::read_to_string(orb.dir.join("work/zcode-calls")).unwrap();
    let records: Vec<Value> = calls
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert!(records[0]["prompt"].as_str().unwrap().ends_with("/logout"));
    assert!(records[0]["resume"].is_null());
    assert_eq!(records[1]["resume"], "zc-fixture");
}

#[test]
fn standalone_refuses_a_mismatched_session_and_reports_unsupported_model_before_launch() {
    let first_orb = orb(false);
    first_orb.run(&["say", "Start"]);
    finished(&first_orb, 1);
    first_orb.run(&["say", "Mismatch"]);
    let mismatch = finished(&first_orb, 2);
    assert_eq!(mismatch["provider_thread_id"], "zc-fixture");
    assert_eq!(mismatch["turns"][1]["reply"], "");
    assert!(
        mismatch["summary"]["activity"]
            .as_str()
            .unwrap()
            .contains("different session")
    );

    let second_orb = orb(false);
    let command = second_orb
        .command()
        .args([
            "configure-provider",
            "--provider",
            "zcode",
            "--model",
            "custom",
        ])
        .output()
        .unwrap();
    assert!(!command.status.success());
    assert!(
        String::from_utf8_lossy(&command.stderr).contains("ZCode"),
        "{}",
        String::from_utf8_lossy(&command.stderr)
    );
    assert!(!second_orb.dir.join("work/zcode-calls").exists());
    second_orb.run(&["say", "Start"]);
    assert_eq!(
        finished(&second_orb, 1)["turns"][0]["reply"],
        "Partial answer"
    );
}

#[test]
fn native_app_server_selects_model_routes_decisions_and_resumes_its_session() {
    let orb = orb(true);
    orb.run(&[
        "configure-provider",
        "--provider",
        "zcode",
        "--model",
        "test/selected",
    ]);
    orb.run(&["say", "Hello"]);
    let waiting = wait(&orb, |s| s["summary"]["pending_request"]["id"] == "7");
    assert_eq!(waiting["turns"][0]["reply"], "Partial");
    assert_eq!(waiting["summary"]["model"], "test/selected");
    let turn = waiting["active"]["id"].as_str().unwrap();
    orb.run(&["approve", turn, r#""7""#]);
    wait(&orb, |s| s["summary"]["pending_request"]["id"] == 7);
    orb.run(&["answer", turn, "7", "unit"]);
    let result = finished(&orb, 1);
    assert_eq!(result["turns"][0]["reply"], "Partial answer");
    assert_eq!(result["summary"]["status"], "turn_finished");
    assert_eq!(result["summary"]["effort"], "high");
    assert_eq!(result["summary"]["context_limit"], 700);
    assert_eq!(result["summary"]["context_used"], 17);
    orb.run(&["say", "Fail"]);
    let failed = finished(&orb, 2);
    assert_eq!(
        failed["turns"][1]["outcome"]["error"]["code"],
        "native_error"
    );
    assert_eq!(failed["turns"][1]["reply"], "Partial");
    assert_eq!(
        fs::read_to_string(orb.dir.join("work/zcode-calls")).unwrap(),
        "\"session/create\"\n\"session/resume\"\n"
    );
}
