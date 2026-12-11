//! Feature owners relay test messages over the authenticated host tree. Both
//! execution orbs check the stable session again when reading or writing a mailbox.
use super::client::send_rpc;
use crate::{
    catalog::Catalog,
    config::address_parts,
    hosts::HostPanel,
    model::{
        DirectedMessage, Message, Outcome, PeerMessage, Report,
        teammate_test::{
            Artifact, GitRevision, TestAction, TestAttempt, TestMessage, TestRevision,
        },
    },
    provider::Request,
    runtime::Runtime,
    server::{HttpError, http_error},
    worktrees::{feature::saved_checkout, git},
};
use anyhow::{Context, Result, ensure};
use axum::{
    Json,
    extract::{Query, State},
    http::Method,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use reqwest::RequestBuilder;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap},
    fs,
    os::unix::fs::DirBuilderExt,
    path::{Component, Path, PathBuf},
    sync::Arc,
};
use tokio::task::JoinHandle;
use uuid::Uuid;

pub const MAILBOX: &str = "/teammates/tests/outbox";
pub const RPC: &str = "/teammates/tests/a2a";
pub const MEDIA_TYPE: &str = "application/vnd.orbmux.teammate-test+json";

pub fn check_target(catalog: &Catalog, from: &str, message: &DirectedMessage) -> Result<()> {
    if let DirectedMessage::Test { to, .. } = message {
        let session = catalog.thread(from)?.feature_key();
        catalog.allow_placement(&session)?;
        if address_parts(to)?.0 == address_parts(from)?.0 {
            ensure!(
                catalog.thread(to).is_ok_and(|t| t.feature_key() == session),
                "test recipient is outside this feature"
            );
        }
    }
    Ok(())
}

#[derive(Deserialize)]
pub struct Target {
    thread: String,
    session: String,
}

#[derive(Serialize, Deserialize)]
pub struct Mailbox {
    to: String,
    receipt: Option<String>,
    #[serde(default)]
    include_predecessor: bool,
}

#[derive(Serialize, Deserialize)]
pub struct MailDelivery {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    legacy_predecessor: Option<Uuid>,
    #[serde(flatten)]
    message: Message,
}

fn pending(host: &Runtime, source: &Target, mailbox: &Mailbox) -> Result<Option<MailDelivery>> {
    let mut threads = host.lock();
    let store = &mut threads.store;
    store.data.allow_placement(&source.session)?;
    let sender = store.data.thread(&source.thread)?;
    ensure!(
        sender.feature_key() == source.session,
        "sender is outside this feature"
    );
    let addressed = |msg: &Message| {
        msg.to == mailbox.to
            && msg.from == source.thread
            && msg
                .test
                .as_ref()
                .is_some_and(|t| t.session == source.session)
    };
    if let Some(id) = &mailbox.receipt {
        if let Some(i) = sender
            .outbox
            .iter()
            .position(|m| m.id == *id && addressed(m))
        {
            store.edit_thread(&source.thread, |s| {
                s.outbox.remove(i);
                s.event("peer_delivered", format!("{} [{id}]", mailbox.to));
                Ok(())
            })?;
        }
        return Ok(None);
    }
    Ok(sender.outbox.iter().find(|m| addressed(m)).map(|msg| {
        let legacy_predecessor = msg
            .test
            .as_ref()
            .filter(|t| {
                mailbox.include_predecessor && matches!(t.message.action, TestAction::Request(_))
            })
            .and_then(|t| sender.test_attempts.get(&t.message.attempt_id))
            .and_then(|a| a.legacy_predecessor);
        MailDelivery {
            message: msg.clone(),
            legacy_predecessor,
        }
    }))
}

pub async fn mailbox(
    State(host): State<Arc<Runtime>>,
    Query(source): Query<Target>,
    Json(mailbox): Json<Mailbox>,
) -> Result<Json<Option<MailDelivery>>, HttpError> {
    pending(&host, &source, &mailbox)
        .map(Json)
        .map_err(http_error)
}

async fn post(host: &Runtime, key: &str, session: &str, path: &str) -> Result<RequestBuilder> {
    let (execution, _) = address_parts(key)?;
    let request = if execution == host.config.host() {
        host.hosts
            .client
            .post(format!("http://{}{path}", host.config.listen))
            .bearer_auth(&host.config.control_token)
    } else {
        let (child, _) = host
            .route(execution, None)
            .await
            .map_err(|(_, e)| anyhow::anyhow!(e))?;
        host.hosts.request(&host.config, child, Method::POST, path)
    };
    Ok(request.query(&[("thread", key), ("session", session)]))
}

async fn exchange(
    host: &Runtime,
    source: &Target,
    to: &str,
    receipt: Option<String>,
) -> Result<Option<MailDelivery>> {
    let mailbox = Mailbox {
        to: to.into(),
        receipt,
        include_predecessor: true,
    };
    if address_parts(&source.thread)?.0 == host.config.host() {
        return pending(host, source, &mailbox);
    }
    crate::api::json(
        post(host, &source.thread, &source.session, MAILBOX)
            .await?
            .json(&mailbox),
    )
    .await
}

async fn relay(host: Arc<Runtime>, source: Target, to: String) -> Result<()> {
    let Some(delivery) = exchange(&host, &source, &to, None).await? else {
        return Ok(());
    };
    let msg = delivery.message;
    ensure!(
        msg.from == source.thread
            && msg.to == to
            && msg
                .test
                .as_ref()
                .is_some_and(|t| t.session == source.session),
        "sending orb returned a different test delivery"
    );
    {
        let threads = host.lock();
        threads.store.data.session(&source.session)?;
        threads.store.data.allow_placement(&source.session)?;
    }
    let mut request = post(&host, &to, &source.session, RPC).await?;
    if let Some(id) = delivery.legacy_predecessor {
        request = request.query(&[("legacy_predecessor", id)]);
    }
    send_rpc(request, &msg).await?;
    exchange(&host, &source, &to, Some(msg.id)).await?;
    Ok(())
}

#[derive(Default)]
pub struct Relays {
    active: HashMap<(String, String), JoinHandle<Result<()>>>,
}

impl Relays {
    pub fn refresh(&mut self, host: &Arc<Runtime>, panels: &[HostPanel]) {
        self.active.retain(|_, task| !task.is_finished());
        if panels
            .iter()
            .all(|p| p.task_refs.values().all(|r| r.test_recipients.is_empty()))
        {
            return;
        }
        let members: HashMap<_, _> = panels
            .iter()
            .filter(|panel| panel.info.online)
            .flat_map(|panel| {
                panel
                    .threads
                    .iter()
                    .filter(|row| row.session_host == host.config.host())
                    .map(|row| {
                        (
                            format!("{}/{}", row.execution_host, row.thread_id),
                            format!("{}/{}", row.session_host, row.session_id),
                        )
                    })
            })
            .collect();
        for panel in panels.iter().filter(|p| p.info.online) {
            for (from, refs) in &panel.task_refs {
                let Some(session) = members.get(from) else {
                    continue;
                };
                for to in &refs.test_recipients {
                    if members.get(to) == Some(session) {
                        self.active
                            .entry((from.clone(), to.clone()))
                            .or_insert_with(|| {
                                let source = Target {
                                    thread: from.clone(),
                                    session: session.clone(),
                                };
                                tokio::spawn(relay(host.clone(), source, to.clone()))
                            });
                    }
                }
            }
        }
    }
}

/// Only paths on this execution host reach the provider. The report carries
/// the tested identity back to the requester.
#[derive(Serialize)]
pub struct TestRun {
    pub requester: String,
    pub request_id: Uuid,
    pub attempt_id: Uuid,
    pub tested: String,
    pub check: String,
    pub setup: String,
    pub expected: String,
    pub artifacts: BTreeMap<String, PathBuf>,
}

pub(crate) struct Scratch(PathBuf);

impl Scratch {
    fn new(state_dir: &Path, turn: &str) -> Result<Self> {
        let parent = state_dir.join("teammate-test-runs");
        fs::DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(&parent)?;
        ensure!(
            fs::symlink_metadata(&parent)?.is_dir(),
            "test storage must be a directory on this orb"
        );
        let root = parent.join(Uuid::parse_str(turn)?.to_string());
        fs::DirBuilder::new().mode(0o700).create(&root)?;
        Ok(Self(root))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_dir_all(&self.0) {
            eprintln!("removing test directory {}: {error}", self.0.display());
        }
    }
}

/// A hard orb stop can leave a prepared checkout behind. Run under the
/// execution orb's exclusive store lock, before starting any new turns.
pub fn recover_files(state_dir: &Path, catalog: &Catalog) -> Result<()> {
    let parent = state_dir.join("teammate-test-runs");
    if !fs::symlink_metadata(&parent).is_ok_and(|m| m.is_dir()) {
        return Ok(());
    }
    let entries = match fs::read_dir(parent) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        other => other?,
    };
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        let Some(id) = name.to_str() else {
            continue;
        };
        let owned = entry.file_type()?.is_dir()
            && Uuid::parse_str(id).is_ok()
            && catalog.threads.values().any(|s| {
                s.turns.iter().any(|turn| {
                    turn.id == id
                        && turn
                            .input
                            .as_ref()
                            .and_then(|i| s.input_test(i))
                            .is_some_and(|t| t.message.action.starts_test())
                })
            });
        if owned {
            fs::remove_dir_all(entry.path())?;
        }
    }
    Ok(())
}

struct Prepared {
    files: Scratch,
    directory: PathBuf,
    run: TestRun,
}

fn checkout(scratch: &Scratch, revision: &GitRevision) -> Result<PathBuf> {
    Ok(git::checkout_test_revision(
        &scratch.0,
        &revision.repository,
        &revision.reference,
        &revision.commit,
    )?
    .root)
}

fn fixture(root: &Path, relative: &Path) -> Result<PathBuf> {
    ensure!(
        relative
            .components()
            .all(|c| matches!(c, Component::Normal(p) if p != ".git") || c == Component::CurDir),
        "fixture must be a relative checkout path"
    );
    let path = root.join(relative).canonicalize()?;
    ensure!(
        path.strip_prefix(root)?
            .components()
            .all(|c| c != Component::Normal(".git".as_ref()))
            && path.is_file(),
        "fixture must be a regular file inside the checkout"
    );
    fs::File::open(&path)?;
    Ok(path)
}

fn prepare(
    scratch: Scratch,
    directory: &Path,
    shared: bool,
    message: &TestMessage,
    attempt: &TestAttempt,
) -> Result<Prepared> {
    let spec = &attempt.spec;
    ensure!(
        !spec.check.trim().is_empty(),
        "supply the test suite or command"
    );
    ensure!(
        !spec.expected.trim().is_empty(),
        "supply the expected behavior"
    );
    let revision = spec
        .revision
        .as_ref()
        .or(shared.then_some(&TestRevision::Shared))
        .context("supply a fetchable repository, ref and exact commit, or a versioned build")?;
    let (directory, tested) = match revision {
        TestRevision::Git(revision) => (checkout(&scratch, revision)?, revision.commit.clone()),
        TestRevision::Shared => {
            ensure!(
                shared,
                "supply a published revision: the threads do not share a worktree"
            );
            let tree = saved_checkout(directory, directory)?;
            let tested = git::shared_revision(&tree.root)?;
            (tree.root, tested)
        }
        TestRevision::Build { version, artifact } => {
            ensure!(
                !version.trim().is_empty() && spec.artifacts.contains_key(artifact),
                "supply build {version} and its artifact {artifact}"
            );
            (directory.to_owned(), version.clone())
        }
    };
    let mut artifacts = BTreeMap::new();
    for (name, source) in &spec.artifacts {
        crate::model::check_text(name)?;
        let resolve = || -> Result<PathBuf> {
            match source {
                Artifact::File {
                    path,
                    revision: Some(source),
                } => fixture(&checkout(&scratch, source)?, path),
                Artifact::File {
                    path,
                    revision: None,
                } => {
                    ensure!(
                        !matches!(revision, TestRevision::Build { .. }),
                        "supply a pinned artifact reference or attachment"
                    );
                    fixture(&directory, path)
                }
                Artifact::Attachment { base64 } => {
                    // The sender's artifact label is never used as a host filesystem path.
                    let path = scratch.0.join(Uuid::new_v4().to_string());
                    fs::write(
                        &path,
                        STANDARD
                            .decode(base64)
                            .context("invalid base64 attachment")?,
                    )?;
                    Ok(path)
                }
            }
        };
        artifacts.insert(
            name.clone(),
            resolve().with_context(|| format!("supply accessible fixture {name}"))?,
        );
    }
    Ok(Prepared {
        files: scratch,
        directory,
        run: TestRun {
            requester: attempt.requester.clone(),
            request_id: message.request_id,
            attempt_id: message.attempt_id,
            tested,
            check: spec.check.clone(),
            setup: spec.setup.clone(),
            expected: spec.expected.clone(),
            artifacts,
        },
    })
}

pub(crate) enum PreparedTurn {
    Run(Option<Scratch>),
    Clarify(Report),
}

impl Runtime {
    pub(crate) async fn prepare_test_turn(&self, request: &mut Request) -> Result<PreparedTurn> {
        let Some(message) = request
            .teammate_test
            .clone()
            .filter(|m| m.action.starts_test())
        else {
            return Ok(PreparedTurn::Run(None));
        };
        let (attempt, shared) = {
            let threads = self.lock();
            let catalog = &threads.store.data;
            let tester = catalog.thread(&request.thread)?;
            let attempt = tester
                .test_attempts
                .get(&message.attempt_id)
                .context("missing test attempt")?;
            ensure!(
                attempt.tester == tester.thread && attempt.session == tester.feature_key(),
                "test has left the feature"
            );
            let shared = catalog.checkout_root(&tester.thread).is_some_and(|root| {
                catalog
                    .thread(&attempt.requester)
                    .is_ok_and(|s| s.feature_key() == attempt.session)
                    && catalog.checkout_root(&attempt.requester) == Some(root)
                    && catalog
                        .session(&attempt.session)
                        .ok()
                        .and_then(|s| s.checkouts.get(self.config.host()))
                        == Some(root)
            });
            (attempt.clone(), shared)
        };
        let build = matches!(attempt.spec.revision, Some(TestRevision::Build { .. }));
        let requester = attempt.requester.clone();
        let scratch = Scratch::new(&self.config.directory, &request.turn_id)?;
        let directory = request.directory.clone();
        let attempt_id = message.attempt_id;
        let request_id = message.request_id;
        let prepared = tokio::task::spawn_blocking(move || {
            prepare(scratch, &directory, shared, &message, &attempt)
        })
        .await?;
        let prepared = match prepared {
            Ok(prepared) => prepared,
            Err(error) => {
                let missing: String = format!("{error:#}").chars().take(2000).collect();
                let reply = DirectedMessage::Test {
                    to: requester,
                    test: TestMessage {
                        request_id,
                        attempt_id,
                        action: TestAction::NeedsInput {
                            missing: missing.clone(),
                        },
                    },
                };
                return Ok(PreparedTurn::Clarify(Report {
                    text: missing,
                    outcome: Outcome::WaitForPeer,
                    peer_message: Some(PeerMessage::Directed(reply)),
                }));
            }
        };
        self.lock().store.edit_thread(&request.thread, |s| {
            ensure!(
                s.active.as_ref().is_some_and(|t| t.id == request.turn_id),
                "test turn is no longer active"
            );
            s.test_attempts
                .get_mut(&attempt_id)
                .context("missing test attempt")?
                .tested = Some(prepared.run.tested.clone());
            Ok(())
        })?;
        if !build {
            request.checkout_root = Some(prepared.directory.clone());
        }
        request.directory = prepared.directory;
        request.test_run = Some(prepared.run);
        Ok(PreparedTurn::Run(Some(prepared.files)))
    }
}
