mod common;
#[path = "common/tmux.rs"]
mod tmux;

use common::Orb;
use serde_json::{Value, json};
use std::{
    fs,
    thread::sleep,
    time::{Duration, Instant},
};
use tmux::Tmux;

impl Tmux {
    fn for_orb(orb: &Orb) -> Self {
        let tm = Self(orb.dir.join("test.sock"));
        tm.run(&[
            "-f",
            "/dev/null",
            "new-session",
            "-d",
            "-x",
            "100",
            "-y",
            "32",
            "-s",
            "editor",
            "/bin/sh",
        ]);
        tm
    }

    fn type_text(&self, pane: &str, text: &str) {
        self.run(&["send-keys", "-t", pane, "-l", text]);
    }

    fn capture(&self, pane: &str) -> String {
        self.run(&["capture-pane", "-p", "-t", pane])
    }

    fn close(&self, pane: &str) {
        self.keys(pane, &["q"]);
        let deadline = Instant::now() + Duration::from_secs(4);
        while self
            .run(&["list-panes", "-a", "-F", "#{pane_id}"])
            .lines()
            .any(|p| p == pane)
        {
            assert!(Instant::now() < deadline, "dashboard {pane} did not close");
            sleep(Duration::from_millis(20));
        }
    }
}

fn codex_fixture() -> Orb {
    let orb = Orb::new();
    let mut config: Value = serde_json::from_slice(&fs::read(&orb.config).unwrap()).unwrap();
    config["provider"] = json!("codex");
    config["worker"] = json!([
        "python3",
        concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/codex_stdio.py")
    ]);
    fs::write(&orb.config, config.to_string()).unwrap();
    orb
}

fn scripted_orb() -> Orb {
    let mut orb = codex_fixture();
    orb.start();
    orb
}

#[test]
fn a_direct_reader_can_jump_to_nine_and_reach_the_next_thread_with_arrows() {
    let mut orb = Orb::new();
    orb.start();
    for i in 0..10 {
        orb.run(&[
            "park",
            &format!("Prompt number {i}"),
            "--session",
            "devbox/default",
            "--name",
            &format!("Draft {i}"),
        ]);
    }
    let tm = Tmux::for_orb(&orb);
    tm.run(&["set", "-g", "@orbmux-bound-sessions", "8"]);
    let pane = tm.dashboard(&orb, &["--thread", "devbox/default"]);
    tm.shows(&pane, "Write a prompt");
    tm.keys(&pane, &["C-b", "9"]);
    tm.shows(&pane, "Prompt number 9");
    tm.keys(&pane, &["Escape"]);
    tm.shows(&pane, "[9] Draft 9");
    tm.keys(&pane, &["Down", "Enter"]);
    tm.shows(&pane, "Write a prompt");
    tm.keys(&pane, &["C-b", "8"]);
    tm.shows(&pane, "Active sessions");
    tm.keys(&pane, &["0"]);
    tm.shows(&pane, "Esc sessions");
    tm.keys(&pane, &["8"]);
    tm.shows(&pane, "Prompt number 8");
}

fn thread_key(orb: &Orb, name: &str) -> String {
    let rows = orb.run(&["list"]);
    let mut matches = rows
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["thread_name"] == name);
    let row = matches.next().expect("the new thread should be listed");
    assert!(
        matches.next().is_none(),
        "created more than one thread for {name}"
    );
    format!(
        "{}/{}",
        row["execution_host"].as_str().unwrap(),
        row["thread_id"].as_str().unwrap()
    )
}

#[test]
fn prefix_comma_renames_the_thread_and_preserves_the_reply_being_edited() {
    let mut orb = Orb::new();
    orb.start();
    let tm = Tmux::for_orb(&orb);
    tm.run(&["set", "-g", "prefix2", "C-g"]);
    let pane = tm.dashboard(&orb, &["--thread", "devbox/default"]);
    tm.shows(&pane, "Write a prompt");
    tm.keys(&pane, &["i"]);
    tm.type_text(&pane, "keep, this reply");
    tm.keys(&pane, &["C-g", ","]);
    tm.shows(&pane, "Rename thread");
    tm.shows(&pane, "› default");
    tm.keys(&pane, &["C-u", "cancelled", "Escape"]);
    tm.shows(&pane, "› keep, this reply");
    assert_eq!(orb.run(&["status"])["summary"]["thread_name"], "default");

    tm.keys(&pane, &["C-b"]);
    tm.shows(&pane, "[0] default");
    tm.keys(&pane, &[",", "C-u", "Enter"]);
    tm.shows(&pane, "text must contain");
    tm.type_text(&pane, "API, v2");
    tm.keys(&pane, &["Enter"]);
    tm.shows(&pane, "API, v2 / default");
    tm.shows(&pane, "› keep, this reply");
    let state = orb.run(&["status"]);
    assert_eq!(state["summary"]["thread_name"], "API, v2");
    assert_eq!(state["turns"], json!([]));
    tm.keys(&pane, &["C-b"]);
    tm.shows(&pane, "[0] API, v2");
    tm.keys(&pane, &["Enter"]);
    tm.shows(&pane, "API, v2 / default");
    tm.shows(&pane, "› keep, this reply");
}

fn wait_status(orb: &Orb, key: &str, status: &str) -> Value {
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let state = orb.run(&["--thread", key, "status"]);
        if state["summary"]["status"] == status {
            return state;
        }
        assert!(
            Instant::now() < deadline,
            "expected {status} for {key}: {state}"
        );
        sleep(Duration::from_millis(25));
    }
}

#[test]
fn codex_menu_stays_usable_while_model_discovery_is_pending() {
    let orb = scripted_orb();
    let work = orb.dir.join("work");
    let hold = work.join("hold-model-list");
    fs::write(&hold, "").unwrap();
    let tm = Tmux::for_orb(&orb);
    let pane = tm.dashboard(&orb, &["--thread", "devbox/default"]);
    tm.shows(&pane, "/ commands");
    tm.type_text(&pane, "/pwd");
    tm.shows(&pane, "Show the working directory");
    tm.keys(&pane, &["Enter"]);
    tm.shows(&pane, work.to_str().unwrap());
    tm.shows(&pane, "/ commands");

    tm.type_text(&pane, "/effort");
    tm.keys(&pane, &["Enter"]);
    tm.shows(&pane, "Loading effort levels");
    fs::remove_file(&hold).unwrap();
    tm.shows(&pane, "/effort high · current");
    fs::write(&hold, "").unwrap();
    tm.keys(&pane, &["C-r", "Up"]);
    tm.shows(&pane, "/effort medium");
    tm.keys(&pane, &["Escape"]);
    tm.shows(&pane, "/ commands");
    tm.type_text(&pane, "/model ");
    tm.shows(&pane, "/model model-B");
    let deadline = Instant::now() + Duration::from_secs(5);
    while fs::read_to_string(work.join("calls"))
        .unwrap()
        .lines()
        .filter(|s| *s == "model/list")
        .count()
        < 2
    {
        assert!(Instant::now() < deadline, "Ctrl+R did not start a refresh");
        sleep(Duration::from_millis(20));
    }
    let other = tm.dashboard(&orb, &["--thread", "devbox/default"]);
    tm.shows(&other, "/ commands");
    tm.type_text(&other, "/model ");
    tm.shows(&other, "/model model-B");
    fs::remove_file(&hold).unwrap();
    assert_eq!(orb.run(&["status"])["turns"], json!([]));
}

#[test]
fn slash_menu_sets_codex_effort_without_starting_a_turn() {
    let mut orb = scripted_orb();
    let tm = Tmux::for_orb(&orb);
    let pane = tm.dashboard(&orb, &["--thread", "devbox/default"]);
    tm.shows(&pane, "/ commands");
    tm.type_text(&pane, "/commands");
    tm.keys(&pane, &["Enter"]);
    tm.shows(&pane, "Set reasoning effort");
    tm.keys(&pane, &["Enter"]);
    tm.shows(&pane, "/effort high · current");
    tm.keys(&pane, &["Up", "Enter"]);
    tm.shows(&pane, "Next Codex turn · effort medium");
    let state = orb.run(&["status"]);
    assert_eq!(state["turns"], json!([]));
    assert_eq!(state["inbox"], json!([]));
    assert_eq!(state["codex_effort"], "medium");
    tm.close(&pane);
    orb.stop();
    orb.start();
    orb.run(&["say", "Report effort"]);
    let state = wait_status(&orb, "devbox/default", "turn_finished");
    assert_eq!(state["summary"]["effort"], "medium");
    assert!(
        state["turns"][0]["reply"]
            .as_str()
            .unwrap()
            .contains("Running with medium effort")
    );
    let pane = tm.dashboard(&orb, &["--thread", "devbox/default"]);
    tm.shows(&pane, "Turn finished");
    tm.type_text(&pane, "/model model-B");
    tm.keys(&pane, &["Enter"]);
    tm.shows(&pane, "Next Codex turn · model model-B");
    tm.type_text(&pane, "/effort high");
    tm.keys(&pane, &["Enter"]);
    tm.shows(&pane, "No matching command");
    tm.keys(&pane, &["C-u"]);
    tm.type_text(&pane, "/effort low");
    tm.keys(&pane, &["Enter"]);
    tm.shows(&pane, "Next Codex turn · effort low");
    orb.run(&["say", "Report effort"]);
    tm.shows(&pane, "Running with low effort");
    let state = wait_status(&orb, "devbox/default", "turn_finished");
    assert_eq!(state["summary"]["model"], "model-B");
    assert_eq!(state["turns"].as_array().unwrap().len(), 2);
}

#[test]
fn codex_menu_runs_native_actions_on_the_same_thread() {
    let mut orb = scripted_orb();
    let tm = Tmux::for_orb(&orb);
    let pane = tm.dashboard(&orb, &["--thread", "devbox/default"]);
    let submit = |pane: &str, text: &str| {
        tm.type_text(pane, text);
        tm.keys(pane, &["Enter"]);
    };
    tm.shows(&pane, "/ commands");
    submit(&pane, "/status");
    tm.shows(&pane, "awaiting first turn");
    tm.keys(&pane, &["Escape"]);
    submit(&pane, "/mcp verbose");
    tm.shows(&pane, "tool-b");
    tm.keys(&pane, &["Escape"]);
    submit(&pane, "/apps");
    tm.shows(&pane, "Test app  available");
    tm.keys(&pane, &["Escape"]);
    submit(&pane, "/plugins");
    tm.shows(&pane, "Fixture plugin  enabled");
    tm.keys(&pane, &["Escape"]);
    submit(&pane, "/skills");
    tm.shows(&pane, "Lint a file");
    assert!(!tm.capture(&pane).contains("disabled"));
    tm.keys(&pane, &["Escape"]);
    submit(&pane, "/fast on");
    tm.shows(&pane, "Next Codex turn · fast on");
    assert_eq!(orb.run(&["status"])["turns"], json!([]));
    submit(&pane, "/plan Plan this change");
    tm.shows(&pane, "Test the change first");
    let state = wait_status(&orb, "devbox/default", "turn_finished");
    let session = state["provider_thread_id"].clone();
    assert!(session.is_string());
    assert_eq!(
        state["turns"][0]["reply"]
            .as_str()
            .unwrap()
            .matches("Test the change first")
            .count(),
        1
    );
    tm.close(&pane);
    orb.stop();
    orb.start();
    let pane = tm.dashboard(&orb, &["--thread", "devbox/default"]);
    tm.shows(&pane, "/ commands");
    let state = orb.run(&["status"]);
    assert_eq!(state["codex_plan_mode"], true);
    assert_eq!(state["codex_service_tier"], "priority");
    let config_reads = || {
        fs::read_to_string(orb.dir.join("work/calls"))
            .unwrap()
            .lines()
            .filter(|m| *m == "config/read")
            .count()
    };
    let before = config_reads();
    submit(&pane, "/status");
    tm.shows(&pane, "Codex session");
    assert_eq!(
        config_reads(),
        before,
        "known settings should not fetch defaults"
    );
    tm.keys(&pane, &["Escape"]);
    tm.shows(&pane, "/ commands");
    let other = orb.run(&[
        "park",
        "Other draft",
        "--session",
        "devbox/default",
        "--name",
        "Other",
    ]);
    let other_thread = format!("devbox/{}", other["thread_id"].as_str().unwrap());
    let defaults = orb.dir.join("work/hold-config-read");
    fs::write(&defaults, "").unwrap();
    let other_pane = tm.dashboard(&orb, &["--thread", &other_thread]);
    tm.shows(&other_pane, "/ commands");
    tm.type_text(&other_pane, "/model ");
    tm.shows(&other_pane, "/model model-B");
    assert!(!tm.capture(&other_pane).contains("· current"));
    fs::remove_file(defaults).unwrap();
    tm.shows(&other_pane, "/model model-A · current");
    tm.keys(&other_pane, &["Escape"]);
    submit(&other_pane, "/status");
    tm.shows(&other_pane, "awaiting first turn");
    assert_eq!(
        config_reads(),
        before + 1,
        "a new thread needs workspace defaults"
    );
    submit(&pane, "/review base main");
    tm.shows(&pane, "Reviewer findings");
    submit(&pane, "/compact");
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let state = orb.run(&["status"]);
        if state["turns"][2]["outcome"]["kind"] == "completed" {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "compaction did not finish: {state}"
        );
        sleep(Duration::from_millis(30));
    }
    submit(&pane, "/plan off");
    tm.shows(&pane, "Codex plan mode off");
    submit(&pane, "/fast off");
    tm.shows(&pane, "Next Codex turn · fast off");
    submit(&pane, "/skills lint check this");
    tm.shows(&pane, "Used the lint skill");
    let state = wait_status(&orb, "devbox/default", "turn_finished");
    assert_eq!(state["provider_thread_id"], session);
    assert_eq!(state["turns"].as_array().unwrap().len(), 4);
    let calls = fs::read_to_string(orb.dir.join("work/calls")).unwrap();
    assert_eq!(calls.lines().filter(|s| *s == "review/start").count(), 1);
    assert_eq!(
        calls
            .lines()
            .filter(|s| *s == "thread/compact/start")
            .count(),
        1
    );
}

fn pi_orb() -> Orb {
    let mut orb = Orb::new();
    let mut config: Value = serde_json::from_slice(&fs::read(&orb.config).unwrap()).unwrap();
    config["provider"] = json!("pi");
    config["worker"] = json!([
        "python3",
        concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/pi_json.py")
    ]);
    fs::write(&orb.config, config.to_string()).unwrap();
    orb.start();
    orb
}

#[test]
fn slash_menu_reuses_pi_discovery_and_can_refresh_after_extension_changes() {
    let orb = pi_orb();
    let work = orb.dir.join("work");
    let tm = Tmux::for_orb(&orb);
    let pane = tm.dashboard(&orb, &["--thread", "devbox/default"]);
    tm.shows(&pane, "/ commands");
    tm.type_text(&pane, "/workspace");
    tm.shows(&pane, "Check the workspace");
    tm.keys(&pane, &["Escape"]);
    tm.shows(&pane, "/ commands");
    fs::write(work.join("pi-extra-command"), "").unwrap();
    tm.type_text(&pane, "/extra");
    tm.shows(&pane, "No matching commands");
    assert_eq!(
        fs::read_to_string(work.join("pi-lookups")).unwrap(),
        "default\n"
    );
    tm.keys(&pane, &["C-r"]);
    tm.shows(&pane, "New workspace extension");
    fs::write(work.join("pi-discovery-fails"), "").unwrap();
    tm.keys(&pane, &["C-r"]);
    tm.shows(&pane, "Pi get_commands failed");
    fs::remove_file(work.join("pi-discovery-fails")).unwrap();
    tm.keys(&pane, &["Escape"]);
    tm.shows(&pane, "/ commands");
    tm.type_text(&pane, "/extra");
    tm.shows(&pane, "New workspace extension");
    assert_eq!(
        fs::read_to_string(work.join("pi-lookups"))
            .unwrap()
            .lines()
            .count(),
        4
    );
    assert_eq!(orb.run(&["status"])["turns"], json!([]));
    tm.keys(&pane, &["Escape"]);
    tm.shows(&pane, "/ commands");
    tm.keys(&pane, &["i"]);
    tm.type_text(&pane, "ordinary reply");
    tm.keys(&pane, &["Enter"]);
    tm.shows(&pane, "Pi reply to ordinary reply");
    assert_eq!(
        fs::read_to_string(work.join("pi-lookups"))
            .unwrap()
            .lines()
            .count(),
        4
    );
}

#[test]
fn pi_discovery_is_shared_only_by_readers_with_the_same_workspace_and_model() {
    let orb = pi_orb();
    let tm = Tmux::for_orb(&orb);
    let first = orb.dir.join("work");
    let second = orb.dir.join("another project");
    fs::create_dir(&second).unwrap();
    fs::write(first.join("pi-extra-command"), "").unwrap();
    for (directory, model, expected) in [
        (&first, "one", "New workspace extension"),
        (&first, "one", "New workspace extension"),
        (&first, "two", "New workspace extension"),
        (&second, "one", "No matching commands"),
    ] {
        let row = orb.run(&[
            "park",
            "Draft",
            "--session",
            "devbox/default",
            "--name",
            "Pi",
            "--directory",
            directory.to_str().unwrap(),
            "--provider",
            "pi",
            "--model",
            model,
        ]);
        let thread = format!("devbox/{}", row["thread_id"].as_str().unwrap());
        let pane = tm.dashboard(&orb, &["--thread", &thread]);
        tm.shows(&pane, "/ commands");
        tm.type_text(&pane, "/extra");
        tm.shows(&pane, expected);
        tm.keys(&pane, &["Escape"]);
        tm.close(&pane);
    }
    assert_eq!(
        fs::read_to_string(first.join("pi-lookups")).unwrap(),
        "one\ntwo\n"
    );
    assert_eq!(
        fs::read_to_string(second.join("pi-lookups")).unwrap(),
        "one\n"
    );
}

#[test]
fn slash_menu_runs_a_pi_extension_in_its_session_and_answers_its_dialog() {
    let orb = pi_orb();
    let tm = Tmux::for_orb(&orb);
    let pane = tm.dashboard(&orb, &["--thread", "devbox/default"]);
    tm.shows(&pane, "/ commands");
    tm.type_text(&pane, "/skill:report");
    tm.keys(&pane, &["Enter"]);
    tm.shows(&pane, "Skill output");
    let state = wait_status(&orb, "devbox/default", "turn_finished");
    let session = state["provider_thread_id"].as_str().unwrap();
    orb.run(&["say", "Ordinary message"]);
    tm.shows(&pane, "Pi reply to Ordinary message");
    assert_eq!(orb.run(&["status"])["provider_thread_id"], session);
    tm.keys(&pane, &["i"]);
    tm.type_text(&pane, "/missing");
    tm.keys(&pane, &["Enter"]);
    tm.shows(&pane, "No matching command");
    assert_eq!(orb.run(&["status"])["turns"].as_array().unwrap().len(), 2);
    tm.keys(&pane, &["C-u"]);
    tm.type_text(&pane, "/work");
    tm.shows(&pane, "Check the workspace");
    tm.keys(&pane, &["Tab"]);
    tm.type_text(&pane, "release notes");
    tm.keys(&pane, &["Enter"]);
    tm.shows(&pane, "Choose a branch");
    tm.keys(&pane, &["i"]);
    tm.type_text(&pane, "/dev");
    tm.keys(&pane, &["Enter"]);
    tm.shows(&pane, &format!("Checked /dev in {session}"));
    let state = wait_status(&orb, "devbox/default", "turn_finished");
    assert_eq!(state["turns"].as_array().unwrap().len(), 3);
    assert_eq!(
        state["turns"][2]["input"]["text"],
        "/workspace-check release notes"
    );
    assert_eq!(state["provider_thread_id"], session);
    tm.type_text(&pane, "/compact keep notes");
    tm.keys(&pane, &["Enter"]);
    tm.shows(&pane, "Kept notes");

    let parked = orb.run(&[
        "park",
        "Saved prompt",
        "--session",
        "devbox/default",
        "--name",
        "Parked",
    ]);
    let thread = format!("devbox/{}", parked["thread_id"].as_str().unwrap());
    let pane = tm.dashboard(&orb, &["--thread", &thread]);
    tm.shows(&pane, "Enter send draft");
    tm.type_text(&pane, "/workspace-check release notes");
    tm.keys(&pane, &["Enter"]);
    tm.shows(&pane, "Choose a branch");
    tm.keys(&pane, &["i"]);
    tm.type_text(&pane, "/dev");
    tm.keys(&pane, &["Enter"]);
    tm.shows(&pane, "Checked /dev in");
    let state = wait_status(&orb, &thread, "turn_finished");
    assert!(state["provider_thread_id"].is_null());
    assert_eq!(state["draft"], "Saved prompt");
    tm.keys(&pane, &["Enter"]);
    tm.shows(&pane, "Pi reply to Saved prompt");
}

#[test]
fn choose_pi_before_sending_a_draft_and_resume_it_after_restart() {
    use std::{env, os::unix::fs::PermissionsExt};
    let mut orb = codex_fixture();
    let program = orb.dir.join("pi");
    fs::copy(
        concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/pi_json.py"),
        &program,
    )
    .unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
    let path = env::join_paths(
        std::iter::once(orb.dir.clone()).chain(env::split_paths(&env::var_os("PATH").unwrap())),
    )
    .unwrap();
    let start = |orb: &mut Orb| {
        let mut command = orb.command();
        command.env("PATH", &path);
        orb.start_command(command);
    };
    start(&mut orb);
    let tm = Tmux::for_orb(&orb);
    let pane = tm.dashboard(&orb, &[]);
    tm.shows(&pane, "n new thread");
    tm.keys(&pane, &["n"]);
    tm.type_text(&pane, "Choose my agent");
    tm.shows(&pane, "Provider · Codex");
    tm.keys(&pane, &["F2", "Down", "Tab"]);
    tm.shows(&pane, "Pi model");
    tm.type_text(&pane, "local/first");
    tm.keys(&pane, &["Enter"]);
    tm.shows(&pane, "Provider · Pi · local/first");
    tm.shows(&pane, "Choose my agent");
    tm.keys(&pane, &["F5"]);
    tm.shows(&pane, "n new thread");
    let key = thread_key(&orb, "Choose my agent");
    let state = || orb.run(&["--thread", &key, "status"]);
    assert_eq!(
        state()["provider_settings"],
        json!({"provider":"pi","model":"local/first"})
    );
    tm.keys(&pane, &["Enter", "F2", "Up", "Escape"]);
    tm.shows(&pane, "Pi · local/first");
    tm.keys(&pane, &["F2", "Tab", "C-u"]);
    tm.type_text(&pane, "local/second");
    tm.keys(&pane, &["Enter"]);
    tm.shows(&pane, "Pi · local/second");
    assert_eq!(state()["turns"], json!([]));
    let calls = orb.dir.join("work/pi-calls");
    assert!(!calls.exists() && !orb.dir.join("work/processes").exists());
    tm.close(&pane);
    orb.stop();
    start(&mut orb);
    let pane = tm.dashboard(&orb, &["--thread", &key]);
    tm.shows(&pane, "Pi · local/second");
    tm.keys(&pane, &["Enter"]);
    tm.shows(&pane, "Pi reply to Choose my agent");
    let sent = wait_status(&orb, &key, "turn_finished");
    assert_eq!(sent["provider_adapter"], "pi");
    assert_eq!(sent["turns"][0]["reply"], "Pi reply to Choose my agent");
    assert_eq!(sent["summary"]["model"], "local/second");
    assert!(
        !orb.command()
            .args([
                "--thread",
                &key,
                "configure-provider",
                "--provider",
                "codex"
            ])
            .output()
            .unwrap()
            .status
            .success()
    );
    orb.run(&["--thread", &key, "say", "Follow up"]);
    tm.shows(&pane, "Pi reply to Follow up");
    let calls: Vec<Value> = fs::read_to_string(calls)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(
        calls,
        vec![
            json!({"prompt":"Choose my agent","resume":null,"model":"local/second"}),
            json!({"prompt":"Follow up","resume":sent["provider_thread_id"],"model":"local/second"})
        ]
    );
    assert!(!orb.dir.join("work/processes").exists());
}

fn set_prompt_editor(orb: &Orb, tm: &Tmux) {
    let editor = orb.dir.join("prompt editor.py");
    fs::write(
        &editor,
        r#"import sys, termios
from pathlib import Path
assert sys.stdin.isatty() and sys.stdout.isatty()
assert termios.tcgetattr(sys.stdin)[3] & termios.ICANON
path = Path(sys.argv[1])
original = path.read_text()
print("\x1b[2J\x1b[HEditor buffer", original, sep="\n", flush=True)
addition = input()
print("\x1b[2J\x1b[H", end="", flush=True)
if addition == "abort":
    path.write_text("abandoned edit")
    sys.exit(7)
saved = path.with_suffix(".new")
saved.write_text(original.removesuffix("\n") + addition.replace(r"\n", "\n") + "\n")
saved.replace(path)
"#,
    )
    .unwrap();
    tm.run(&[
        "set-environment",
        "-g",
        "EDITOR",
        &format!("python3 '{}'", editor.display()),
    ]);
}

#[test]
fn ctrl_g_edits_the_draft_with_the_previous_agent_message_above_it() {
    let orb = scripted_orb();
    let tm = Tmux::for_orb(&orb);
    set_prompt_editor(&orb, &tm);
    let pane = tm.dashboard(&orb, &[]);
    tm.shows(&pane, "n new thread");
    tm.keys(&pane, &["n"]);
    tm.type_text(&pane, "Message");
    tm.keys(&pane, &["C-g"]);
    tm.shows(&pane, "Editor buffer");
    tm.shows(&pane, "Message");
    tm.type_text(&pane, " snapshots");
    tm.keys(&pane, &["Enter"]);
    tm.shows(&pane, "› Message snapshots");
    tm.keys(&pane, &["Enter"]);
    tm.shows(&pane, "One more.");
    let key = thread_key(&orb, "Message snapshots");

    tm.keys(&pane, &["i"]);
    tm.type_text(&pane, "Sub");
    tm.keys(&pane, &["C-g"]);
    tm.shows(&pane, "Editor buffer");
    let buffer = tm.capture(&pane);
    let draft = buffer.find("Sub").unwrap();
    assert!(buffer[..draft].contains("Final reply."), "{buffer}");
    assert!(buffer[..draft].contains("One more."), "{buffer}");
    tm.type_text(&pane, "mit");
    tm.keys(&pane, &["Enter"]);
    tm.shows(&pane, "› Submit");
    let state = || orb.run(&["--thread", &key, "status"]);
    assert_eq!(state()["turns"].as_array().unwrap().len(), 1);
    tm.keys(&pane, &["Enter"]);
    tm.shows(&pane, "Revised result");
    assert_eq!(state()["turns"][1]["input"]["text"], "Submit");

    tm.keys(&pane, &["C-g"]);
    tm.shows(&pane, "Editor buffer");
    let buffer = tm.capture(&pane);
    assert!(buffer.contains("Revised result"), "{buffer}");
    assert!(!buffer.contains("One more."), "{buffer}");
    tm.type_text(&pane, r"Next steps\n# Keep this heading");
    tm.keys(&pane, &["Enter"]);
    tm.shows(&pane, "› Next steps");
    tm.shows(&pane, "# Keep this heading");
    tm.keys(&pane, &["C-g"]);
    tm.shows(&pane, "Editor buffer");
    tm.type_text(&pane, "abort");
    tm.keys(&pane, &["Enter"]);
    tm.shows(&pane, "› Next steps");
    tm.shows(&pane, "# Keep this heading");
    assert_eq!(state()["turns"].as_array().unwrap().len(), 2);
    tm.type_text(&pane, " Git");
    tm.shows(&pane, "# Keep this heading Git");
}

#[test]
fn park_reopen_approve_and_accept_the_displayed_result_in_a_real_terminal() {
    let mut orb = Orb::new();
    let mut config: Value = serde_json::from_slice(&fs::read(&orb.config).unwrap()).unwrap();
    config["provider"] = json!("codex");
    config["worker"] = json!([
        "python3",
        concat!(env!("CARGO_MANIFEST_DIR"), "/examples/dashboard_demo.py"),
        "--scripted-provider"
    ]);
    fs::write(&orb.config, config.to_string()).unwrap();
    fs::write(
        orb.dir.join("work/callback-report.txt"),
        "All 4 callback tests passed.",
    )
    .unwrap();
    orb.start();
    let tm = Tmux::for_orb(&orb);
    let origin = tm.run(&["display-message", "-p", "-t", "editor:", "#{pane_id}"]);
    let pane = tm.dashboard(&orb, &[]);
    tm.shows(&pane, "n new thread");
    tm.keys(&pane, &["n"]);
    tm.shows(&pane, "F5 draft");
    tm.type_text(&pane, "Inspect the callback report");
    tm.keys(&pane, &["F5"]);
    tm.shows(&pane, "n new thread");
    tm.shows(&pane, "Inspect the callback report");
    let key = thread_key(&orb, "Inspect the callback report");
    let state = || orb.run(&["--thread", &key, "status"]);
    assert_eq!(state()["turns"], json!([]));
    assert_eq!(state()["draft"], "Inspect the callback report");

    tm.keys(&pane, &["Enter"]);
    tm.shows(&pane, "Enter send draft");
    tm.keys(&pane, &["Enter"]);
    tm.shows(&pane, "1 Allow once");
    tm.shows(&pane, "demo-model");
    tm.close(&pane);
    let pane = tm.dashboard(&orb, &["--thread", &key]);
    tm.shows(&pane, "1 Allow once");
    tm.keys(&pane, &["1"]);
    tm.shows(&pane, "[Accept]");
    tm.shows(&pane, "You allowed this request once.");
    tm.shows(&pane, "All 4 callback tests passed.");
    let reviewed = state()["summary"]["result_id"].clone();
    assert!(reviewed.is_string());
    tm.keys(&pane, &["Enter"]);
    tm.shows(&pane, "Done");
    assert_eq!(state()["accepted_result_id"], reviewed);
    tm.keys(&pane, &["i"]);
    tm.type_text(&pane, "Check the queue again");
    tm.keys(&pane, &["F5"]);
    tm.shows(&pane, "Local draft");
    tm.keys(&pane, &["i"]);
    tm.shows(&pane, "› Check the queue again");
    tm.keys(&pane, &["F5"]);
    tm.shows(&pane, "Local draft");
    assert_eq!(state()["turns"].as_array().unwrap().len(), 1);
    tm.keys(&pane, &["Enter"]);
    tm.shows(&pane, "1 Allow once");
    tm.keys(&pane, &["2"]);
    tm.shows(&pane, "Skipped reading the report.");
    tm.shows(&pane, "You declined this request.");
    let frame = tm.capture(&pane);
    let (before, _) = frame.split_once("Skipped reading the report.").unwrap();
    assert_eq!(
        before.trim_end_matches(' ').lines().last().unwrap().trim(),
        "Codex"
    );
    assert_eq!(state()["turns"].as_array().unwrap().len(), 2);
    tm.keys(&pane, &["Escape"]);
    tm.shows(&pane, "n new thread");
    tm.close(&pane);
    let reopened = tm.dashboard(&orb, &["--thread", &key]);
    tm.shows(&reopened, "You declined this request.");
    tm.close(&reopened);
    assert_eq!(
        tm.run(&["display-message", "-p", "-t", "editor:", "#{pane_id}"]),
        origin
    );
}

#[test]
fn scrolling_a_live_stream_and_reopening_at_the_request_result_and_latest_update() {
    let orb = scripted_orb();
    let tm = Tmux::for_orb(&orb);
    let pane = tm.dashboard(&orb, &[]);
    tm.shows(&pane, "n new thread");
    tm.keys(&pane, &["n"]);
    tm.type_text(&pane, "Stream and review");
    tm.keys(&pane, &["F5"]);
    tm.shows(&pane, "n new thread");
    let work = orb.dir.join("work");
    assert!(
        !work.join("processes").exists(),
        "parking launched the provider"
    );
    tm.keys(&pane, &["Enter"]);
    tm.shows(&pane, "Enter send draft");
    assert!(
        !work.join("processes").exists(),
        "reading launched the provider"
    );
    tm.keys(&pane, &["Enter", "Enter"]);
    tm.shows(&pane, "Stream line 59");
    tm.keys(&pane, &["PPage"]);
    tm.shows(&pane, "Stream line 15");
    let stream_lines = || {
        tm.capture(&pane)
            .lines()
            .filter(|l| l.trim_start().starts_with("Stream line "))
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    let frozen = stream_lines();
    assert!(!frozen.is_empty());
    fs::write(work.join("step-stream"), "").unwrap();
    tm.shows(&pane, "25% used");
    assert_eq!(stream_lines(), frozen);
    tm.keys(&pane, &["NPage", "NPage", "NPage", "NPage", "NPage"]);
    tm.shows(&pane, "More output 59");
    tm.close(&pane);

    let key = thread_key(&orb, "Stream and review");
    fs::write(work.join("step-review"), "").unwrap();
    let waiting = wait_status(&orb, &key, "waiting_for_you");
    let current = &waiting["turns"][0]["submissions"][1]["id"];
    assert_eq!(&waiting["result_id"], current);
    let reader = || tm.dashboard(&orb, &["--thread", &key]);
    let pane = reader();
    tm.shows(&pane, "1 Allow once");
    assert!(!tm.capture(&pane).contains("[Accept]"));
    tm.keys(&pane, &["PPage"; 10]);
    tm.shows(&pane, "Stream line 00");
    tm.keys(&pane, &["1"]);
    tm.shows(&pane, "1 Allow once");
    assert_eq!(
        orb.run(&["--thread", &key, "status"])["summary"]["pending_request"]["id"],
        "review-check"
    );
    tm.keys(&pane, &["Enter", "1"]);
    tm.shows(&pane, "[Accept]");
    tm.close(&pane);
    let pane = reader();
    tm.shows(&pane, "Review version 2");
    tm.shows(&pane, "[Accept]");
    assert!(!tm.capture(&pane).contains("After submission 59"));
    tm.keys(&pane, &["PPage"; 10]);
    tm.shows(&pane, "Stream line 00");
    tm.keys(&pane, &["Enter"]);
    tm.shows(&pane, "[Accept]");
    assert!(orb.run(&["--thread", &key, "status"])["accepted_result_id"].is_null());
    tm.keys(&pane, &["Enter", "Enter"]);
    tm.shows(&pane, "Done");
    tm.close(&pane);
    let pane = reader();
    tm.shows(&pane, "After submission 59");
    assert!(
        !tm.capture(&pane).contains("Review version 2"),
        "opening Done should follow the latest update"
    );
    let done = orb.run(&["--thread", &key, "status"]);
    assert_eq!(&done["accepted_result_id"], current);
    assert_eq!(
        done["history"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["kind"] == "result_accepted")
            .count(),
        1
    );
    assert_eq!(done["turns"].as_array().unwrap().len(), 1);
    assert_eq!(
        fs::read_to_string(work.join("processes"))
            .unwrap()
            .lines()
            .count(),
        1
    );
}

#[test]
fn an_answer_in_progress_stays_visible_and_bound_to_its_request_when_another_reader_answers() {
    let orb = scripted_orb();
    let tm = Tmux::for_orb(&orb);
    set_prompt_editor(&orb, &tm);
    let first = tm.dashboard(&orb, &[]);
    tm.shows(&first, "n new thread");
    tm.keys(&first, &["n"]);
    tm.type_text(&first, "Permission scope");
    tm.keys(&first, &["Enter"]);
    tm.shows(&first, "Which suite?");
    let key = thread_key(&orb, "Permission scope");
    tm.keys(&first, &["i"]);
    tm.type_text(&first, "Unsent answer");
    tm.shows(&first, "› Unsent answer");
    tm.keys(&first, &["C-g"]);
    tm.shows(&first, "Editor buffer");
    tm.shows(&first, "Which suite?");
    let second = tm.dashboard(&orb, &["--thread", &key]);
    tm.shows(&second, "Which suite?");
    tm.keys(&second, &["i"]);
    tm.type_text(&second, "unit");
    tm.keys(&second, &["Enter"]);
    tm.shows(&second, "1 Allow once");
    tm.keys(&second, &["NPage"; 4]);
    tm.shows(&second, "│ unit");
    tm.keys(&first, &["Enter"]);
    tm.shows(&first, "1 Allow once");
    tm.type_text(&first, "1");
    tm.shows(&first, "› Unsent answer1");
    tm.keys(&first, &["Enter"]);
    tm.shows(&first, "question has closed");
    let state = orb.run(&["--thread", &key, "status"]);
    assert_eq!(state["summary"]["pending_request"]["id"], "allow");
    assert_eq!(state["inbox"], json!([]));
    tm.keys(&first, &["Escape"]);
    tm.shows(&first, "1 allow once | 2 decline");
    tm.keys(&first, &["1"]);
    tm.shows(&first, "1 Allow once");
    tm.keys(&first, &["2"]);
    tm.close(&first);
    let restricted = tm.dashboard(&orb, &["--thread", &key]);
    tm.shows(&restricted, "\"availableDecisions\"");
    tm.shows(&restricted, "2 Decline");
    let frame = tm.capture(&restricted);
    assert!(
        !frame.contains("1 Allow once"),
        "decline-only request offered approval:\n{frame}"
    );
    tm.keys(&restricted, &["1", "2"]);
    tm.shows(&restricted, "Turn finished");
    let done = orb.run(&["--thread", &key, "status"]);
    assert_eq!(done["turns"].as_array().unwrap().len(), 1);
    assert!(
        done["turns"][0]["requests"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["state"] == "resolved")
    );
}

#[test]
fn reopening_the_dashboard_shows_background_states_on_their_session_and_host_rows() {
    let orb = scripted_orb();
    let tm = Tmux::for_orb(&orb);
    let park = |name: &str, prompt: &str| {
        let dir = orb.dir.join("work").join(name);
        fs::create_dir(&dir).unwrap();
        let row = orb.run(&[
            "park",
            prompt,
            "--session",
            "buildbox/oauth",
            "--session-name",
            "OAuth",
            "--name",
            name,
            "--directory",
            dir.to_str().unwrap(),
        ]);
        assert_eq!(row["execution_host"], "devbox");
        format!("devbox/{}", row["thread_id"].as_str().unwrap())
    };
    let approval = park("Approval", "Permission scope");
    let failure = park("Broken suite", "Follow up");
    let review = park("Report", "Submit");
    let pane = tm.dashboard(&orb, &[]);
    tm.shows(&pane, "buildbox / OAuth");
    tm.close(&pane);
    orb.run(&["--thread", &failure, "send"]);
    wait_status(&orb, &failure, "failed");
    orb.run(&["--thread", &review, "send"]);
    wait_status(&orb, &review, "ready_for_review");
    orb.run(&["--thread", &approval, "send"]);
    let waiting = wait_status(&orb, &approval, "waiting_for_you");
    let turn = waiting["active"]["id"].as_str().unwrap();
    orb.run(&["--thread", &approval, "answer", turn, "-4", "unit"]);

    let pane = tm.dashboard(&orb, &[]);
    tm.shows(&pane, "Grant these permissions");
    for panel in ["buildbox / OAuth", "Host devbox"] {
        tm.shows(&pane, panel);
        let frame = tm.capture(&pane);
        for (number, (name, status)) in [
            ("Approval", "* Waiting for you"),
            ("Broken suite", "Failed"),
            ("Report", "Ready for review"),
        ]
        .into_iter()
        .enumerate()
        {
            assert!(
                frame.lines().any(
                    |l| l.trim_start().starts_with(&format!("[{number}] {name}"))
                        && l.contains(status)
                ),
                "{frame}"
            );
        }
        assert!(
            frame.contains("Fixture failure") && frame.contains("Grant these permissions"),
            "{frame}"
        );
        if panel == "buildbox / OAuth" {
            tm.keys(&pane, &["Tab"]);
        }
    }
    tm.keys(&pane, &["Enter"]);
    tm.shows(&pane, "1 Allow once");
    tm.keys(&pane, &["Escape"]);
    tm.shows(&pane, "n new thread");
    tm.keys(&pane, &["Down", "Enter"]);
    tm.shows(&pane, "Fixture failure");
    assert!(tm.capture(&pane).lines().any(|l| l.trim() == "Failed"));
    tm.shows(&pane, "First");
    tm.keys(&pane, &["Escape"]);
    tm.shows(&pane, "n new thread");
    tm.keys(&pane, &["Down", "Enter"]);
    tm.shows(&pane, "Revised result");
    tm.shows(&pane, "[Accept]");
    tm.keys(&pane, &["Enter"]);
    tm.shows(&pane, "Done");
    let done = orb.run(&["--thread", &review, "status"]);
    let versions = done["turns"][0]["submissions"].as_array().unwrap();
    assert_eq!(versions.len(), 2);
    assert_eq!(done["accepted_result_id"], versions[1]["id"]);
    assert_eq!(
        orb.run(&["--thread", &approval, "status"])["summary"]["pending_request"]["id"],
        "allow"
    );
    assert_eq!(
        orb.run(&["--thread", &failure, "status"])["summary"]["status"],
        "failed"
    );
    assert!(orb.run(&["status"])["turns"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn two_readers_can_answer_a_command_workers_question_only_once() {
    let mut orb = Orb::new();
    let mut config: Value = serde_json::from_slice(&fs::read(&orb.config).unwrap()).unwrap();
    config["worker"] = json!([
        "python3",
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/manual_review_worker.py"
        )
    ]);
    fs::write(&orb.config, config.to_string()).unwrap();
    orb.start();
    orb.run(&["say", "Ask for input"]);
    let key = "devbox/default";
    let waiting = wait_status(&orb, key, "waiting_for_you");
    let request = &waiting["summary"]["pending_request"];
    let turn = request["turn_id"].as_str().unwrap();
    let id = request["id"].as_str().unwrap();
    // A composer opened before the report can deliver this POST after the question arrives.
    let late = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .post(format!(
            "http://{}/control",
            config["listen"].as_str().unwrap()
        ))
        .bearer_auth(config["control_token"].as_str().unwrap())
        .query(&[("thread", key)])
        .json(&json!({"action": "follow_up", "text": "unrelated follow-up"}))
        .send()
        .await
        .unwrap();
    assert_eq!(late.status(), reqwest::StatusCode::BAD_REQUEST);
    assert_eq!(
        orb.run(&["--thread", key, "status"])["summary"]["pending_request"],
        *request
    );
    let tm = Tmux::for_orb(&orb);
    let reader = tm.dashboard(&orb, &["--thread", key]);
    tm.shows(&reader, "i answer");
    tm.keys(&reader, &["i"]);
    tm.type_text(&reader, "stale answer");
    tm.shows(&reader, "› stale answer");
    orb.run(&["--thread", key, "answer", turn, id, "unit"]);
    tm.shows(&reader, "Which branch?");
    tm.keys(&reader, &["Enter"]);
    tm.shows(&reader, "question has closed");
    let replay = orb
        .command()
        .args(["--thread", key, "answer", turn, id, "stale answer"])
        .output()
        .unwrap();
    assert!(!replay.status.success(), "a second answer was accepted");
    tm.keys(&reader, &["Escape"]);
    tm.shows(&reader, "i answer");
    tm.keys(&reader, &["i"]);
    tm.type_text(&reader, "main");
    tm.keys(&reader, &["Enter"]);
    tm.shows(&reader, "Checks passed for main");
    let state = wait_status(&orb, key, "ready_for_review");
    let inputs: Vec<_> = state["turns"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| &t["input"]["text"])
        .collect();
    assert_eq!(inputs, vec!["Ask for input", "unit", "main"]);
    assert_eq!(state["inbox"], json!([]));
}
