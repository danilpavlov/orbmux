mod common;
#[path = "common/tmux.rs"]
mod tmux;

use common::Orb;
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::Barrier,
    thread,
    time::{Duration, Instant},
};

const SESSION: &str = "buildbox/feature";

fn orb(host: &str, adapter: &str) -> Orb {
    let orb = Orb::new();
    let mut config: Value = serde_json::from_slice(&fs::read(&orb.config).unwrap()).unwrap();
    config["thread"] = json!(format!("{host}/default"));
    config["peer"] = Value::Null;
    config["provider"] = json!(adapter);
    config["worker"] = json!([
        "python3",
        "-B",
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/checkout_provider.py"
        ),
        adapter
    ]);
    fs::write(&orb.config, config.to_string()).unwrap();
    orb
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "commit.gpgSign=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout)
        .unwrap()
        .trim_end_matches('\n')
        .to_owned()
}

fn repository(parent: &Path, name: &str) -> PathBuf {
    git(parent, &["init", "--template=", "-b", "main", name]);
    let repo = parent.join(name).canonicalize().unwrap();
    fs::write(repo.join("code"), "original").unwrap();
    git(&repo, &["add", "code"]);
    git(&repo, &["commit", "-m", "initial"]);
    repo
}

fn park(orb: &Orb, session: &str, text: &str, extra: &[&str]) -> String {
    let mut args = vec!["park", text, "--session", session, "--name", text];
    args.extend_from_slice(extra);
    let row = orb.run(&args);
    format!(
        "{}/{}",
        row["execution_host"].as_str().unwrap(),
        row["thread_id"].as_str().unwrap()
    )
}

fn status(orb: &Orb, key: &str) -> Value {
    orb.run(&["--thread", key, "status"])
}

fn wait_turn(orb: &Orb, key: &str, count: usize) -> Value {
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let state = status(orb, key);
        if state["active"].is_null() && state["turns"].as_array().unwrap().len() == count {
            return state["turns"][count - 1].clone();
        }
        assert!(Instant::now() < deadline, "turn {count} on {key}: {state}");
        thread::sleep(Duration::from_millis(20));
    }
}

fn assert_run(orb: &Orb, key: &str, count: usize, dir: &Path, code: &str) {
    let action = if count == 1 {
        vec!["send"]
    } else {
        vec!["say", "read"]
    };
    orb.run(&[&["--thread", key][..], &action].concat());
    let turn = wait_turn(orb, key, count);
    assert_eq!(turn["outcome"]["kind"], "completed", "{turn}");
    let reply: Value = serde_json::from_str(turn["reply"].as_str().unwrap()).unwrap();
    assert_eq!(reply, json!({"cwd": dir, "code": code}));
}

fn rejected(orb: &Orb, args: &[&str]) -> String {
    let out = orb.command().args(args).output().unwrap();
    assert!(!out.status.success(), "unexpected success: {args:?}");
    String::from_utf8(out.stderr).unwrap()
}

fn shared_and_private(adapter: &str) {
    let mut orb = orb("devbox", adapter);
    let main = repository(&orb.dir, "project with spaces");
    let other = orb.dir.join("other worktree");
    git(
        &main,
        &["worktree", "add", "-b", "other", other.to_str().unwrap()],
    );
    let panes = [main.join("src"), other.join("tests")];
    for pane in &panes {
        fs::create_dir(pane).unwrap();
    }
    orb.start();
    let barrier = Barrier::new(2);
    let first = |i: usize, prompt| {
        barrier.wait();
        park(
            &orb,
            SESSION,
            prompt,
            &["--directory", panes[i].to_str().unwrap()],
        )
    };
    let (a, b) = thread::scope(|s| {
        let a = s.spawn(|| first(0, "write"));
        let b = first(1, "read");
        (a.join().unwrap(), b)
    });
    let shared = PathBuf::from(status(&orb, &a)["context"]["directory"].as_str().unwrap());
    assert!(
        shared == main || shared == other,
        "expected a worktree root, got {shared:?}"
    );
    assert_eq!(status(&orb, &b)["context"]["directory"], json!(shared));
    assert_run(&orb, &a, 1, &shared, "local edit");
    assert_run(&orb, &b, 1, &shared, "local edit");

    let private = orb.dir.join("independent attempt");
    orb.run(&[
        "--thread",
        &b,
        "create-worktree",
        private.to_str().unwrap(),
        "--branch",
        "attempt",
        "--base",
        "main",
    ]);
    let c = park(
        &orb,
        SESSION,
        "read",
        &["--private-checkout", private.to_str().unwrap()],
    );
    let d = park(
        &orb,
        SESSION,
        "read",
        &["--directory", private.to_str().unwrap()],
    );
    assert_run(&orb, &c, 1, &private, "original");
    assert_run(&orb, &d, 1, &shared, "local edit");

    orb.run(&["rename-session", SESSION, "New title"]);
    git(&shared, &["branch", "-m", "renamed-while-closed"]);
    orb.stop();
    orb.start();
    for (key, dir, branch, contents) in [
        (&a, &shared, "renamed-while-closed", "local edit"),
        (&b, &shared, "renamed-while-closed", "local edit"),
        (&c, &private, "attempt", "original"),
        (&d, &shared, "renamed-while-closed", "local edit"),
    ] {
        let view = status(&orb, key);
        assert_eq!(view["summary"]["execution_host"], "devbox");
        assert_eq!(view["summary"]["session_name"], "New title");
        assert_eq!(view["checkout"], json!({"root": dir, "branch": branch}));
        assert_run(&orb, key, 2, dir, contents);
    }
}

#[test]
fn concurrent_command_threads_share_edits_and_keep_private_work_separate_after_restart() {
    shared_and_private("command");
}

#[test]
fn concurrent_codex_threads_start_and_resume_in_their_bound_checkouts() {
    shared_and_private("codex");
}

#[test]
fn plain_directories_and_private_threads_do_not_claim_a_feature_default() {
    let mut orb = orb("devbox", "command");
    let first = repository(&orb.dir, "private");
    let second = repository(&orb.dir, "shared");
    let other = repository(&orb.dir, "other");
    let plain = orb.dir.join("work");
    fs::write(plain.join("code"), "project directory").unwrap();
    orb.start();
    let private = park(
        &orb,
        SESSION,
        "read",
        &["--private-checkout", first.to_str().unwrap()],
    );
    let fallback = park(&orb, SESSION, "read", &[]);
    let bad = [
        "park",
        "read",
        "--session",
        SESSION,
        "--name",
        "invalid",
        "--private-checkout",
    ];
    rejected(&orb, &[&bad[..], &[plain.to_str().unwrap()]].concat());
    rejected(&orb, &[&bad[..], &[first.to_str().unwrap()]].concat());
    let shared = park(
        &orb,
        SESSION,
        "read",
        &["--directory", second.to_str().unwrap()],
    );
    rejected(&orb, &[&bad[..], &[second.to_str().unwrap()]].concat());
    let other_session = park(
        &orb,
        "devbox/feature",
        "read",
        &["--directory", other.to_str().unwrap()],
    );
    orb.stop();
    orb.start();
    let another = park(
        &orb,
        SESSION,
        "read",
        &["--directory", "/missing-starting-pane"],
    );
    assert!(status(&orb, &fallback)["checkout"].is_null());
    for (key, dir, code) in [
        (&private, &first, "original"),
        (&fallback, &plain, "project directory"),
        (&shared, &second, "original"),
        (&another, &second, "original"),
        (&other_session, &other, "original"),
    ] {
        assert_run(&orb, key, 1, dir, code);
    }
}

#[test]
fn nested_repositories_have_distinct_checkout_owners() {
    let mut orb = orb("devbox", "command");
    let outer = repository(&orb.dir, "outer");
    let inner = repository(&outer, "inner");
    orb.start();
    let shared = park(
        &orb,
        SESSION,
        "write",
        &["--directory", inner.to_str().unwrap()],
    );
    let private = park(
        &orb,
        SESSION,
        "read",
        &["--private-checkout", outer.to_str().unwrap()],
    );
    assert_run(&orb, &shared, 1, &inner, "local edit");
    assert_run(&orb, &private, 1, &outer, "original");
    rejected(
        &orb,
        &[
            "park",
            "read",
            "--session",
            "devbox/unrelated",
            "--name",
            "collision",
            "--directory",
            outer.to_str().unwrap(),
        ],
    );
}

#[test]
fn a_plain_project_remains_usable_on_an_execution_host_without_git() {
    let mut orb = orb("devbox", "command");
    let repo = repository(&orb.dir, "git project");
    let mut config: Value = serde_json::from_slice(&fs::read(&orb.config).unwrap()).unwrap();
    let python = Command::new("python3")
        .args(["-c", "import sys; print(sys.executable)"])
        .output()
        .unwrap();
    config["worker"][0] = json!(String::from_utf8(python.stdout).unwrap().trim());
    fs::write(&orb.config, config.to_string()).unwrap();
    fs::write(orb.dir.join("work/code"), "plain project").unwrap();
    fs::create_dir(orb.dir.join("work/.git")).unwrap();
    let mut command = orb.command();
    command.env("PATH", orb.dir.join("no executables"));
    orb.start_command(command);
    let plain = park(&orb, SESSION, "read", &[]);
    assert_run(&orb, &plain, 1, &orb.dir.join("work"), "plain project");
    assert!(
        rejected(
            &orb,
            &[
                "park",
                "read",
                "--name",
                "git",
                "--session",
                SESSION,
                "--directory",
                repo.to_str().unwrap()
            ]
        )
        .contains("Git")
    );
}

#[test]
fn a_failed_save_or_missing_shared_worktree_cannot_redirect_the_feature() {
    let mut orb = orb("devbox", "command");
    let left = repository(&orb.dir, "left");
    let right = repository(&orb.dir, "right");
    orb.start();
    let scratch = orb.dir.join("state.json.tmp");
    fs::create_dir(&scratch).unwrap();
    rejected(
        &orb,
        &[
            "park",
            "read",
            "--name",
            "unsaved",
            "--session",
            SESSION,
            "--directory",
            left.to_str().unwrap(),
        ],
    );
    assert_eq!(orb.run(&["list"]).as_array().unwrap().len(), 1);
    fs::remove_dir(scratch).unwrap();
    let member = park(
        &orb,
        SESSION,
        "write",
        &["--directory", right.to_str().unwrap()],
    );
    fs::rename(right.join(".git"), right.join("hidden git directory")).unwrap();
    let view = status(&orb, &member);
    assert!(view["checkout"].is_null());
    assert!(
        view["checkout_error"]
            .as_str()
            .unwrap()
            .contains("unavailable")
    );
    rejected(
        &orb,
        &[
            "park",
            "read",
            "--name",
            "wrong tree",
            "--session",
            SESSION,
            "--directory",
            left.to_str().unwrap(),
        ],
    );
    orb.run(&["--thread", &member, "send"]);
    let failed = wait_turn(&orb, &member, 1);
    assert_eq!(failed["outcome"]["kind"], "failed");
    assert_eq!(fs::read_to_string(right.join("code")).unwrap(), "original");
    fs::rename(right.join("hidden git directory"), right.join(".git")).unwrap();
    orb.stop();
    orb.start();
    let next = park(&orb, SESSION, "read", &[]);
    assert_run(&orb, &next, 1, &right, "original");
    assert_run(&orb, &member, 2, &right, "original");
}

#[test]
fn old_catalogs_keep_the_saved_provider_directory_and_seed_the_next_teammates_checkout() {
    let mut orb = orb("devbox", "command");
    let repo = repository(&orb.dir, "legacy");
    let nested = repo.join("subdir");
    fs::create_dir(&nested).unwrap();
    fs::write(nested.join("code"), "original launch directory").unwrap();
    let other = repository(&orb.dir, "other");
    orb.start();
    orb.stop();
    let file = orb.dir.join("state.json");
    let mut old: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    old["version"] = json!(2);
    old["threads"]["devbox/default"]["context"]["directory"] = json!(nested);
    fs::write(file, old.to_string()).unwrap();
    orb.start();
    orb.run(&["say", "read"]);
    let reply = wait_turn(&orb, "devbox/default", 1);
    let actual: Value = serde_json::from_str(reply["reply"].as_str().unwrap()).unwrap();
    assert_eq!(
        actual,
        json!({"cwd": nested, "code": "original launch directory"})
    );
    let next = park(
        &orb,
        "devbox/default",
        "read",
        &["--directory", other.to_str().unwrap()],
    );
    assert_run(&orb, &next, 1, &repo, "original");
    orb.stop();
    orb.start();
    assert_eq!(
        status(&orb, "devbox/default")["context"]["directory"],
        json!(nested)
    );
    assert_eq!(status(&orb, &next)["checkout"]["root"], json!(repo));
    // A new nested repository must never take over a resumed provider session.
    git(&nested, &["init", "-b", "replacement"]);
    orb.run(&["say", "write"]);
    assert_eq!(
        wait_turn(&orb, "devbox/default", 2)["outcome"]["kind"],
        "failed"
    );
    assert_eq!(
        fs::read_to_string(nested.join("code")).unwrap(),
        "original launch directory"
    );
}

#[test]
fn two_tmux_composers_race_from_their_panes_and_reopen_on_the_same_branch_and_path() {
    let mut orb = orb("devbox", "command");
    let projects = [
        repository(&orb.dir, "pane one"),
        repository(&orb.dir, "pane two"),
    ];
    orb.start();
    let tm = tmux::Tmux(orb.dir.join("tmux.sock"));
    tm.run(&[
        "-f",
        "/dev/null",
        "new-session",
        "-d",
        "-x",
        "150",
        "-y",
        "42",
        "-s",
        "editors",
        "/bin/sh",
    ]);
    let open = |dir: &Path| {
        tm.run(&[
            "split-window",
            "-d",
            "-P",
            "-F",
            "#{pane_id}",
            "-t",
            "editors:",
            "-c",
            dir.to_str().unwrap(),
            "/bin/sh",
            "-c",
            "exec \"$@\" dashboard --directory \"$PWD\"",
            "sh",
            env!("CARGO_BIN_EXE_orbmux"),
            "-c",
            orb.config.to_str().unwrap(),
        ])
    };
    let panes = projects.each_ref().map(|dir| open(dir));
    for (index, pane) in panes.iter().enumerate() {
        tm.shows(pane, "n new thread");
        tm.keys(pane, &["n"]);
        tm.shows(pane, projects[index].to_str().unwrap());
        tm.run(&["send-keys", "-t", pane, "-l", &format!("from pane {index}")]);
    }
    let barrier = Barrier::new(2);
    let save = |pane: &str| {
        barrier.wait();
        tm.keys(pane, &["F4"]);
    };
    thread::scope(|s| {
        s.spawn(|| save(&panes[0]));
        save(&panes[1]);
    });
    for pane in &panes {
        tm.shows(pane, "n new thread");
        tm.keys(pane, &["q"]);
    }
    let rows = orb.run(&["list"]);
    let mut members = rows.as_array().unwrap().iter().filter(|row| {
        row["thread_name"]
            .as_str()
            .unwrap()
            .starts_with("from pane")
    });
    let default = orb.run(&["session", "devbox/default"])["checkouts"]["devbox"].clone();
    assert!(projects.iter().any(|dir| json!(dir) == default));
    for _ in 0..2 {
        let key = format!(
            "devbox/{}",
            members.next().unwrap()["thread_id"].as_str().unwrap()
        );
        let pane = tm.dashboard(&orb, &["--thread", &key]);
        tm.shows(&pane, "main ·");
        tm.shows(&pane, default.as_str().unwrap());
        assert_eq!(
            tm.run(&["display-message", "-p", "-t", &pane, "#{pane_current_path}"]),
            default.as_str().unwrap()
        );
        tm.keys(&pane, &["q"]);
    }
    assert!(members.next().is_none());
}

#[test]
fn only_a_reachable_announced_commit_crosses_between_execution_orbs() {
    let mut dev = orb("devbox", "command");
    let mut build = orb("buildbox", "command");
    let source = repository(&dev.dir, "sender");
    let remote = dev.dir.join("published.git");
    git(&dev.dir, &["clone", "--bare", "sender", "published.git"]);
    git(&source, &["remote", "add", "publish", "../published.git"]);
    git(&build.dir, &["clone", remote.to_str().unwrap(), "receiver"]);
    let receiver = build.dir.join("receiver");
    dev.start();
    build.start();
    let sender = park(
        &dev,
        SESSION,
        "read",
        &["--directory", source.to_str().unwrap()],
    );
    let tester = park(
        &build,
        SESSION,
        "read",
        &["--directory", receiver.to_str().unwrap()],
    );
    fs::write(source.join("code"), "staged fix").unwrap();
    git(&source, &["add", "code"]);
    fs::write(source.join("code"), "unpublished edit").unwrap();
    fs::write(source.join("notes"), "sender only").unwrap();
    assert_run(&build, &tester, 1, &receiver, "original");
    git(&source, &["commit", "-m", "fix"]);
    let id = git(&source, &["rev-parse", "HEAD"]);
    let reference = "refs/heads/main";
    let announce = ["--thread", &sender, "handoff", "publish", reference];
    assert!(rejected(&dev, &announce).contains("unavailable"));
    git(&source, &["push", "publish", "main"]);
    let revision = dev.run(&announce);
    assert_eq!(
        revision,
        json!({"repository": remote, "ref": reference, "commit": id})
    );
    fs::write(source.join("newer"), "after announcement").unwrap();
    git(&source, &["add", "newer"]);
    git(&source, &["commit", "-m", "move tip"]);
    git(&source, &["push", "publish", "main"]);
    fs::write(receiver.join("code"), "receiver edit").unwrap();
    let verified = build.dir.join("verify fix");
    let verify = |path: &Path| {
        vec![
            "--thread".to_owned(),
            tester.clone(),
            "verify-revision".into(),
            revision["repository"].as_str().unwrap().into(),
            reference.into(),
            id.clone(),
            path.to_str().unwrap().into(),
        ]
    };
    let run_verify = |path: &Path| {
        let args = verify(path);
        build.command().args(args).output().unwrap()
    };
    let result = run_verify(&verified);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let pinned = park(
        &build,
        SESSION,
        "read",
        &["--private-checkout", verified.to_str().unwrap()],
    );
    assert_run(&build, &pinned, 1, &verified, "staged fix");
    assert_eq!(git(&verified, &["rev-parse", "HEAD"]), id);
    assert_eq!(
        status(&build, &pinned)["checkout"],
        json!({"root": verified, "branch": null})
    );
    assert!(!verified.join("newer").exists() && !verified.join("notes").exists());
    git(
        &source,
        &["push", "--force", "publish", "HEAD~2:refs/heads/main"],
    );
    let unavailable = build.dir.join("rewound");
    let result = run_verify(&unavailable);
    assert!(
        !result.status.success() && String::from_utf8_lossy(&result.stderr).contains("unavailable")
    );
    assert!(!unavailable.exists());
    assert_run(&build, &tester, 2, &receiver, "receiver edit");
    assert_eq!(
        fs::read_to_string(source.join("code")).unwrap(),
        "unpublished edit"
    );
}
