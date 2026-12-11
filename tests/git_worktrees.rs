#[path = "../src/worktrees/git.rs"]
mod git;

use std::{
    ffi::OsStr,
    fs,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    process::Command,
    sync::Barrier,
    thread,
};
use uuid::Uuid;

struct Sandbox(PathBuf);

impl Sandbox {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("orbmux git {}", Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        Self(root)
    }

    fn repository(&self, name: &str) -> PathBuf {
        run(&self.0, &["init", "--template=", "-b", "main", name]);
        let repo = self.0.join(name);
        fs::write(repo.join("code"), "original\n").unwrap();
        run(&repo, &["add", "code"]);
        run(&repo, &["commit", "-m", "initial"]);
        repo
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn run(cwd: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(cwd)
        .args([
            "-c",
            "user.name=Orbmux Test",
            "-c",
            "user.email=test@example.invalid",
        ])
        .args(["-c", "commit.gpgSign=false", "-c", "tag.gpgSign=false"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?} in {}: {}",
        cwd.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)
        .unwrap()
        .trim_end_matches('\n')
        .to_owned()
}

fn dirty(repo: &Path) {
    fs::write(repo.join("code"), "in the index\n").unwrap();
    run(repo, &["add", "code"]);
    fs::write(repo.join("code"), "local edit\n").unwrap();
    fs::write(repo.join("notes"), "local notes\n").unwrap();
}

#[test]
fn working_diff_preserves_staged_and_unstaged_edits_and_lists_untracked_files() {
    let tmp = Sandbox::new();
    let repo = tmp.repository("diff");
    assert_eq!(git::working_diff(&repo).unwrap(), "Working tree is clean");
    dirty(&repo);
    fs::create_dir(repo.join("nested")).unwrap();
    let before = run(&repo, &["status", "--porcelain"]);
    let rows = git::working_diff(&repo.join("nested")).unwrap();
    for text in [
        "Staged changes",
        "+in the index",
        "Unstaged changes",
        "+local edit",
        "Untracked files\nnotes",
    ] {
        assert!(rows.contains(text), "{rows}");
    }
    assert_eq!(run(&repo, &["status", "--porcelain"]), before);
}

#[test]
fn test_targets_cover_an_unborn_dirty_tree_and_a_published_sha256_commit() {
    let tmp = Sandbox::new();
    let repo = tmp.0.join("source");
    run(
        &tmp.0,
        &[
            "init",
            "--template=",
            "--object-format=sha256",
            "-b",
            "main",
            "source",
        ],
    );
    fs::write(repo.join("fixture"), "uncommitted").unwrap();
    let shared = git::shared_revision(&repo).unwrap();
    assert!(
        shared.contains("unborn") && shared.contains("dirty"),
        "{shared}"
    );
    run(&repo, &["add", "fixture"]);
    run(&repo, &["commit", "-m", "fixture"]);
    let commit = run(&repo, &["rev-parse", "HEAD"]);
    let copy =
        git::checkout_test_revision(&tmp.0, repo.to_str().unwrap(), "main", &commit).unwrap();
    assert_eq!(run(&copy.root, &["rev-parse", "HEAD"]), commit);
    assert_eq!(
        fs::read_to_string(copy.root.join("fixture")).unwrap(),
        "uncommitted"
    );
}

fn assert_dirty(repo: &Path, head: &str) {
    assert_eq!(run(repo, &["rev-parse", "HEAD"]), head);
    assert_eq!(run(repo, &["show", ":code"]), "in the index");
    assert_eq!(
        fs::read_to_string(repo.join("code")).unwrap(),
        "local edit\n"
    );
    assert_eq!(
        fs::read_to_string(repo.join("notes")).unwrap(),
        "local notes\n"
    );
    assert_eq!(run(repo, &["status", "--porcelain"]), "MM code\n?? notes");
}

#[test]
fn discovers_and_reuses_the_dirty_checkout_containing_a_subdirectory() {
    let tmp = Sandbox::new();
    let repo = tmp.repository("work tree ");
    let nested = repo.join("a/b");
    fs::create_dir_all(&nested).unwrap();
    run(&repo, &["tag", "main"]); // A tag with the same name must not qualify the branch label.
    let head = run(&repo, &["rev-parse", "HEAD"]);
    dirty(&repo);

    let checkout = git::discover(&nested).unwrap().unwrap();
    assert_eq!(checkout.root, repo.canonicalize().unwrap());
    assert_eq!(checkout.branch.as_deref(), Some("main"));
    assert_eq!(git::reuse(&nested).unwrap(), checkout);
    assert_dirty(&repo, &head);
}

#[test]
fn distinguishes_a_non_git_directory_and_a_bare_repo_from_an_invalid_start() {
    let tmp = Sandbox::new();
    run(&tmp.0, &["init", "--bare", "remote.git"]);
    assert_eq!(git::discover(&tmp.0).unwrap(), None);
    assert_eq!(git::discover(&tmp.0.join("remote.git")).unwrap(), None);
    assert!(git::reuse(&tmp.0).is_err());
    assert!(git::discover(&tmp.0.join("missing")).is_err());
    fs::write(tmp.0.join(".git"), "gitdir: missing\n").unwrap();
    assert!(git::discover(&tmp.0).is_err());
}

#[test]
fn discovers_an_unborn_branch_at_a_non_utf8_path_ending_in_a_newline() {
    let tmp = Sandbox::new();
    let repo = tmp.0.join(OsStr::from_bytes(b"tree-\xff\n"));
    fs::create_dir(&repo).unwrap();
    run(&repo, &["init", "-q", "-b", "first-branch"]);
    let checkout = git::reuse(&repo).unwrap();
    assert_eq!(checkout.root, repo.canonicalize().unwrap());
    assert_eq!(checkout.branch.as_deref(), Some("first-branch"));
}

#[test]
fn creates_a_linked_branch_from_the_selected_base_and_discovers_detached_head() {
    let tmp = Sandbox::new();
    let repo = tmp.repository("main tree");
    let base = run(&repo, &["rev-parse", "HEAD"]);
    run(&repo, &["tag", "base"]);
    fs::write(repo.join("code"), "newer\n").unwrap();
    run(&repo, &["commit", "-am", "advance main"]);
    let head = run(&repo, &["rev-parse", "HEAD"]);
    dirty(&repo);
    let nested = repo.join("nested");
    fs::create_dir(&nested).unwrap();

    let checkout = git::create(
        &nested,
        Path::new("../../feature tree"),
        "topic/fix",
        "base",
    )
    .unwrap();
    assert_eq!(
        checkout.root,
        tmp.0.join("feature tree").canonicalize().unwrap()
    );
    assert_eq!(checkout.branch.as_deref(), Some("topic/fix"));
    assert_eq!(run(&checkout.root, &["rev-parse", "HEAD"]), base);
    assert_eq!(
        run(&checkout.root, &["symbolic-ref", "HEAD"]),
        "refs/heads/topic/fix"
    );
    assert_eq!(
        fs::read_to_string(checkout.root.join("code")).unwrap(),
        "original\n"
    );
    assert_eq!(run(&repo, &["rev-parse", "refs/heads/topic/fix"]), base);
    run(&checkout.root, &["switch", "--detach"]);
    fs::create_dir(checkout.root.join("nested")).unwrap();
    let detached = git::reuse(&checkout.root.join("nested")).unwrap();
    assert_eq!(detached.root, checkout.root);
    assert_eq!(detached.branch, None);
    assert_dirty(&repo, &head);
}

#[test]
fn conflicting_branch_occupied_path_and_bad_base_leave_no_partial_worktree_or_branch() {
    let tmp = Sandbox::new();
    let repo = tmp.repository("main");
    let head = run(&repo, &["rev-parse", "HEAD"]);
    run(&repo, &["branch", "taken"]);
    dirty(&repo);
    let before = run(&repo, &["worktree", "list", "--porcelain"]);
    let refs = run(&repo, &["show-ref"]);
    let dest = tmp.0.join("new tree");
    assert!(git::create(&repo, &dest, "taken", "HEAD").is_err());
    assert!(git::create(&repo, &dest, "main", "HEAD").is_err());
    assert!(git::create(&repo, &dest, "unused", "unknown-base").is_err());
    assert!(!dest.exists());
    assert!(git::create(&repo, &repo, "unused", "HEAD").is_err());
    assert_eq!(run(&repo, &["worktree", "list", "--porcelain"]), before);
    assert_eq!(run(&repo, &["show-ref"]), refs);
    assert_dirty(&repo, &head);
}

#[test]
fn concurrent_requests_for_one_branch_leave_one_registered_checkout() {
    let tmp = Sandbox::new();
    let repo = tmp.repository("source");
    let destinations = [tmp.0.join("left tree"), tmp.0.join("right tree")];
    let start = Barrier::new(2);
    let outcomes = thread::scope(|scope| {
        let jobs = destinations.each_ref().map(|dest| {
            scope.spawn(|| {
                start.wait();
                git::create(&repo, dest, "feature", "HEAD")
            })
        });
        jobs.map(|job| job.join().unwrap())
    });
    assert_eq!(outcomes.iter().filter(|outcome| outcome.is_ok()).count(), 1);
    for (result, dest) in outcomes.into_iter().zip(destinations) {
        if result.is_ok() {
            assert_eq!(
                git::reuse(&dest).unwrap().branch.as_deref(),
                Some("feature")
            );
        } else {
            assert!(!dest.exists());
        }
    }
    assert_eq!(
        run(&repo, &["worktree", "list", "--porcelain"])
            .lines()
            .filter(|line| line.starts_with("worktree "))
            .count(),
        2
    );
}

const REVIEW_REF: &str = "refs/heads/review";

struct Handoff {
    tmp: Sandbox,
    sender: PathBuf,
    receiver: PathBuf,
    original: String,
    announced: String,
}

impl Handoff {
    fn new() -> Self {
        let tmp = Sandbox::new();
        let sender = tmp.repository("sender");
        run(
            &tmp.0,
            &[
                "clone",
                "--bare",
                "--no-local",
                "sender",
                "published repo.git",
            ],
        );
        run(
            &sender,
            &["remote", "add", "publish", "../published repo.git"],
        );
        run(
            &tmp.0,
            &["clone", "--no-local", "published repo.git", "receiver"],
        );
        let receiver = tmp.0.join("receiver");
        let original = run(&receiver, &["rev-parse", "HEAD"]);
        run(&receiver, &["fetch", "origin", "main"]); // An existing FETCH_HEAD to preserve.
        dirty(&receiver);

        fs::write(sender.join("code"), "published fix\n").unwrap();
        run(&sender, &["add", "code"]);
        fs::write(sender.join("code"), "later unpublished edit\n").unwrap();
        run(&sender, &["commit", "-m", "publish only the staged change"]);
        let announced = run(&sender, &["rev-parse", "HEAD"]);
        run(&sender, &["push", "publish", "HEAD:refs/heads/review"]);
        Self {
            tmp,
            sender,
            receiver,
            original,
            announced,
        }
    }
}

#[test]
fn a_sender_on_detached_head_can_announce_an_older_commit_through_a_fetch_url() {
    let h = Handoff::new();
    let nested = h.sender.join("from a subdirectory");
    fs::create_dir(&nested).unwrap();
    assert_eq!(
        git::published_head(&nested, "publish", REVIEW_REF)
            .unwrap()
            .0,
        h.tmp.0.join("published repo.git").to_str().unwrap()
    );
    let url = format!("file://{}", h.tmp.0.join("published repo.git").display());
    run(&h.sender, &["remote", "set-url", "publish", &url]);
    let detached = h.tmp.0.join("detached sender");
    run(
        &h.sender,
        &[
            "worktree",
            "add",
            "--detach",
            detached.to_str().unwrap(),
            &h.original,
        ],
    );
    assert_eq!(
        git::published_head(&detached, "publish", REVIEW_REF).unwrap(),
        (url, h.original)
    );
    run(&h.tmp.0, &["init", "-q", "-b", "empty", "unborn"]);
    let err = git::published_head(
        &h.tmp.0.join("unborn"),
        h.sender.to_str().unwrap(),
        REVIEW_REF,
    )
    .unwrap_err();
    assert!(err.to_string().contains("no commit"), "{err:#}");
}

#[test]
fn the_handoff_advertises_the_shared_url_when_the_sender_fetches_through_a_local_mirror() {
    let h = Handoff::new();
    let shared_url = "https://code.example.invalid/team/review.git";
    let mirror = format!("file://{}", h.tmp.0.join("published repo.git").display());
    run(&h.sender, &["remote", "set-url", "publish", shared_url]);
    run(
        &h.sender,
        &["config", &format!("url.{mirror}.insteadOf"), shared_url],
    );
    let (repository, commit) = git::published_head(&h.sender, "publish", REVIEW_REF).unwrap();
    assert_eq!(repository, shared_url);
    assert_eq!(commit, h.announced);
    let authenticated = "https://operator:example-only@code.example.invalid/team/review.git";
    run(&h.sender, &["remote", "set-url", "publish", authenticated]);
    run(
        &h.sender,
        &[
            "config",
            "--add",
            &format!("url.{mirror}.insteadOf"),
            authenticated,
        ],
    );
    assert_eq!(
        git::published_head(&h.sender, "publish", REVIEW_REF)
            .unwrap()
            .0,
        shared_url
    );
}

#[test]
fn advanced_ref_checks_out_only_the_announced_commit_and_preserves_both_workspaces() {
    let h = Handoff::new();
    fs::write(h.sender.join("newer"), "only at the tip\n").unwrap();
    run(&h.sender, &["add", "newer"]);
    run(&h.sender, &["commit", "-m", "advance review"]);
    run(&h.sender, &["push", "publish", "HEAD:refs/heads/review"]);
    run(&h.receiver, &["tag", "receiver-only"]);
    run(&h.receiver, &["config", "fetch.prune", "true"]);
    run(&h.receiver, &["config", "fetch.pruneTags", "true"]);
    let refs = run(&h.receiver, &["show-ref"]);
    let fetch_head = h.receiver.join(".git/FETCH_HEAD");
    let before = fs::read(&fetch_head).unwrap();
    let nested = h.receiver.join("from here");
    fs::create_dir(&nested).unwrap();

    let dest = h.tmp.0.join("run tests here");
    let verified =
        git::verify_revision(&nested, &dest, "origin", REVIEW_REF, &h.announced).unwrap();
    assert_eq!(verified.root, dest.canonicalize().unwrap());
    assert_eq!(verified.branch, None);
    assert_eq!(run(&dest, &["rev-parse", "HEAD"]), h.announced);
    assert_eq!(run(&dest, &["rev-parse", "--abbrev-ref", "HEAD"]), "HEAD");
    assert_eq!(run(&dest, &["status", "--porcelain"]), "");
    assert_eq!(
        fs::read_to_string(dest.join("code")).unwrap(),
        "published fix\n"
    );
    assert!(!dest.join("newer").exists());
    assert!(!dest.join("notes").exists());
    assert_eq!(
        fs::read_to_string(h.sender.join("code")).unwrap(),
        "later unpublished edit\n"
    );
    assert_eq!(run(&h.sender, &["status", "--porcelain"]), " M code");
    assert_dirty(&h.receiver, &h.original);
    assert_eq!(
        run(&h.receiver, &["symbolic-ref", "HEAD"]),
        "refs/heads/main"
    );
    assert_eq!(run(&h.receiver, &["show-ref"]), refs);
    assert_eq!(fs::read(fetch_head).unwrap(), before);
}

#[test]
fn a_rewound_or_deleted_ref_cannot_vouch_for_a_cached_commit() {
    let h = Handoff::new();
    let remote = h.tmp.0.join("published repo.git");
    let remote = remote.to_str().unwrap();
    let verified = h.tmp.0.join("verified before rewind");
    git::verify_revision(&h.receiver, &verified, remote, REVIEW_REF, &h.announced).unwrap();
    let rewind = format!("{}:{REVIEW_REF}", h.original);
    run(&h.sender, &["push", "--force", "publish", &rewind]);
    let trees = run(&h.receiver, &["worktree", "list", "--porcelain"]);
    let refs = run(&h.receiver, &["show-ref"]);
    let dest = h.tmp.0.join("should not exist");

    for commit in [&h.announced, &"f".repeat(h.announced.len())] {
        let error =
            git::verify_revision(&h.receiver, &dest, remote, REVIEW_REF, commit).unwrap_err();
        let message = format!("{error:#}");
        assert!(
            message.contains(commit) && message.contains(REVIEW_REF),
            "{message}"
        );
        assert!(message.contains("unavailable"), "{message}");
    }
    run(&h.sender, &["push", "publish", "--delete", "review"]);
    assert!(git::verify_revision(&h.receiver, &dest, remote, REVIEW_REF, &h.original).is_err());
    assert!(!dest.exists());
    assert_eq!(
        run(&h.receiver, &["worktree", "list", "--porcelain"]),
        trees
    );
    assert_eq!(run(&h.receiver, &["show-ref"]), refs);
    assert_eq!(run(&verified, &["rev-parse", "HEAD"]), h.announced);
    assert_dirty(&h.receiver, &h.original);
}

#[test]
fn verifies_an_annotated_tag_but_requires_the_full_id_of_its_commit() {
    let h = Handoff::new();
    run(&h.sender, &["tag", "-a", "candidate", "-m", "for review"]);
    let tag = "refs/tags/candidate";
    run(&h.sender, &["push", "publish", tag]);
    let tag_id = run(&h.sender, &["rev-parse", tag]);
    let blob_id = run(&h.sender, &["rev-parse", "HEAD:code"]);
    let dest = h.tmp.0.join("tag check");
    let mut invalid_ids = vec!["HEAD", &h.announced[..12], &tag_id, &blob_id];
    if h.announced.len() == 64 {
        invalid_ids.push(&h.announced[..40]);
    }
    for invalid in invalid_ids {
        assert!(
            git::verify_revision(&h.receiver, &dest, "origin", tag, invalid).is_err(),
            "{invalid}"
        );
        assert!(!dest.exists());
    }
    let verified = git::verify_revision(&h.receiver, &dest, "origin", tag, &h.announced).unwrap();
    assert_eq!(run(&verified.root, &["rev-parse", "HEAD"]), h.announced);
    assert_dirty(&h.receiver, &h.original);
}

#[test]
fn verification_uses_the_announced_repository_even_when_another_has_the_same_ref() {
    let h = Handoff::new();
    let cached = h.tmp.0.join("cached");
    git::verify_revision(&h.receiver, &cached, "origin", REVIEW_REF, &h.announced).unwrap();
    run(&h.tmp.0, &["init", "--bare", "second repo.git"]);
    let other = h.tmp.0.join("second repo.git");
    let other = other.to_str().unwrap();
    run(
        &h.sender,
        &["push", other, &format!("{}:{REVIEW_REF}", h.original)],
    );
    let dest = h.tmp.0.join("second check");
    assert!(git::verify_revision(&h.receiver, &dest, other, REVIEW_REF, &h.announced).is_err());
    assert!(!dest.exists());
    let verified =
        git::verify_revision(&h.receiver, &dest, other, REVIEW_REF, &h.original).unwrap();
    assert_eq!(run(&verified.root, &["rev-parse", "HEAD"]), h.original);
    assert_dirty(&h.receiver, &h.original);
}

#[test]
fn invalid_fetch_refs_and_an_occupied_destination_preserve_receiver_state() {
    let h = Handoff::new();
    let refs = run(&h.receiver, &["show-ref"]);
    let trees = run(&h.receiver, &["worktree", "list", "--porcelain"]);
    let dest = h.tmp.0.join("unused");
    for reference in ["", "refs/heads/*", "review:refs/heads/main", "+review"] {
        assert!(
            git::verify_revision(&h.receiver, &dest, "origin", reference, &h.announced).is_err(),
            "{reference}"
        );
    }
    assert!(!dest.exists());
    assert!(
        git::verify_revision(&h.receiver, &h.receiver, "origin", REVIEW_REF, &h.announced).is_err()
    );
    assert_eq!(run(&h.receiver, &["show-ref"]), refs);
    assert_eq!(
        run(&h.receiver, &["worktree", "list", "--porcelain"]),
        trees
    );
    assert_dirty(&h.receiver, &h.original);
}

#[test]
fn fetches_a_reachable_ancestor_missing_from_a_shallow_receiver() {
    let h = Handoff::new();
    run(
        &h.sender,
        &["commit", "--allow-empty", "-m", "advanced tip"],
    );
    run(&h.sender, &["push", "publish", "HEAD:refs/heads/review"]);
    let tip = run(&h.sender, &["rev-parse", "HEAD"]);
    let url = format!("file://{}", h.tmp.0.join("published repo.git").display());
    run(
        &h.tmp.0,
        &["clone", "--depth=1", "--branch", "review", &url, "shallow"],
    );
    let shallow = h.tmp.0.join("shallow");
    assert_eq!(
        run(&shallow, &["rev-parse", "--is-shallow-repository"]),
        "true"
    );
    dirty(&shallow);

    let tip_tree = h.tmp.0.join("shallow tip");
    git::verify_revision(&shallow, &tip_tree, "origin", REVIEW_REF, &tip).unwrap();
    assert_eq!(
        run(&shallow, &["rev-parse", "--is-shallow-repository"]),
        "true",
        "verifying the fetched tip needs no extra history"
    );
    let dest = h.tmp.0.join("shallow review");
    let verified =
        git::verify_revision(&shallow, &dest, "origin", REVIEW_REF, &h.announced).unwrap();
    assert_eq!(run(&verified.root, &["rev-parse", "HEAD"]), h.announced);
    assert_eq!(
        fs::read_to_string(dest.join("code")).unwrap(),
        "published fix\n"
    );
    assert_dirty(&shallow, &tip);
}

#[test]
fn parallel_handoffs_pin_each_requests_own_ref() {
    let h = Handoff::new();
    let start = Barrier::new(4);
    let refs = run(&h.receiver, &["show-ref"]);
    thread::scope(|scope| {
        for n in 0..4 {
            let (reference, commit, content) = if n % 2 == 0 {
                ("main", &h.original, "original\n")
            } else {
                (REVIEW_REF, &h.announced, "published fix\n")
            };
            let dest = h.tmp.0.join(format!("concurrent {n}"));
            let receiver = &h.receiver;
            let start = &start;
            scope.spawn(move || {
                start.wait();
                let tree =
                    git::verify_revision(receiver, &dest, "origin", reference, commit).unwrap();
                assert_eq!(run(&tree.root, &["rev-parse", "HEAD"]), *commit);
                assert_eq!(fs::read_to_string(tree.root.join("code")).unwrap(), content);
            });
        }
    });
    assert_eq!(run(&h.receiver, &["show-ref"]), refs);
    assert_dirty(&h.receiver, &h.original);
}
