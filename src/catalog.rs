use crate::{
    config::{Config, address_parts},
    model::{ProviderSettings, State, ThreadContext, ThreadSummary, check_text},
    worktrees::{
        feature::{Binding, ThreadCheckout},
        git,
    },
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
};
use uuid::Uuid;

// Older writers must not discard a draft's provider selection.
const VERSION: u32 = 9;

#[derive(Clone, Serialize, Deserialize)]
pub struct Catalog {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub managed_pairs: Vec<crate::a2a::pairs::ManagedPair>,
    /// Confirmed snapshots and progress live only on the session owner.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub deletions: BTreeMap<String, crate::sessions::delete::Journal>,
    /// Execution receipts also fence late placements for the retired identity.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub deleted_members: BTreeMap<String, Vec<String>>,
    /// Old tmux registrations awaiting a complete view of thread membership.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub pending_tmux_imports: BTreeSet<String>,
    version: u32,
    default_thread: String,
    #[serde(default)] // The version 1 catalog stored sessions only in thread contexts.
    sessions: BTreeMap<String, Session>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    placements: BTreeMap<Uuid, (ParkDraft, String)>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    thread_checkouts: BTreeMap<String, ThreadCheckout>,
    pub threads: BTreeMap<String, State>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Session {
    pub session_host: String,
    pub session_id: String,
    pub session_name: String,
    #[serde(default)]
    pub archived: bool,
    /// Execution hosts still to acknowledge a confirmed deletion.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deletion_pending: Option<Vec<String>>,
    /// Execution host to default worktree root, independent of either display name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub checkouts: BTreeMap<String, PathBuf>,
}

impl Session {
    fn from_context(context: &ThreadContext) -> Self {
        Self {
            session_host: context.session_host.clone(),
            session_id: context.session_id.clone(),
            session_name: context.session_name.clone(),
            archived: false,
            deletion_pending: None,
            checkouts: BTreeMap::new(),
        }
    }

    pub fn key(&self) -> String {
        format!("{}/{}", self.session_host, self.session_id)
    }
}

#[derive(clap::Args, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionName {
    /// Stable session address on its originating host.
    #[arg(value_name = "HOST/ID")]
    pub session: String,
    /// Display name of the session.
    pub name: String,
}

#[derive(Clone, clap::Args, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ParkDraft {
    /// The unsent prompt.
    pub text: String,
    /// Stable address of the originating feature session.
    #[arg(long, value_name = "HOST/ID")]
    pub session: String,
    /// Display name for a new session.
    #[arg(long)]
    pub session_name: Option<String>,
    /// Thread title.
    #[arg(long)]
    pub name: String,
    /// Starting directory on the execution orb (defaults to its configured workspace).
    #[arg(long)]
    pub directory: Option<PathBuf>,
    /// Give only this thread an existing Git checkout on the execution host.
    #[arg(long, value_name = "PATH")]
    pub private_checkout: Option<PathBuf>,
    #[command(flatten)]
    #[serde(default, skip_serializing_if = "ProviderSettings::is_default")]
    pub provider_settings: ProviderSettings,
}

fn default_context(config: &Config) -> Result<ThreadContext> {
    let (host, id) = address_parts(&config.thread)?;
    Ok(ThreadContext {
        session_host: host.into(),
        session_id: id.into(),
        session_name: id.into(),
        thread_name: id.into(),
        directory: config.workspace.clone(),
    })
}

impl Catalog {
    fn single(state: State) -> Self {
        let session = Session::from_context(&state.context);
        Self {
            version: VERSION,
            managed_pairs: vec![],
            deletions: BTreeMap::new(),
            deleted_members: BTreeMap::new(),
            pending_tmux_imports: BTreeSet::new(),
            default_thread: state.thread.clone(),
            sessions: BTreeMap::from([(session.key(), session)]),
            placements: BTreeMap::new(),
            thread_checkouts: BTreeMap::new(),
            threads: BTreeMap::from([(state.thread.clone(), state)]),
        }
    }

    pub fn new(config: &Config) -> Result<Self> {
        let context = default_context(config)?;
        let binding = Binding::from_start(&context.directory)?;
        let (host, _) = address_parts(&config.thread)?;
        let mut catalog = Self::single(State::new(
            config.thread.clone(),
            config.peer.as_ref().map(|p| p.thread.clone()),
            context,
        ));
        let session = catalog
            .sessions
            .get_mut(&config.thread)
            .expect("configured session");
        let directory =
            binding.bind(host, session, &mut catalog.thread_checkouts, &config.thread)?;
        catalog.thread_mut(&config.thread)?.context.directory = directory;
        Ok(catalog)
    }

    pub fn load(bytes: &[u8], config: &Config) -> Result<(Self, bool)> {
        let mut saved: Value = serde_json::from_slice(bytes)?;
        let legacy = saved.get("version").is_none();
        let mut catalog = if legacy {
            let object = saved.as_object_mut().context("expected a saved thread")?;
            if !object.contains_key("context") {
                object.insert(
                    "context".into(),
                    serde_json::to_value(default_context(config)?)?,
                );
            }
            let mut thread: State = serde_json::from_value(saved)?;
            // Older writers may have serialized the default empty turns array.
            // Preserve any structured history and submission IDs already on disk.
            if thread.turns.is_empty() && thread.result_id.is_none() {
                thread.import_turn_history();
            }
            Self::single(thread)
        } else {
            let version = saved["version"].as_u64();
            ensure!(
                version.is_some_and(|n| (1..=u64::from(VERSION)).contains(&n)),
                "unsupported catalog version"
            );
            let registrations: BTreeSet<String> = saved
                .get("native_sessions")
                .and_then(Value::as_object)
                .into_iter()
                .flat_map(|records| records.keys().cloned())
                .collect();
            let mut catalog: Self = serde_json::from_value(saved)?;
            if catalog.version < 7 {
                catalog.pending_tmux_imports = registrations;
            }
            catalog
        };
        ensure!(
            catalog.default_thread == config.thread,
            "saved state belongs to a different default thread"
        );
        if let Some(configured) = catalog.threads.get(&catalog.default_thread) {
            ensure!(
                configured.peer.as_deref() == config.peer.as_ref().map(|p| p.thread.as_str()),
                "saved state belongs to a different pairing; use its original config or a new directory"
            );
        } else {
            ensure!(
                catalog
                    .deleted_members
                    .values()
                    .any(|ids| ids.contains(&config.thread)),
                "missing configured thread without a deletion receipt"
            );
        }
        let (host, _) = address_parts(&config.thread)?;
        let upgrade_sessions = catalog.version == 1;
        let upgrade_checkouts = legacy || catalog.version < 3;
        let mut changed = legacy || catalog.version < VERSION;
        for (key, thread) in &mut catalog.threads {
            ensure!(
                *key == thread.thread && address_parts(key)?.0 == host,
                "invalid execution thread key {key}"
            );
            let session = Session::from_context(&thread.context);
            let session_key = session.key();
            if upgrade_sessions {
                catalog
                    .sessions
                    .entry(session_key.clone())
                    .or_insert_with(|| session.clone());
            }
            ensure!(
                catalog
                    .sessions
                    .get(&session_key)
                    .is_some_and(|s| s.session_name == session.session_name),
                "missing or inconsistent session {session_key} for thread {key}"
            );
            if legacy || catalog.version < 6 {
                thread.migrate_test_attempts();
            }
            changed |= thread.journal_teammate_activity();
            if thread.recover_stream()? {
                thread.journal_teammate_activity();
                changed = true;
            }
            changed |= thread.prune_teammate_status();
        }
        for (key, session) in &catalog.sessions {
            let (host, id) = address_parts(key)?;
            ensure!(
                session.session_host == host && session.session_id == id,
                "invalid session key {key}"
            );
            check_text(&session.session_name)?;
        }
        if upgrade_checkouts {
            catalog.import_checkouts(host);
        }
        if config.children.is_empty() && !catalog.pending_tmux_imports.is_empty() {
            catalog.archive_empty_tmux_imports(host, std::iter::empty());
            changed = true;
        }
        catalog.version = VERSION;
        Ok((catalog, changed))
    }

    fn import_checkouts(&mut self, host: &str) {
        // Preserve every saved launch directory for resume. When old members used
        // different checkouts, prefer the configured thread as its session's default.
        let default = &self.default_thread;
        let others = self.threads.values().filter(|t| &t.thread != default);
        let mut roots = BTreeMap::new();
        for thread in std::iter::once(&self.threads[default]).chain(others) {
            let directory = &thread.context.directory;
            let root = roots.entry(directory).or_insert_with(|| {
                git::discover(directory)
                    .ok()
                    .flatten()
                    .map(|tree| tree.root)
            });
            let Some(root) = root else { continue };
            let key = format!(
                "{}/{}",
                thread.context.session_host, thread.context.session_id
            );
            let session = self.sessions.get_mut(&key).expect("validated session");
            session
                .checkouts
                .entry(host.into())
                .or_insert_with(|| root.clone());
            self.thread_checkouts.insert(
                thread.thread.clone(),
                ThreadCheckout {
                    root: root.clone(),
                    private: false,
                },
            );
        }
    }

    pub fn create_session(&mut self, request: SessionName) -> Result<Session> {
        self.allow_placement(&request.session)?;
        let (host, id) = address_parts(&request.session)?;
        check_text(&request.name)?;
        ensure!(
            !self.sessions.contains_key(&request.session),
            "session {} already exists",
            request.session
        );
        let session = Session {
            session_host: host.into(),
            session_id: id.into(),
            session_name: request.name,
            archived: false,
            deletion_pending: None,
            checkouts: BTreeMap::new(),
        };
        self.sessions.insert(request.session, session.clone());
        Ok(session)
    }

    pub fn sessions(&self) -> impl Iterator<Item = &Session> {
        self.sessions.values()
    }

    pub fn archive_empty_tmux_imports<'a>(
        &mut self,
        owner: &str,
        remote: impl Iterator<Item = &'a ThreadSummary>,
    ) {
        let mut unused = std::mem::take(&mut self.pending_tmux_imports);
        for context in self.threads.values().map(|t| &t.context) {
            unused.remove(&format!("{}/{}", context.session_host, context.session_id));
        }
        for member in remote {
            unused.remove(&format!("{}/{}", member.session_host, member.session_id));
        }
        for key in unused {
            if let Some(s) = self.sessions.get_mut(&key)
                && s.session_host == owner
                && s.checkouts.is_empty()
                && s.deletion_pending.is_none()
            {
                s.archived = true;
            }
        }
    }

    pub fn allow_placement(&self, session: &str) -> Result<()> {
        ensure!(
            !self.deletions.contains_key(session) && !self.deleted_members.contains_key(session),
            "session {session} is being deleted or has been deleted"
        );
        Ok(())
    }

    pub fn remove_session(&mut self, session: &str) {
        self.pending_tmux_imports.remove(session);
        self.sessions.remove(session);
    }

    pub fn mark_deleting(&mut self, session: &str, pending: Vec<String>) -> Result<()> {
        let record = self
            .sessions
            .get_mut(session)
            .context("session disappeared")?;
        record.deletion_pending = Some(pending);
        Ok(())
    }

    pub fn remove_members(&mut self, session: &str, ids: &[String], owner: bool) -> Result<()> {
        let (host, id) = address_parts(session)?;
        let members = self
            .threads
            .values()
            .filter(|t| t.context.session_host == host && t.context.session_id == id)
            .map(|t| &t.thread);
        ensure!(
            members.eq(ids),
            "membership changed for {session}; review a fresh snapshot"
        );
        for key in ids {
            self.threads.remove(key);
            self.thread_checkouts.remove(key);
        }
        self.placements
            .retain(|_, (draft, _)| draft.session != session);
        self.deleted_members.insert(session.into(), ids.to_vec());
        if !owner {
            self.remove_session(session);
        }
        Ok(())
    }

    pub fn session(&self, key: &str) -> Result<&Session> {
        self.sessions
            .get(key)
            .with_context(|| format!("unknown session {key}"))
    }

    pub fn set_archived(&mut self, key: &str, archived: bool) -> Result<Session> {
        let session = self
            .sessions
            .get_mut(key)
            .with_context(|| format!("unknown session {key}"))?;
        session.archived = archived;
        self.pending_tmux_imports.remove(key);
        Ok(session.clone())
    }

    pub fn thread(&self, key: &str) -> Result<&State> {
        self.threads
            .get(key)
            .with_context(|| format!("unknown thread {key}"))
    }

    pub fn thread_mut(&mut self, key: &str) -> Result<&mut State> {
        self.threads
            .get_mut(key)
            .with_context(|| format!("unknown thread {key}"))
    }

    pub fn checkout_root(&self, key: &str) -> Option<&PathBuf> {
        self.thread_checkouts.get(key).map(|t| &t.root)
    }

    pub fn park(
        &mut self,
        config: &Config,
        draft: ParkDraft,
        candidate: Binding,
        empty_thread_id: Option<Uuid>,
    ) -> Result<ThreadSummary> {
        self.allow_placement(&draft.session)?;
        check_text(&draft.name)?;
        let (execution_host, _) = address_parts(&config.thread)?;
        let key = format!(
            "{execution_host}/{}",
            empty_thread_id.unwrap_or_else(Uuid::new_v4)
        );
        if empty_thread_id.is_some() {
            ensure!(
                !self
                    .deleted_members
                    .values()
                    .any(|ids| ids.binary_search(&key).is_ok()),
                "thread {key} was deleted"
            );
            ensure!(
                draft.text.is_empty(),
                "a new composer starts without a prompt"
            );
            if let Some(existing) = self.threads.get(&key) {
                let context = &existing.context;
                ensure!(
                    format!("{}/{}", context.session_host, context.session_id) == draft.session,
                    "thread already belongs to another session"
                );
                return Ok(existing.summary());
            }
        } else {
            check_text(&draft.text)?;
        }
        let provider_settings = config.thread_provider(draft.provider_settings)?;
        if !self.sessions.contains_key(&draft.session) {
            let (_, id) = address_parts(&draft.session)?;
            let name = draft.session_name.unwrap_or_else(|| id.into());
            self.create_session(SessionName {
                session: draft.session.clone(),
                name,
            })?;
        }
        let session = self
            .sessions
            .get_mut(&draft.session)
            .expect("present session");
        let directory =
            candidate.bind(execution_host, session, &mut self.thread_checkouts, &key)?;
        let context = ThreadContext {
            session_host: session.session_host.clone(),
            session_id: session.session_id.clone(),
            session_name: session.session_name.clone(),
            thread_name: draft.name,
            directory,
        };
        let mut thread = State::new(key.clone(), None, context);
        thread.draft = empty_thread_id.is_none().then_some(draft.text);
        thread.provider_settings = provider_settings;
        let summary = thread.summary();
        self.threads.insert(key, thread);
        Ok(summary)
    }

    /// A lost placement reply may be replayed after a rename, send, or restart.
    pub fn placed(&self, id: Option<Uuid>, draft: &ParkDraft) -> Result<Option<ThreadSummary>> {
        let Some((saved, key)) = id.and_then(|id| self.placements.get(&id)) else {
            return Ok(None);
        };
        ensure!(
            saved.session == draft.session
                && saved.name == draft.name
                && saved.text == draft.text
                && saved.provider_settings == draft.provider_settings
                && saved.directory == draft.directory
                && saved.private_checkout == draft.private_checkout,
            "placement request ID already used for another draft"
        );
        Ok(Some(self.thread(key)?.summary()))
    }

    pub fn park_request(
        &mut self,
        config: &Config,
        draft: ParkDraft,
        candidate: Binding,
        placement: &crate::hosts::Placement,
    ) -> Result<ThreadSummary> {
        let id = placement.request_id.or(placement.empty_thread_id);
        if let Some(row) = self.placed(id, &draft)? {
            return Ok(row);
        }
        let receipt = id.map(|id| (id, draft.clone()));
        let row = self.park(config, draft, candidate, placement.empty_thread_id)?;
        if let Some((id, draft)) = receipt {
            self.placements.insert(
                id,
                (draft, format!("{}/{}", row.execution_host, row.thread_id)),
            );
        }
        Ok(row)
    }

    pub fn rename_session(&mut self, session: &str, name: &str) -> Result<()> {
        check_text(name)?;
        let record = self
            .sessions
            .get_mut(session)
            .with_context(|| format!("unknown session {session}"))?;
        record.session_name = name.into();
        self.pending_tmux_imports.remove(session);
        let members = self.threads.values_mut().filter(|t| {
            t.context.session_host == record.session_host
                && t.context.session_id == record.session_id
        });
        for thread in members {
            thread.context.session_name = name.into();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn config() -> Config {
        serde_json::from_value(json!({
            "thread": "devbox/default",
            "listen": "127.0.0.1:3000",
            "control_token": "local-placeholder-token",
            "workspace": ".",
            "worker": ["true"]
        }))
        .unwrap()
    }

    fn version_one(config: &Config) -> Value {
        let state = State::new(
            config.thread.clone(),
            None,
            default_context(config).unwrap(),
        );
        let mut second = state.clone();
        second.thread = "devbox/second".into();
        second.context.thread_name = "Another tab".into();
        second.draft = Some("Unsent draft".into());
        let mut third = second.clone();
        third.thread = "devbox/third".into();
        third.context.session_host = "buildbox".into();
        json!({
            "version": 1,
            "default_thread": config.thread,
            "threads": {"devbox/default": state, "devbox/second": second, "devbox/third": third}
        })
    }

    #[test]
    fn version_one_members_become_distinct_durable_sessions() {
        let config = config();
        let old = version_one(&config);
        let (catalog, migrated) =
            Catalog::load(&serde_json::to_vec(&old).unwrap(), &config).unwrap();
        assert!(migrated);
        let saved = serde_json::to_value(&catalog).unwrap();
        assert_eq!(saved["threads"], old["threads"]);
        assert_eq!(saved["sessions"].as_object().unwrap().len(), 2);
        let (_, needs_rewrite) =
            Catalog::load(&serde_json::to_vec(&catalog).unwrap(), &config).unwrap();
        assert!(!needs_rewrite);
    }

    #[test]
    fn ambiguous_session_names_in_version_one_are_rejected() {
        let config = config();
        let mut old = version_one(&config);
        old["threads"]["devbox/second"]["context"]["session_name"] = json!("different label");
        assert!(Catalog::load(&serde_json::to_vec(&old).unwrap(), &config).is_err());
    }

    #[test]
    fn a_single_thread_with_empty_turn_records_recovers_its_saved_active_input() {
        let config = config();
        let legacy = json!({
            "thread": "devbox/default", "turns": [], "paused": true,
            "active": {"id": "claimed-turn", "input": {"source": "user", "text": "Resume me", "hops": 0}},
            "waiting_for_peer": false, "inbox": [], "outbox": [], "seen": [],
            "history": [{"at": 3, "kind": "user_turn", "text": "Resume me"}]
        });
        let (catalog, _) = Catalog::load(&serde_json::to_vec(&legacy).unwrap(), &config).unwrap();
        let thread = catalog.thread(&config.thread).unwrap();
        assert!(thread.active.is_none());
        assert_eq!(thread.turns.len(), 1);
        assert_eq!(thread.turns[0].id, "claimed-turn");
        assert_eq!(thread.turns[0].input.as_ref().unwrap().text, "Resume me");
        assert_eq!(thread.summary().status.label(), "Interrupted");
    }

    #[test]
    fn reopen_closes_an_open_provider_record_without_a_worker_claim() -> Result<()> {
        use crate::model::Control;
        let config = config();
        for submitted in [false, true] {
            let mut catalog = Catalog::new(&config)?;
            let thread = catalog.thread_mut(&config.thread)?;
            let id = "provider-turn";
            for event in [
                json!({"event":"started", "provider":"Codex","provider_thread_id":"resume-me"}),
                json!({"event":"text_delta", "text":"Partial reply"}),
                json!({"event":"request", "id":7, "kind":"approval","text":"Proceed?"}),
            ] {
                thread.apply(id, serde_json::from_value(event)?)?;
            }
            let result = if submitted {
                thread.apply(
                    id,
                    serde_json::from_value(json!({
                        "event":"submitted","key":"first","text":"Submitted before exit"
                    }))?,
                )?
            } else {
                // A later goal supersedes the record before the orb restarts.
                thread.control(Control::Autopilot {
                    goal: "Follow up".into(),
                    directive: String::new(),
                    every_seconds: 1,
                    turns: 3,
                })?;
                None
            };
            assert!(thread.active.is_none() && thread.summary().pending_request.is_some());
            let (recovered, changed) = Catalog::load(&serde_json::to_vec(&catalog)?, &config)?;
            assert!(changed);
            let thread = recovered.thread(&config.thread)?;
            assert!(thread.summary().pending_request.is_none() && !thread.ready(u64::MAX));
            assert_eq!(thread.provider_thread_id.as_deref(), Some("resume-me"));
            assert_eq!(thread.turns[0].reply, "Partial reply");
            assert_eq!(thread.result_id, result);
            assert_eq!(
                thread.summary().status.label(),
                if submitted {
                    "Ready for review"
                } else {
                    "Interrupted"
                }
            );
            assert_eq!(
                thread
                    .history
                    .iter()
                    .filter(|e| e.kind == "interrupted")
                    .count(),
                1
            );
            let saved = serde_json::to_vec(&recovered)?;
            let (again, changed) = Catalog::load(&saved, &config)?;
            assert!(!changed);
            assert_eq!(serde_json::to_vec(&again)?, saved);
        }
        Ok(())
    }

    #[test]
    fn empty_sessions_survive_rename_and_reopen_before_the_first_draft() {
        let config = config();
        let mut catalog = Catalog::new(&config).unwrap();
        let key = "buildbox/s1";
        catalog
            .create_session(SessionName {
                session: key.into(),
                name: "OAuth".into(),
            })
            .unwrap();
        catalog.rename_session(key, "Callback").unwrap();
        let (mut reopened, changed) =
            Catalog::load(&serde_json::to_vec(&catalog).unwrap(), &config).unwrap();
        assert!(!changed);
        assert_eq!(reopened.session(key).unwrap().session_name, "Callback");
        assert!(
            reopened
                .create_session(SessionName {
                    session: key.into(),
                    name: "Collision".into()
                })
                .is_err()
        );
        let member = reopened
            .park(
                &config,
                ParkDraft {
                    text: "Review".into(),
                    session: key.into(),
                    session_name: Some("Old name".into()),
                    name: "Tests".into(),
                    directory: None,
                    private_checkout: None,
                    provider_settings: Default::default(),
                },
                Binding::from_start(&config.workspace).unwrap(),
                None,
            )
            .unwrap();
        assert_eq!(member.session_host, "buildbox");
        assert_eq!(member.session_id, "s1");
        assert_eq!(member.session_name, "Callback");
        assert_eq!(reopened.sessions().count(), 2);
    }
}
