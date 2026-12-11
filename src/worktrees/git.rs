//! Git checkout operations on the execution host.
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    ffi::OsStr,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
};
use uuid::Uuid;

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Checkout {
    pub root: PathBuf,
    pub branch: Option<String>,
}

/// Find the containing working tree. A directory outside a checkout (including
/// a bare repository) has no checkout. An inaccessible or broken repo is an error.
pub fn discover(directory: &Path) -> Result<Option<Checkout>> {
    let top = git(directory)
        .args(["rev-parse", "--show-toplevel"])
        .output();
    if top
        .as_ref()
        .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
        && directory.is_dir()
    {
        // A plain project can still run its worker on a host without Git.
        // A worktree marker requires Git to resolve it, including a linked tree.
        let path = directory.canonicalize()?;
        if path
            .ancestors()
            .all(|parent| match parent.join(".git").read_dir() {
                Ok(mut entries) => entries.next().is_none(),
                Err(e) => e.kind() == std::io::ErrorKind::NotFound,
            })
        {
            return Ok(None);
        }
    }
    let top =
        top.with_context(|| format!("discovering a Git checkout in {}", directory.display()))?;
    if !top.status.success()
        && (top.stderr.starts_with(b"fatal: not a git repository (")
            || top
                .stderr
                .starts_with(b"fatal: this operation must be run in a work tree"))
    {
        return Ok(None);
    }
    let bytes = checked(top)?;
    // Git writes the raw path followed by one LF. Whitespace can belong to the name.
    let root = PathBuf::from(OsStr::from_bytes(
        bytes.strip_suffix(b"\n").unwrap_or(&bytes),
    ));
    let head = git(&root)
        .args(["symbolic-ref", "--quiet", "HEAD"])
        .output()?;
    let branch = if head.status.code() == Some(1) {
        None // Detached HEAD.
    } else {
        let name = String::from_utf8(checked(head)?).context("branch name is not UTF-8")?;
        Some(
            name.trim_end_matches('\n')
                .strip_prefix("refs/heads/")
                .context("HEAD does not name a local branch")?
                .to_owned(),
        )
    };
    Ok(Some(Checkout { root, branch }))
}

/// Select an existing working tree, including its index and local edits.
pub fn reuse(directory: &Path) -> Result<Checkout> {
    discover(directory)?
        .with_context(|| format!("no Git checkout contains {}", directory.display()))
}

/// Read each part separately so staged and unstaged edits to the same file stay visible.
pub fn working_diff(directory: &Path) -> Result<String> {
    use std::{io::Read, process::Stdio};
    const LIMIT: u64 = 128 * 1024;
    let root = reuse(directory)?.root;
    let mut sections = Vec::new();
    for (heading, args) in [
        (
            "Staged changes",
            &[
                "diff",
                "--cached",
                "--no-color",
                "--no-ext-diff",
                "--no-textconv",
                "--",
            ][..],
        ),
        (
            "Unstaged changes",
            &["diff", "--no-color", "--no-ext-diff", "--no-textconv", "--"],
        ),
        (
            "Untracked files",
            &["ls-files", "--others", "--exclude-standard"],
        ),
    ] {
        let mut child = git(&root)
            .arg("--no-optional-locks")
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()
            .context("starting Git diff")?;
        let mut bytes = Vec::new();
        let read = child
            .stdout
            .take()
            .unwrap()
            .take(LIMIT + 1)
            .read_to_end(&mut bytes);
        let truncated = bytes.len() as u64 > LIMIT;
        if truncated || read.is_err() {
            let _ = child.kill();
        }
        let status = child.wait()?;
        read?;
        ensure!(
            truncated || status.success(),
            "Git could not read {heading} ({status})"
        );
        if !bytes.is_empty() {
            bytes.truncate(LIMIT as usize);
            let body = String::from_utf8_lossy(&bytes);
            let tail = if truncated {
                "\n… output truncated at 128 KiB"
            } else {
                ""
            };
            sections.push(format!("{heading}\n{}{tail}", body.trim_end_matches('\n')));
        }
    }
    Ok(if sections.is_empty() {
        "Working tree is clean".into()
    } else {
        sections.join("\n\n")
    })
}

/// Create a linked worktree on a new branch at `base`. A relative destination
/// is resolved from `directory`, which may be a subdirectory of the source tree.
pub fn create(directory: &Path, destination: &Path, branch: &str, base: &str) -> Result<Checkout> {
    run(git(directory).args(["check-ref-format", &format!("refs/heads/{branch}")]))
        .with_context(|| format!("invalid Git branch name {branch:?}"))?;
    // 'worktree add -b' creates the branch even when the destination is occupied.
    // Delay allocating the branch until Git has successfully populated the tree.
    let root = add_detached(directory, destination, base)?;
    if let Err(err) = run(git(&root).args(["switch", "-c", branch])) {
        run(git(directory).args(["worktree", "remove", "--"]).arg(&root)).with_context(|| {
            format!(
                "could not remove {} after branch creation failed: {err}",
                root.display()
            )
        })?;
        return Err(err);
    }
    Ok(Checkout {
        root,
        branch: Some(branch.to_owned()),
    })
}

/// Fetch a named ref and check out its announced commit in a separate, detached
/// worktree. `repository` can be a configured remote, URL, or repository path.
/// A shallow receiver fetches deeper history only if it cannot establish ancestry.
/// The caller owns the new worktree and can remove it with `git worktree remove`.
pub fn verify_revision(
    receiver: &Path,
    destination: &Path,
    repository: &str,
    reference: &str,
    commit: &str,
) -> Result<Checkout> {
    with_verified_commit(receiver, repository, reference, commit, false, || {
        Ok(Checkout {
            root: add_detached(receiver, destination, commit)?,
            branch: None,
        })
    })
}

/// Keep both the detached tree and its Git administration inside the attempt's
/// disposable directory. The tester need not have a clean (or existing) clone.
pub fn checkout_test_revision(
    scratch: &Path,
    repository: &str,
    reference: &str,
    commit: &str,
) -> Result<Checkout> {
    let id = Uuid::new_v4();
    let database = scratch.join(format!("{id}.git"));
    ensure!(is_object_id(commit), "supply a full Git commit ID");
    let format = if commit.len() == 64 {
        "--object-format=sha256"
    } else {
        "--object-format=sha1"
    };
    run(git(scratch)
        .args(["init", "--bare", "--template=", format, "--"])
        .arg(&database))?;
    run(git(&database).args(["config", "core.hooksPath", "/dev/null"]))?;
    with_verified_commit(&database, repository, reference, commit, true, || {
        Ok(Checkout {
            root: add_detached(&database, &scratch.join(id.to_string()), commit)?,
            branch: None,
        })
    })
}

pub fn shared_revision(directory: &Path) -> Result<String> {
    let head = git(directory)
        .args(["rev-parse", "--verify", "--quiet", "HEAD^{commit}"])
        .output()?;
    let head = if head.status.code() == Some(1) {
        "unborn HEAD".to_owned()
    } else {
        String::from_utf8(checked(head)?)?.trim_end().to_owned()
    };
    let dirty = !run(git(directory).args(["status", "--porcelain", "--untracked-files=normal"]))?
        .is_empty();
    let condition = if dirty { "dirty" } else { "clean" };
    Ok(format!(
        "shared worktree {} at {head} ({condition})",
        directory.display()
    ))
}

/// Expand sender-local remote names and paths before giving the source to another host.
pub fn published_head(
    directory: &Path,
    repository: &str,
    reference: &str,
) -> Result<(String, String)> {
    ensure!(!repository.is_empty(), "missing Git repository");
    let root = reuse(directory)?.root;
    let fetch_url = repository_location(&root, repository)?;
    let commit = git_line(git(&root).args(["rev-parse", "--verify", "HEAD^{commit}"]))
        .context("checkout has no commit to hand off")?;
    with_verified_commit(&root, repository, reference, &commit, false, || Ok(()))?;
    Ok((fetch_url, commit))
}

fn repository_location(directory: &Path, repository: &str) -> Result<String> {
    // Fetch uses the first configured URL. Local insteadOf rewrites and HTTP
    // credentials are for this execution host and must not travel with the ref.
    let config = git(directory)
        .args([
            "config",
            "--null",
            "--get-all",
            &format!("remote.{repository}.url"),
        ])
        .output()?;
    let url = if config.status.code() == Some(1) {
        repository.to_owned()
    } else {
        let urls = checked(config)?;
        String::from_utf8(
            urls.split(|&byte| byte == 0)
                .next()
                .unwrap_or_default()
                .to_vec(),
        )?
    };
    ensure!(!url.is_empty(), "empty Git fetch URL");
    if url.starts_with("https://") || url.starts_with("http://") {
        let mut parsed = reqwest::Url::parse(&url).context("invalid HTTP fetch URL")?;
        parsed
            .set_password(None)
            .map_err(|_| anyhow::anyhow!("invalid HTTP fetch URL"))?;
        parsed
            .set_username("")
            .map_err(|_| anyhow::anyhow!("invalid HTTP fetch URL"))?;
        return Ok(parsed.into());
    }
    // In Git's scp-like syntax a colon before the first slash identifies the host.
    if url
        .split('/')
        .next()
        .is_some_and(|first| first.contains(':'))
    {
        return Ok(url);
    }
    let path = directory
        .join(&url)
        .canonicalize()
        .with_context(|| format!("locating Git repository {url}"))?;
    path.into_os_string()
        .into_string()
        .map_err(|_| anyhow::anyhow!("repository path is not UTF-8"))
}

fn git_line(command: &mut Command) -> Result<String> {
    let line = String::from_utf8(run(command)?).context("Git returned non-UTF-8 text")?;
    Ok(line.strip_suffix('\n').unwrap_or(&line).to_owned())
}

fn with_verified_commit<T>(
    receiver: &Path,
    repository: &str,
    reference: &str,
    commit: &str,
    peer_test: bool,
    use_commit: impl FnOnce() -> Result<T>,
) -> Result<T> {
    ensure!(
        is_object_id(commit),
        "expected a full Git commit ID, got {commit:?}"
    );
    ensure!(!repository.is_empty(), "missing Git repository");
    ensure!(
        !reference.starts_with(['+', '-']) && !is_object_id(reference),
        "expected a named Git ref, got {reference:?}"
    );
    run(git(receiver).args(["check-ref-format", "--allow-onelevel", reference]))
        .with_context(|| format!("invalid Git ref {reference:?}"))?;

    // Bind this fetch to its own ref. FETCH_HEAD and the configured remote's
    // tracking branches may be in use by another test or by the user.
    let pin = format!("refs/orbmux/verify/{}", Uuid::new_v4());
    let verified = fetch_commit(receiver, repository, reference, commit, &pin, peer_test)
        .with_context(|| format!("announced commit {commit} is unavailable from {reference}"))
        .and_then(|()| use_commit());
    run(git(receiver).args(["update-ref", "-d", &pin]))
        .with_context(|| format!("removing temporary Git ref {pin}"))?;
    verified
}

fn fetch_commit(
    receiver: &Path,
    repository: &str,
    reference: &str,
    commit: &str,
    pin: &str,
    peer_test: bool,
) -> Result<()> {
    let refspec = format!("+{reference}:{pin}");
    let fetch = |options: &[&str]| {
        let mut cmd = git(receiver);
        if peer_test {
            // A teammate can identify a repository, never an executable remote helper.
            cmd.env("GIT_ALLOW_PROTOCOL", "file:http:https:git:ssh");
        }
        run(cmd
            .args([
                "fetch",
                "--no-tags",
                "--no-prune",
                "--no-write-fetch-head",
                "--no-recurse-submodules",
                "--refmap=",
            ])
            .args(options)
            .args(["--", repository, &refspec]))
    };
    fetch(&[])?;
    let check_ancestry = || run(git(receiver).args(["merge-base", "--is-ancestor", commit, pin]));
    if let Err(err) = check_ancestry() {
        if run(git(receiver).args(["rev-parse", "--is-shallow-repository"]))? != b"true\n" {
            return Err(err);
        }
        fetch(&["--unshallow"])?;
        check_ancestry()?;
    }
    // An ancestry check peels tag objects and accepts abbreviated object IDs.
    // The announcement must name the commit object itself, in full.
    let resolved =
        run(git(receiver).args(["rev-parse", "--verify", &format!("{commit}^{{commit}}")]))?;
    ensure!(
        resolved
            .strip_suffix(b"\n")
            .is_some_and(|id| id.eq_ignore_ascii_case(commit.as_bytes())),
        "{commit} does not identify a commit directly"
    );
    Ok(())
}

fn is_object_id(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|b| b.is_ascii_hexdigit())
}

fn add_detached(directory: &Path, destination: &Path, base: &str) -> Result<PathBuf> {
    let path = std::path::absolute(directory.join(destination))?;
    run(git(directory)
        .args(["worktree", "add", "--detach", "--"])
        .arg(&path)
        .arg(base))?;
    Ok(path.canonicalize()?)
}

fn git(directory: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.current_dir(directory)
        .arg("--no-replace-objects")
        .env("LC_ALL", "C")
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null());
    // The supplied directory selects the repository, including when invoked from a Git hook.
    for name in [
        "GIT_DIR",
        "GIT_COMMON_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    ] {
        cmd.env_remove(name);
    }
    cmd
}

fn run(command: &mut Command) -> Result<Vec<u8>> {
    checked(command.output().context("running git")?)
}

fn checked(output: Output) -> Result<Vec<u8>> {
    ensure!(
        output.status.success(),
        "git exited with {}: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr).trim_end()
    );
    Ok(output.stdout)
}
