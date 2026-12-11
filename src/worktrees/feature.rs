//! Checkout selection on the execution orb and the revision exchanged between orbs.
use super::git::{self, Checkout};
use crate::catalog::{ParkDraft, Session};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

#[derive(Clone, Serialize, Deserialize)]
pub struct ThreadCheckout {
    pub root: PathBuf,
    pub private: bool,
}

pub enum Binding {
    Directory(PathBuf),
    Git(ThreadCheckout),
}

impl Binding {
    pub fn from_start(path: &Path) -> Result<Self> {
        let directory = path
            .canonicalize()
            .map_err(|e| anyhow::anyhow!("cannot open thread directory {}: {e}", path.display()))?;
        ensure!(directory.is_dir(), "thread directory must be a directory");
        Ok(match git::discover(&directory)? {
            Some(checkout) => Self::Git(ThreadCheckout {
                root: checkout.root,
                private: false,
            }),
            None => Self::Directory(directory),
        })
    }

    pub fn for_draft(workspace: &Path, draft: &ParkDraft, shared: Option<&Path>) -> Result<Self> {
        if let Some(private) = &draft.private_checkout {
            return Ok(Self::Git(ThreadCheckout {
                root: git::reuse(&workspace.join(private))?.root,
                private: true,
            }));
        }
        if let Some(root) = shared {
            return Ok(Self::Git(ThreadCheckout {
                root: saved_checkout(root, root)?.root,
                private: false,
            }));
        }
        match &draft.directory {
            Some(path) => Self::from_start(&workspace.join(path)),
            None => Self::from_start(workspace),
        }
    }

    /// Commit the choice alongside the new thread. Another pane can establish a
    /// default after discovery and before this catalog transaction.
    pub fn bind(
        self,
        host: &str,
        session: &mut Session,
        threads: &mut BTreeMap<String, ThreadCheckout>,
        key: &str,
    ) -> Result<PathBuf> {
        let checkout = match (self, session.checkouts.get(host)) {
            (Self::Git(tree), _) if tree.private => {
                ensure!(
                    !threads.values().any(|t| t.root == tree.root),
                    "checkout {} already belongs to another thread",
                    tree.root.display()
                );
                tree
            }
            (_, Some(root)) => ThreadCheckout {
                root: root.clone(),
                private: false,
            },
            (Self::Directory(path), None) => return Ok(path),
            (Self::Git(tree), None) => {
                ensure!(
                    !threads.values().any(|t| t.private && t.root == tree.root),
                    "checkout {} is private to another thread",
                    tree.root.display()
                );
                session.checkouts.insert(host.to_owned(), tree.root.clone());
                tree
            }
        };
        let directory = checkout.root.clone();
        threads.insert(key.to_owned(), checkout);
        Ok(directory)
    }
}

/// A removed linked worktree can now be a plain directory or part of a parent repo.
pub fn saved_checkout(directory: &Path, root: &Path) -> Result<Checkout> {
    let checkout = git::reuse(directory)
        .with_context(|| format!("saved checkout {} is unavailable", root.display()))?;
    ensure!(
        checkout.root == root,
        "saved checkout {} now resolves to {}",
        root.display(),
        checkout.root.display()
    );
    Ok(checkout)
}

#[derive(clap::Args, Serialize, Deserialize)]
pub struct PublishedRef {
    /// Fetch URL, repository path or a remote configured in the sender's checkout.
    pub repository: String,
    /// Published Git ref, e.g. refs/heads/review.
    #[serde(rename = "ref")]
    pub reference: String,
}

#[derive(clap::Args, Serialize, Deserialize)]
pub struct Revision {
    #[command(flatten)]
    #[serde(flatten)]
    pub source: PublishedRef,
    /// Full announced commit ID.
    pub commit: String,
}

impl PublishedRef {
    pub fn handoff(self, directory: &Path) -> Result<Revision> {
        let (repository, commit) =
            git::published_head(directory, &self.repository, &self.reference)?;
        Ok(Revision {
            source: Self { repository, ..self },
            commit,
        })
    }
}

impl Revision {
    pub fn checkout(&self, receiver: &Path, destination: &Path) -> Result<Checkout> {
        git::verify_revision(
            receiver,
            destination,
            &self.source.repository,
            &self.source.reference,
            &self.commit,
        )
    }
}

#[derive(clap::Subcommand, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum CheckoutCommand {
    /// Return the selected thread's HEAD as a verified repository, ref and commit.
    Handoff(PublishedRef),
    /// Fetch an announced revision into a separate worktree on this execution host.
    VerifyRevision {
        #[command(flatten)]
        #[serde(flatten)]
        revision: Revision,
        /// Destination for a separate detached worktree on the receiving host.
        destination: PathBuf,
    },
    /// Create a worktree on a new branch from the selected thread's repository.
    CreateWorktree {
        /// Destination on the execution host, relative to this thread's directory or absolute.
        destination: PathBuf,
        #[arg(long)]
        branch: String,
        #[arg(long)]
        base: String,
    },
}

impl CheckoutCommand {
    pub fn run(self, directory: &Path) -> Result<serde_json::Value> {
        Ok(match self {
            Self::Handoff(source) => serde_json::to_value(source.handoff(directory)?)?,
            Self::VerifyRevision {
                revision,
                destination,
            } => serde_json::to_value(revision.checkout(directory, &destination)?)?,
            Self::CreateWorktree {
                destination,
                branch,
                base,
            } => serde_json::to_value(git::create(directory, &destination, &branch, &base)?)?,
        })
    }
}
