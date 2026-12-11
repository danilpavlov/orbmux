//! The execution orb owns each provider from the durable claim through cleanup.
use crate::{
    config::Config,
    model::{Control, ProviderEvent, Report, State, TeammateReport, now},
    provider::{OperatorReply, Provider, Request},
    store::Store,
};
use anyhow::{Context, Result, ensure};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};
use tokio::{
    sync::{broadcast, mpsc, watch},
    task::JoinSet,
    time::{MissedTickBehavior, interval, sleep},
};
use uuid::Uuid;

pub struct Runtime {
    pub config: Config,
    pub hosts: crate::hosts::HostTree,
    pub(crate) placement_joins: crate::a2a::status::PlacementJoins,
    pub(crate) command_cache: crate::provider::commands::CommandCache,
    threads: Mutex<Threads>,
    pub deletion_prompts: tokio::sync::Mutex<crate::sessions::delete::Prompts>,
}

// A single lock makes a claim and its control channels visible together.
// No client owns a channel whose loss would terminate the provider.
pub struct Threads {
    pub store: Store,
    active: HashMap<String, ActiveTurn>,
}

struct ActiveTurn {
    id: String,
    stop: watch::Sender<bool>,
    replies: Option<mpsc::Sender<OperatorReply>>,
    status: broadcast::Sender<TeammateReport>,
}

struct Launch {
    request: Request,
    stopped: watch::Receiver<bool>,
    replies: mpsc::Receiver<OperatorReply>,
    status: broadcast::Receiver<TeammateReport>,
}

/// A slow provider can recover the latest context without blocking the store or
/// accumulating an unbounded queue while a command worker ignores its status pipe.
pub struct TeammateUpdates<'a> {
    runtime: &'a Runtime,
    thread: &'a str,
    updates: broadcast::Receiver<TeammateReport>,
    seen: HashMap<String, TeammateReport>,
    catch_up: std::vec::IntoIter<TeammateReport>,
}

impl TeammateUpdates<'_> {
    pub async fn recv(&mut self) -> Option<TeammateReport> {
        loop {
            let report = if let Some(report) = self.catch_up.next() {
                report
            } else {
                match self.updates.recv().await {
                    Ok(report) => report,
                    Err(broadcast::error::RecvError::Closed) => return None,
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        let threads = self.runtime.lock();
                        let current = &threads.store.data.threads.get(self.thread)?.teammate_status;
                        self.updates = self.updates.resubscribe();
                        self.catch_up = current
                            .values()
                            .filter(|report| self.seen.get(&report.sender) != Some(report))
                            .cloned()
                            .collect::<Vec<_>>()
                            .into_iter();
                        self.seen.retain(|sender, _| current.contains_key(sender));
                        continue;
                    }
                }
            };
            // Retiring the last grant removes the durable entry. A provider
            // that stalled with queued reports must respect that retirement.
            let still_visible = {
                let threads = self.runtime.lock();
                threads
                    .store
                    .data
                    .threads
                    .get(self.thread)?
                    .teammate_status
                    .contains_key(&report.sender)
            };
            if !still_visible {
                self.seen.remove(&report.sender);
                continue;
            }
            self.seen.insert(report.sender.clone(), report.clone());
            return Some(report);
        }
    }
}

pub fn storage_error(error: &anyhow::Error) -> bool {
    error.is::<std::io::Error>() || error.is::<serde_json::Error>()
}

impl Threads {
    /// Called under the claim lock after the updated snapshot has been committed.
    pub fn notify_teammate(&self, recipient: &str, report: &TeammateReport) {
        if let Some(turn) = self.active.get(recipient)
            && !*turn.stop.borrow()
        {
            let _ = turn.status.send(report.clone());
        }
    }

    pub fn replies(&self, key: &str, turn_id: &str) -> Option<mpsc::Sender<OperatorReply>> {
        self.active
            .get(key)
            .filter(|turn| turn.id == turn_id && !*turn.stop.borrow())
            .and_then(|turn| turn.replies.clone())
    }

    pub fn control(&mut self, key: &str, action: Control) -> Result<Option<watch::Sender<bool>>> {
        match &action {
            Control::Accept { result_id }
                if self.store.data.thread(key)?.accepted_current_result() == Some(*result_id) =>
            {
                Ok(None)
            }
            Control::Stop { turn_id } => {
                let turn = self
                    .active
                    .get(key)
                    .filter(|turn| turn.id == *turn_id)
                    .context("this provider turn is no longer active")?;
                self.store.edit_thread(key, |s| s.control(action))?;
                turn.stop.send_replace(true);
                Ok(Some(turn.stop.clone()))
            }
            _ => {
                self.store.edit_thread(key, |s| s.control(action))?;
                Ok(None)
            }
        }
    }

    fn claim(&mut self, key: &str, default_provider: Provider) -> Result<Option<Launch>> {
        let state = self.store.data.thread(key)?;
        if self.active.contains_key(key) || !state.ready(now()) {
            return Ok(None);
        }
        let provider = state.provider_settings.provider.unwrap_or(default_provider);
        let checkout_root = self.store.data.checkout_root(key).cloned();
        let request = self
            .store
            .edit_thread(key, |s| Ok(begin_request(s, provider, checkout_root)))?;
        let (stop, stopped) = watch::channel(false);
        let (sender, replies) = mpsc::channel(16);
        let (updates, status) = broadcast::channel(128);
        self.active.insert(
            key.to_owned(),
            ActiveTurn {
                id: request.turn_id.clone(),
                stop,
                replies: (!matches!(provider, Provider::Command | Provider::Pi)
                    || request.input.pi_command)
                    .then_some(sender),
                status: updates,
            },
        );
        Ok(Some(Launch {
            request,
            stopped,
            replies,
            status,
        }))
    }

    fn observe(&mut self, request: &Request, event: ProviderEvent) -> Result<Option<Uuid>> {
        ensure!(
            self.active
                .get(&request.thread)
                .is_some_and(|t| t.id == request.turn_id && !*t.stop.borrow()),
            "this provider turn is no longer active"
        );
        if let ProviderEvent::PeerMessage { message, .. } = &event {
            crate::a2a::test_requests::check_target(&self.store.data, &request.thread, message)?;
        }
        self.store
            .edit_thread(&request.thread, |s| s.apply(&request.turn_id, event))
    }

    fn finish(&mut self, request: &Request, result: &Result<Option<Report>>) -> Result<()> {
        if !self.store.data.threads.contains_key(&request.thread)
            && self
                .active
                .get(&request.thread)
                .is_some_and(|turn| turn.id == request.turn_id && *turn.stop.borrow())
        {
            self.active.remove(&request.thread);
            return Ok(());
        }
        let target = match result {
            Ok(Some(Report {
                peer_message: Some(crate::model::PeerMessage::Directed(message)),
                ..
            })) => {
                crate::a2a::test_requests::check_target(&self.store.data, &request.thread, message)
            }
            _ => Ok(()),
        };
        self.store.edit_thread(&request.thread, |s| {
            ensure!(
                s.active
                    .as_ref()
                    .is_some_and(|turn| turn.id == request.turn_id),
                "provider no longer owns this turn"
            );
            let error = match result {
                Ok(Some(report)) => match target.and_then(|()| s.finish(report.clone(), now())) {
                    Ok(()) => return Ok(()),
                    Err(error) => error.to_string(),
                },
                Ok(None) => return s.end_stream(None),
                Err(e) => format!("{e:#}"),
            };
            s.end_stream(Some(ProviderEvent::Failed {
                error: error.into(),
            }))
        })?;
        self.active.remove(&request.thread);
        Ok(())
    }
}

fn begin_request(s: &mut State, provider: Provider, checkout_root: Option<PathBuf>) -> Request {
    let mut recent_events: Vec<_> = s
        .history
        .iter()
        .rev()
        .filter(|e| {
            matches!(
                e.kind.as_str(),
                "agent" | "user_turn" | "peer_turn" | "scheduled_turn" | "peer_sent"
            )
        })
        .take(24)
        .cloned()
        .collect();
    recent_events.reverse();
    // Older snapshots only identified the native Codex adapter by its display name.
    let previous = s.provider_adapter.unwrap_or(match s.provider.as_deref() {
        Some("Codex") => Provider::Codex,
        _ => Provider::Command,
    });
    if previous != provider {
        s.provider_thread_id = None;
        s.codex_peer_tool = false;
        s.codex_test_tool = false;
        s.readings = Default::default();
        s.provider = None;
    }
    s.provider_adapter = Some(provider);
    if provider != Provider::Command {
        s.provider = Some(provider.label().into());
    }
    if provider == Provider::Codex && s.provider_thread_id.is_none() {
        s.codex_peer_tool = true; // thread/start registers the dynamic tool.
        s.codex_test_tool = true;
    }
    let turn = s.begin();
    let peers = s.peers();
    let test_delivery = s.test_delivery(&turn.input);
    let teammate_test = test_delivery
        .and_then(|msg| msg.test.as_ref())
        .map(|test| test.message.clone());
    let test_spec = teammate_test
        .as_ref()
        .filter(|m| !m.action.starts_test())
        .and_then(|m| s.test_attempts.get(&m.attempt_id))
        .map(|a| a.spec.clone());
    let repair_attempt_id = teammate_test
        .as_ref()
        .and_then(|m| s.test_attempts.get(&m.attempt_id))
        .and_then(|a| a.repair_attempt_id);
    Request {
        provider,
        model: s.provider_settings.model.clone(),
        codex_effort: s.codex_effort.clone(),
        codex_plan_mode: s.codex_plan_mode,
        codex_service_tier: s.codex_service_tier.clone(),
        thread: s.thread.clone(),
        turn_id: turn.id,
        directory: s.context.directory.clone(),
        checkout_root,
        provider_thread_id: s.provider_thread_id.clone(),
        peer: if let Some(msg) = test_delivery {
            Some(msg.from.clone())
        } else if turn.input.source == crate::model::Source::Peer {
            turn.input.from.clone().or_else(|| s.peer.clone())
        } else {
            (peers.len() == 1).then(|| peers[0].clone())
        },
        legacy_peer_reply: provider == Provider::Codex && !s.codex_peer_tool && !peers.is_empty(),
        legacy_test_reply: provider == Provider::Codex && !s.codex_test_tool,
        peers,
        explicit_pairs: !s.pair_grants.is_empty(),
        input: turn.input,
        teammate_test,
        test_spec,
        repair_attempt_id,
        test_run: None,
        autopilot: s.pilot.clone(),
        recent_events,
        teammate_status: s.teammate_status.values().cloned().collect(),
    }
}

impl Runtime {
    pub fn open(config: Config) -> Result<Self> {
        let store = Store::open(&config)?;
        if let Err(error) = crate::a2a::test_requests::recover_files(&config.directory, &store.data)
        {
            eprintln!("cleaning up interrupted teammate test directories: {error:#}");
        }
        Ok(Self {
            hosts: crate::hosts::HostTree::open(&config)?,
            placement_joins: Default::default(),
            command_cache: Default::default(),
            deletion_prompts: Default::default(),
            config,
            threads: Mutex::new(Threads {
                store,
                active: HashMap::new(),
            }),
        })
    }

    pub fn lock(&self) -> MutexGuard<'_, Threads> {
        self.threads.lock().expect("thread state lock poisoned")
    }

    pub async fn delete_members(&self, session: &str, ids: &[String]) -> Result<()> {
        let stops = {
            let mut threads = self.lock();
            let owner = crate::config::address_parts(session)?.0 == self.config.host();
            if let Some(receipt) = threads.store.data.deleted_members.get(session) {
                ensure!(receipt == ids, "different deletion snapshot for {session}");
            } else {
                threads
                    .store
                    .edit(|c| c.remove_members(session, ids, owner))?;
            }
            // Fence events and signal every live process while still holding the claim lock.
            ids.iter()
                .filter_map(|key| threads.active.get(key))
                .map(|turn| {
                    turn.stop.send_replace(true);
                    turn.stop.clone()
                })
                .collect::<Vec<_>>()
        };
        for stop in stops {
            stop.closed().await;
        }
        Ok(())
    }

    async fn save_event(&self, request: &Request, event: ProviderEvent) -> Result<Option<Uuid>> {
        loop {
            match self.lock().observe(request, event.clone()) {
                Err(e) if storage_error(&e) => eprintln!("saving provider event: {e:#}"),
                result => return result,
            }
            sleep(Duration::from_secs(1)).await;
        }
    }

    async fn provider_turn(
        &self,
        request: &mut Request,
        replies: mpsc::Receiver<OperatorReply>,
        status: broadcast::Receiver<TeammateReport>,
    ) -> Result<Option<Report>> {
        use crate::a2a::test_requests::PreparedTurn;
        let _files = match self.prepare_test_turn(request).await? {
            PreparedTurn::Run(files) => files,
            PreparedTurn::Clarify(report) => return Ok(Some(report)),
        };
        let status = TeammateUpdates {
            runtime: self,
            thread: &request.thread,
            updates: status,
            seen: request
                .teammate_status
                .iter()
                .map(|report| (report.sender.clone(), report.clone()))
                .collect(),
            catch_up: Vec::new().into_iter(),
        };
        let command = self.config.worker_for(request.provider)?;
        request
            .provider
            .run(&command, request, replies, status, |event| {
                self.save_event(request, event)
            })
            .await
    }

    async fn run(self: Arc<Self>, launch: Launch) -> Result<()> {
        let Launch {
            mut request,
            replies,
            status,
            mut stopped,
        } = launch;
        // Dropping the provider future stops its process before releasing the claim.
        // A stop may already have been committed before this task first runs.
        let result = tokio::select! {
            biased;
            _ = stopped.changed() => Ok(None),
            result = self.provider_turn(&mut request, replies, status) => result,
        };
        // A stop caller can now return even when releasing the durable claim needs a retry.
        drop(stopped);
        loop {
            match self.lock().finish(&request, &result) {
                Err(e) if storage_error(&e) => eprintln!("saving turn outcome: {e:#}"),
                result => return result,
            }
            sleep(Duration::from_secs(1)).await;
        }
    }

    fn start_ready(self: &Arc<Self>, tasks: &mut JoinSet<Result<()>>) {
        let at = now();
        let ready: Vec<_> = self
            .lock()
            .store
            .data
            .threads
            .values()
            .filter(|state| state.ready(at))
            .map(|state| state.thread.clone())
            .collect();
        for key in ready {
            let claimed = self.lock().claim(&key, self.config.provider);
            match claimed {
                Ok(Some(launch)) => {
                    tasks.spawn(self.clone().run(launch));
                }
                Ok(None) => {}
                Err(error) => eprintln!("claiming a turn for {key}: {error:#}"),
            }
        }
    }

    pub async fn run_turns(self: Arc<Self>) -> Result<()> {
        let mut tasks = JoinSet::new();
        let mut ticks = interval(Duration::from_millis(150));
        ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _ = ticks.tick() => self.start_ready(&mut tasks),
                Some(done) = tasks.join_next(), if !tasks.is_empty() => {
                    done.context("provider supervisor task failed")??;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ThreadContext;
    use std::fs;

    #[test]
    fn a_resume_identity_belongs_to_its_adapter_even_with_a_shared_display_name() {
        use Provider::{Codex, Command, Grok, OpenCode};
        for (saved, label, next, resume) in [
            (Some(Command), "Codex", Command, true),
            (Some(Command), "Codex", Codex, false),
            (Some(Codex), "Codex", Command, false),
            (None, "Codex", Codex, true),
            (None, "Command worker", Command, true),
            (None, "Codex", Command, false),
            (None, "Command worker", Codex, false),
            (Some(OpenCode), "OpenCode", OpenCode, true),
            (Some(OpenCode), "OpenCode", Grok, false),
            (Some(Command), "Grok", Grok, false),
        ] {
            let mut state = State::new(
                "host/a".into(),
                None,
                ThreadContext {
                    session_host: "host".into(),
                    session_id: "session".into(),
                    session_name: "Feature".into(),
                    thread_name: "A".into(),
                    directory: "/work".into(),
                },
            );
            state.provider = Some(label.into());
            state.provider_adapter = saved;
            state.provider_thread_id = Some("original".into());
            state.readings.model = Some("previous-model".into());
            let request = begin_request(&mut state, next, None);
            assert_eq!(
                request.provider_thread_id.as_deref(),
                resume.then_some("original")
            );
            assert_eq!(
                state.readings.model.as_deref(),
                resume.then_some("previous-model")
            );
            assert!(state.provider_adapter == Some(next));
        }
    }

    #[tokio::test]
    async fn a_lagging_provider_recovers_changed_reports_once() -> Result<()> {
        let root = std::env::temp_dir().join(format!("orbmux-status-lag-{}", Uuid::new_v4()));
        fs::create_dir(&root)?;
        let mut config: Config = serde_json::from_value(serde_json::json!({
            "thread": "host/a", "listen": "127.0.0.1:7700", "control_token": "unused",
            "workspace": &root, "worker": ["true"]
        }))?;
        config.directory = root.clone();
        let runtime = Runtime::open(config)?;
        let (tx, updates) = broadcast::channel(1);
        let report = |sender: &str, revision| TeammateReport {
            sender: sender.into(),
            sender_session: "host/feature".into(),
            task_id: format!("{sender}-task"),
            state: "TASK_STATE_WORKING".into(),
            activity: format!("Work step {revision}"),
            reported_at: 100 + revision,
            turn_number: 1,
            revision,
        };
        let initial = report("host/b", 1);
        let latest = report("host/c", 8);
        let mut feed = TeammateUpdates {
            runtime: &runtime,
            thread: "host/a",
            updates,
            seen: HashMap::from([(initial.sender.clone(), initial.clone())]),
            catch_up: Vec::new().into_iter(),
        };
        runtime.lock().store.edit_thread("host/a", |state| {
            for item in [initial, latest.clone()] {
                state.teammate_status.insert(item.sender.clone(), item);
            }
            Ok(())
        })?;
        for revision in 1..=8 {
            tx.send(report("host/c", revision))?;
        }
        assert_eq!(feed.recv().await, Some(latest));
        tx.send(report("host/b", 2))?;
        assert_eq!(feed.recv().await, Some(report("host/b", 2)));
        tx.send(report("host/c", 9))?;
        runtime.lock().store.edit_thread("host/a", |state| {
            state.teammate_status.remove("host/c");
            Ok(())
        })?;
        drop(tx);
        assert_eq!(feed.recv().await, None);
        drop(runtime);
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[tokio::test]
    async fn a_stop_between_claim_and_launch_fences_events_and_skips_the_process() -> Result<()> {
        let root = std::env::temp_dir().join(format!("orbmux-before-launch-{}", Uuid::new_v4()));
        fs::create_dir(&root)?;
        let mut config: Config = serde_json::from_value(serde_json::json!({
            "thread": "host/a", "listen": "127.0.0.1:7700", "control_token": "unused",
            "workspace": &root, "worker": ["touch", "launched"]
        }))?;
        config.directory = root.clone();
        let runtime = Arc::new(Runtime::open(config)?);
        let key = "host/a";
        let (launch, ack) = {
            let mut threads = runtime.lock();
            threads.control(
                key,
                Control::Say {
                    text: "first".into(),
                },
            )?;
            let launch = threads.claim(key, Provider::Command)?.unwrap();
            let ack = threads
                .control(
                    key,
                    Control::Stop {
                        turn_id: launch.request.turn_id.clone(),
                    },
                )?
                .unwrap();
            assert!(
                threads
                    .observe(
                        &launch.request,
                        ProviderEvent::Submitted {
                            key: "late".into(),
                            text: "late result".into()
                        }
                    )
                    .is_err()
            );
            threads.control(
                key,
                Control::Say {
                    text: "follow-up".into(),
                },
            )?;
            assert!(threads.claim(key, Provider::Command)?.is_none());
            (launch, ack)
        };
        runtime.clone().run(launch).await?;
        ack.closed().await;
        assert!(!root.join("launched").exists());
        let threads = runtime.lock();
        let state = threads.store.data.thread(key)?;
        assert_eq!(state.turns.len(), 1);
        assert!(state.active.is_none() && state.result_id.is_none());
        assert!(state.ready(now()));
        assert_eq!(state.inbox[0].text, "follow-up");
        drop(threads);
        drop(runtime);
        fs::remove_dir_all(root)?;
        Ok(())
    }
}
