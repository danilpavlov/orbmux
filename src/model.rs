use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet, VecDeque};
use std::time::{SystemTime, UNIX_EPOCH};
use uuid::Uuid;

pub mod autopilot;
pub mod lifecycle;
mod peer;
#[path = "a2a/repair.rs"]
pub mod repair;
pub mod review;
pub mod teammate_test;
pub use autopilot::{GoalEnd, PeerGoals, Pilot, StoppedPilot};
pub use lifecycle::{ProviderEvent, Readings, ThreadContext, ThreadSummary, TurnRecord};
pub use peer::{DirectedMessage, PairGrant, PeerKind, PeerMessage};

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

pub fn check_text(value: &str) -> Result<()> {
    ensure!(
        !value.trim().is_empty() && value.len() <= 16384,
        "text must contain 1 to 16384 bytes"
    );
    Ok(())
}

pub(crate) const MAX_PEER_HOPS: u8 = 4;

#[derive(Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Message {
    pub id: String,
    pub from: String,
    pub to: String,
    pub text: String,
    pub hops: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<PeerKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pair_revision: Option<u64>,
    #[serde(default, skip_serializing_if = "PeerGoals::is_empty")]
    pub goals: PeerGoals,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub test: Option<teammate_test::ScopedTest>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct PeerReceipt {
    pub message: Message,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
}

impl Message {
    pub fn validate_payload(&self) -> Result<()> {
        ensure!(!self.id.is_empty(), "missing message ID");
        ensure!(
            (1..=MAX_PEER_HOPS).contains(&self.hops),
            "invalid peer reply depth"
        );
        check_text(&self.text)
    }
}

#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    User,
    Peer,
    Autopilot,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CodexCommand {
    Compact,
    Review { target: ReviewTarget },
    Init,
    Skill { name: String, prompt: String },
    Plan { prompt: String },
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum ReviewTarget {
    UncommittedChanges,
    BaseBranch { branch: String },
    Commit { sha: String, title: Option<String> },
    Custom { instructions: String },
}

pub enum UserCommand {
    Pi,
    Codex(CodexCommand),
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Input {
    pub source: Source,
    /// An operator selected a command from this thread's Pi command menu.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pi_command: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codex_command: Option<CodexCommand>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
    /// Original test delivery continued by an operator answering a command worker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub test_origin: Option<String>,
    pub text: String,
    pub hops: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<PeerKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pair_revision: Option<u64>,
    #[serde(default, skip_serializing_if = "PeerGoals::is_empty")]
    pub goals: PeerGoals,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Turn {
    #[serde(default = "new_turn_id")]
    pub id: String,
    pub input: Input,
    pub pilot_id: Option<Uuid>,
}

fn new_turn_id() -> String {
    Uuid::new_v4().to_string()
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Event {
    pub at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer: Option<peer::PeerAttribution>,
    pub kind: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<lifecycle::RequestId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
}

impl Event {
    fn for_turn(id: &str, kind: &str, text: String, at: u64) -> Self {
        Self {
            at,
            peer: None,
            kind: kind.into(),
            text,
            turn_id: Some(id.into()),
            command: None,
            request_id: None,
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Stop {
    pub reason: String,
    pub text: String,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Continue,
    WaitForPeer,
    NeedsHuman,
    Done,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Report {
    pub outcome: Outcome,
    pub text: String,
    pub peer_message: Option<PeerMessage>,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Control {
    Send,
    ConfigureProvider {
        settings: ProviderSettings,
    },
    /// Fill the empty thread created when a tmux picker accepts placement.
    FirstPrompt {
        text: String,
        send: bool,
    },
    Stop {
        turn_id: String,
    },
    Accept {
        result_id: Uuid,
    },
    ArchiveThread {
        archived: bool,
    },
    RenameThread {
        name: String,
    },
    Say {
        text: String,
    },
    FollowUp {
        text: String,
    },
    Autopilot {
        goal: String,
        directive: String,
        every_seconds: u64,
        turns: u32,
    },
    Pause,
    Resume,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, clap::ValueEnum, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Provider {
    #[default]
    Command,
    Codex,
    Pi,
    #[serde(alias = "claude", alias = "claude_code")]
    #[value(alias = "claude", alias = "claude_code")]
    ClaudeCode,
    #[serde(rename = "opencode")]
    #[value(name = "opencode")]
    OpenCode,
    Grok,
    Muse,
    #[serde(alias = "deepseek", alias = "deepseek_harness")]
    #[value(alias = "deepseek", alias = "deepseek_harness")]
    DeepseekHarness,
    #[serde(alias = "qwen", alias = "qwen_code")]
    #[value(alias = "qwen", alias = "qwen_code")]
    QwenCode,
    #[serde(rename = "zcode")]
    #[value(name = "zcode")]
    ZCode,
    Antigravity,
    #[serde(alias = "hermes", alias = "hermes_agent")]
    #[value(alias = "hermes", alias = "hermes_agent")]
    HermesAgent,
    #[serde(alias = "mimo", alias = "mimo_code")]
    #[value(alias = "mimo", alias = "mimo_code")]
    MimoCode,
}

impl Provider {
    pub fn label(self) -> &'static str {
        match self {
            Self::Command => "Command worker",
            Self::Codex => "Codex",
            Self::Pi => "Pi",
            Self::ClaudeCode => "Claude Code",
            Self::OpenCode => "OpenCode",
            Self::Grok => "Grok",
            Self::Muse => "Muse",
            Self::DeepseekHarness => "DeepSeek Harness",
            Self::QwenCode => "Qwen Code",
            Self::ZCode => "ZCode",
            Self::Antigravity => "Antigravity",
            Self::HermesAgent => "Hermes Agent",
            Self::MimoCode => "MiMo Code",
        }
    }
}

#[derive(Clone, Default, Eq, PartialEq, clap::Args, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderSettings {
    /// Agent to run on the execution host. Defaults to that orb's provider.
    #[arg(long, value_enum)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<Provider>,
    /// Optional model ID. Pi also accepts provider/model.
    #[arg(long)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

impl ProviderSettings {
    pub fn is_default(&self) -> bool {
        self.provider.is_none() && self.model.is_none()
    }

    pub fn for_host(mut self, default: Provider) -> Result<Self> {
        let provider = *self.provider.get_or_insert(default);
        ensure!(
            provider != Provider::Command || default == Provider::Command,
            "this orb has no command worker configured"
        );
        if let Some(model) = &self.model {
            ensure!(
                provider != Provider::Command,
                "choose a named agent provider to set a model"
            );
            ensure!(
                !model.is_empty()
                    && model.len() <= 256
                    && !model.starts_with('-')
                    && !model.chars().any(|c| c.is_whitespace() || c.is_control()),
                "enter a model ID of up to 256 characters without spaces or a leading dash"
            );
        }
        Ok(self)
    }
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskCursor {
    #[serde(default)]
    pub turn_number: u64,
    pub session: String,
    pub task_id: String,
    pub revision: u64,
    pub terminal: bool,
}

#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct StatusReferences {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_task: Option<TaskCursor>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub teammate_tasks: BTreeMap<String, TaskCursor>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub test_recipients: Vec<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct TeammateReport {
    pub sender: String,
    pub sender_session: String,
    pub task_id: String,
    pub turn_number: u64,
    pub revision: u64,
    pub state: String,
    pub activity: String,
    pub reported_at: u64,
}

impl TeammateReport {
    pub fn terminal(&self) -> bool {
        matches!(
            self.state.as_str(),
            "TASK_STATE_COMPLETED" | "TASK_STATE_FAILED" | "TASK_STATE_CANCELED"
        )
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct TaskActivity {
    session: String,
    revision: u64,
    at: u64,
    state: String,
    activity: String,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct State {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub archived: bool,
    pub thread: String,
    pub peer: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub pair_grants: BTreeMap<String, PairGrant>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub teammate_status: BTreeMap<String, TeammateReport>,
    // Parallel to turns: the thread address, task ID and turn number are
    // implicit, so each committed transition needs only its changing fields.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    teammate_journal: Vec<Vec<TaskActivity>>,
    pub context: ThreadContext,
    pub draft: Option<String>,
    #[serde(default, skip_serializing_if = "ProviderSettings::is_default")]
    pub provider_settings: ProviderSettings,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codex_effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codex_plan_mode: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codex_service_tier: Option<String>,
    pub provider: Option<String>,
    /// Configured adapter that owns the resume ID, independent of its display name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_adapter: Option<Provider>,
    pub provider_thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub codex_peer_tool: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub codex_test_tool: bool,
    #[serde(default)]
    pub turns: Vec<TurnRecord>,
    #[serde(default)]
    pub readings: Readings,
    pub result_id: Option<Uuid>,
    /// The most recently accepted version. Earlier acceptances remain in history.
    pub accepted_result_id: Option<Uuid>,
    pub pilot: Option<Pilot>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stopped_pilot: Option<StoppedPilot>,
    pub paused: bool,
    pub needs_you: Option<Stop>,
    pub waiting_for_peer: bool,
    pub active: Option<Turn>,
    pub inbox: VecDeque<Input>,
    pub outbox: VecDeque<Message>,
    pub delivery_error: Option<String>,
    pub seen: HashSet<String>,
    // Prototype receipts only recorded the ID. New receipts also bind it to its payload.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub peer_receipts: BTreeMap<String, PeerReceipt>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub test_attempts: BTreeMap<Uuid, teammate_test::TestAttempt>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub current_test_attempts: BTreeMap<Uuid, Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_test_failure: Option<Uuid>,
    pub history: Vec<Event>,
}

impl State {
    /// Capture the committed observation. On first loading an older catalog,
    /// the last known observation of each legacy turn is the available baseline.
    pub fn journal_teammate_activity(&mut self) -> bool {
        let mut changed = false;
        let start = self.teammate_journal.len().saturating_sub(1);
        for (index, turn) in self.turns.iter().enumerate().skip(start) {
            if index == self.teammate_journal.len() {
                self.teammate_journal.push(Vec::new());
            }
            let entries = &mut self.teammate_journal[index];
            if entries
                .last()
                .is_some_and(|last| last.revision == turn.activity_revision)
            {
                continue;
            }
            entries.push(TaskActivity {
                session: format!("{}/{}", self.context.session_host, self.context.session_id),
                revision: turn.activity_revision,
                at: turn.activity_at,
                activity: turn.teammate_activity().into(),
                state: turn.task_state().into(),
            });
            changed = true;
        }
        changed
    }

    pub fn teammate_replay(
        &self,
        after: (u64, u64),
        through: (u64, u64),
        session: &str,
    ) -> Vec<TeammateReport> {
        let mut page = Vec::new();
        let mut bytes = 2; // JSON array brackets
        let start = usize::try_from(after.0.saturating_sub(1)).unwrap_or(usize::MAX);
        for (index, (turn, entries)) in self
            .turns
            .iter()
            .zip(&self.teammate_journal)
            .enumerate()
            .skip(start)
        {
            let number = index as u64 + 1;
            if number > through.0 {
                break;
            }
            let first = entries.partition_point(|row| (number, row.revision) <= after);
            for row in &entries[first..] {
                if (number, row.revision) > through {
                    return page;
                }
                if row.session != session {
                    continue;
                }
                let report = TeammateReport {
                    sender: self.thread.clone(),
                    sender_session: row.session.clone(),
                    task_id: turn.id.clone(),
                    turn_number: number,
                    revision: row.revision,
                    state: row.state.clone(),
                    activity: row.activity.clone(),
                    reported_at: row.at,
                };
                let encoded = serde_json::to_vec(&report).expect("serializable status report");
                bytes += encoded.len() + 1;
                if bytes > 120 * 1024 {
                    return page;
                }
                page.push(report);
                if page.len() == 16 {
                    return page;
                }
            }
        }
        page
    }

    pub fn clear_replay_journal(&mut self) {
        self.teammate_journal.clear();
    }

    pub fn latest_task(&self) -> Option<TaskCursor> {
        let turn = self.turns.last()?;
        Some(TaskCursor {
            turn_number: self.turns.len() as u64,
            session: format!("{}/{}", self.context.session_host, self.context.session_id),
            task_id: turn.id.clone(),
            revision: turn.activity_revision,
            terminal: turn.outcome.is_some(),
        })
    }

    pub fn status_references(&self) -> StatusReferences {
        StatusReferences {
            test_recipients: self
                .outbox
                .iter()
                .filter(|m| m.test.is_some())
                .map(|m| m.to.clone())
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .collect(),
            latest_task: self.latest_task(),
            teammate_tasks: self
                .teammate_status
                .iter()
                .map(|(sender, report)| {
                    (
                        sender.clone(),
                        TaskCursor {
                            turn_number: report.turn_number,
                            session: report.sender_session.clone(),
                            task_id: report.task_id.clone(),
                            revision: report.revision,
                            terminal: report.terminal(),
                        },
                    )
                })
                .collect(),
        }
    }

    pub fn new(thread: String, peer: Option<String>, context: ThreadContext) -> Self {
        Self {
            thread,
            archived: false,
            peer,
            pair_grants: BTreeMap::new(),
            teammate_status: BTreeMap::new(),
            teammate_journal: Vec::new(),
            context,
            draft: None,
            provider_settings: ProviderSettings::default(),
            codex_effort: None,
            codex_plan_mode: None,
            codex_service_tier: None,
            provider: None,
            provider_adapter: None,
            provider_thread_id: None,
            codex_peer_tool: false,
            codex_test_tool: false,
            turns: Vec::new(),
            readings: Readings::default(),
            result_id: None,
            accepted_result_id: None,
            pilot: None,
            stopped_pilot: None,
            paused: false,
            needs_you: None,
            waiting_for_peer: false,
            active: None,
            inbox: VecDeque::new(),
            outbox: VecDeque::new(),
            delivery_error: None,
            seen: HashSet::new(),
            peer_receipts: BTreeMap::new(),
            test_attempts: BTreeMap::new(),
            current_test_attempts: BTreeMap::new(),
            latest_test_failure: None,
            history: Vec::new(),
        }
    }

    pub fn event(&mut self, kind: &str, text: impl Into<String>) {
        self.history.push(Event {
            at: now(),
            peer: None,
            kind: kind.into(),
            text: text.into(),
            turn_id: self.active.as_ref().map(|t| t.id.clone()),
            command: None,
            request_id: None,
        });
    }

    pub fn stop(&mut self, reason: &str, text: String) {
        self.waiting_for_peer = false;
        self.event(reason, &text);
        self.needs_you = Some(Stop {
            reason: reason.into(),
            text,
        });
    }

    pub fn can_configure_provider(&self) -> bool {
        self.turns.is_empty()
            && self.active.is_none()
            && self.inbox.is_empty()
            && self.pilot.is_none()
            && self.provider_thread_id.is_none()
    }

    pub fn control(&mut self, action: Control) -> Result<()> {
        match action {
            Control::ConfigureProvider { settings } => {
                ensure!(
                    self.can_configure_provider(),
                    "choose the provider before the first turn is queued"
                );
                if self.provider_settings != settings {
                    self.codex_effort = None;
                    self.codex_service_tier = None;
                }
                if self.provider_settings.provider != settings.provider {
                    self.codex_plan_mode = None;
                }
                self.provider_settings = settings;
            }
            Control::Accept { result_id } => self.accept_result(result_id)?,
            Control::Stop { turn_id } => {
                ensure!(
                    self.active.as_ref().is_some_and(|t| t.id == turn_id)
                        && self
                            .turns
                            .last()
                            .is_some_and(|t| t.id == turn_id && t.outcome.is_none()),
                    "turn {turn_id} is no longer running"
                );
                // Keep the claim until the supervisor has disposed of the provider.
                self.apply(
                    &turn_id,
                    ProviderEvent::Interrupted {
                        reason: Some("Stopped by user.".into()),
                    },
                )?;
            }
            Control::FirstPrompt { text, send } => {
                check_text(&text)?;
                ensure!(
                    self.turns.is_empty()
                        && self.active.is_none()
                        && self.inbox.is_empty()
                        && self.draft.is_none(),
                    "this thread already has a prompt"
                );
                self.draft = Some(text);
                if send {
                    self.control(Control::Send)?;
                }
            }
            Control::Send => {
                let text = self
                    .draft
                    .clone()
                    .ok_or_else(|| anyhow::anyhow!("no parked draft to send"))?;
                self.control(Control::Say { text })?;
                self.draft = None;
            }
            Control::ArchiveThread { archived } => self.archived = archived,
            Control::RenameThread { name } => {
                check_text(&name)?;
                self.context.thread_name = name;
            }
            Control::FollowUp { text } => {
                ensure!(
                    self.summary().pending_request.is_none(),
                    "answer the pending request before sending a follow-up"
                );
                self.control(Control::Say { text })?;
            }
            Control::Say { text } => self.queue_user_input(text, None)?,
            Control::Autopilot {
                goal,
                directive,
                every_seconds,
                turns,
            } => self.start_pilot(goal, directive, every_seconds, turns)?,
            Control::Pause => {
                if !self.paused {
                    self.paused = true;
                    self.event("paused", "User took control");
                }
            }
            Control::Resume => self.resume(),
        }
        Ok(())
    }

    pub fn queue_user_input(&mut self, text: String, command: Option<UserCommand>) -> Result<()> {
        check_text(&text)?;
        let (test_origin, hops, goals) = self
            .pending_test_question()
            .map(|msg| {
                (
                    Some(msg.id.clone()),
                    self.test_input_hops(msg),
                    PeerGoals {
                        sender: msg.goals.sender,
                        recipient: self.pilot.as_ref().map(|p| p.id),
                    },
                )
            })
            .unwrap_or_default();
        ensure!(
            test_origin.is_none() || self.has_test_allowance(),
            "the Autopilot turn allowance is exhausted; set a new allowance to continue this test"
        );
        if self.result_id.is_some() || self.turns.last().is_some_and(|t| t.outcome.is_some()) {
            self.supersede_result();
        }
        let index = if self.needs_you.take().is_some() {
            0
        } else {
            self.inbox
                .iter()
                .take_while(|i| i.source == Source::User)
                .count()
        };
        self.inbox.insert(
            index,
            Input {
                source: Source::User,
                pi_command: matches!(command, Some(UserCommand::Pi)),
                codex_command: match command {
                    Some(UserCommand::Codex(cmd)) => Some(cmd),
                    _ => None,
                },
                message_id: None,
                test_origin,
                from: None,
                kind: None,
                pair_revision: None,
                text,
                hops,
                goals,
            },
        );
        Ok(())
    }

    pub fn validate_message(&self, msg: &Message) -> Result<()> {
        ensure!(
            msg.to == self.thread && self.permits_peer_revision(&msg.from, msg.pair_revision),
            "message is outside this thread pairing"
        );
        msg.validate_payload()
    }

    pub fn receive(&mut self, msg: Message, task_id: Option<String>) {
        self.record_delivery(msg, task_id, repair::Delivery::Work);
    }

    pub fn record_delivery(
        &mut self,
        msg: Message,
        task_id: Option<String>,
        delivery: repair::Delivery,
    ) {
        if self.seen.insert(msg.id.clone()) {
            // Prototype inputs have one immutable configured sender. Preserve their wire shape.
            let addressed = msg.kind.is_some() || msg.pair_revision.is_some() || msg.test.is_some();
            let task = task_id
                .as_ref()
                .and_then(|id| self.turns.iter().find(|t| t.id == *id));
            let goals = PeerGoals {
                recipient: msg
                    .goals
                    .recipient
                    .or_else(|| task.and_then(|t| t.pilot_id)),
                ..msg.goals
            };
            let turn_id = task
                .map(|turn| turn.id.clone())
                .or_else(|| match goals.recipient {
                    Some(id) => self
                        .turns
                        .iter()
                        .rev()
                        .find(|t| t.pilot_id == Some(id))
                        .map(|t| t.id.clone()),
                    None => self.active.as_ref().map(|t| t.id.clone()),
                });
            if delivery != repair::Delivery::Replay {
                self.history.push(Event::delivery(&msg, true, turn_id));
            }
            if delivery == repair::Delivery::Work
                && (goals.recipient.is_none()
                    || goals.recipient == self.latest_pilot().map(|p| p.id))
            {
                self.inbox.push_back(Input {
                    source: Source::Peer,
                    pi_command: false,
                    codex_command: None,
                    message_id: addressed.then(|| msg.id.clone()),
                    test_origin: None,
                    from: addressed.then(|| msg.from.clone()),
                    kind: msg.kind,
                    pair_revision: msg.pair_revision,
                    text: msg.text.clone(),
                    hops: self.test_input_hops(&msg),
                    goals,
                });
            }
            self.peer_receipts.insert(
                msg.id.clone(),
                PeerReceipt {
                    message: msg,
                    task_id,
                },
            );
        }
    }

    pub fn begin(&mut self) -> Turn {
        let input = self
            .next_input_index()
            .and_then(|index| self.inbox.remove(index))
            .unwrap_or_else(|| Input {
                source: Source::Autopilot,
                pi_command: false,
                codex_command: None,
                message_id: None,
                test_origin: None,
                from: None,
                kind: None,
                pair_revision: None,
                text: "Continue toward the current goal.".into(),
                hops: 0,
                goals: PeerGoals::default(),
            });
        let kind = match input.source {
            Source::User => {
                self.needs_you = None;
                "user_turn"
            }
            Source::Peer => "peer_turn",
            Source::Autopilot => "scheduled_turn",
        };
        if (input.source != Source::User || input.test_origin.is_some())
            && let Some(p) = &mut self.pilot
        {
            p.turns_left -= 1;
        }
        self.waiting_for_peer = false;
        let turn = Turn {
            id: new_turn_id(),
            input,
            pilot_id: self.pilot.as_ref().map(|p| p.id),
        };
        repair::reserve_legacy(self, &turn);
        let at = now();
        let reason = match (&turn.input.source, &self.pilot) {
            (Source::Autopilot, Some(p)) => &p.goal,
            _ => &turn.input.text,
        };
        let mut event = Event::for_turn(&turn.id, kind, reason.clone(), at);
        if let (Some(id), Some(from)) = (&turn.input.message_id, &turn.input.from) {
            event.peer = Some(peer::PeerAttribution {
                id: id.clone(),
                address: from.clone(),
                kind: turn.input.kind,
            });
        }
        self.history.push(event);
        self.turns.push(TurnRecord::for_worker(&turn, at));
        self.provider.get_or_insert_with(|| "Command worker".into());
        self.active = Some(turn.clone());
        turn
    }

    pub fn finish(&mut self, report: Report, at: u64) -> Result<()> {
        let turn = self
            .active
            .clone()
            .ok_or_else(|| anyhow::anyhow!("no active turn"))?;
        let record = self
            .turns
            .last()
            .ok_or_else(|| anyhow::anyhow!("missing claimed turn"))?;
        if record.outcome.is_some() {
            self.release_stream(turn.pilot_id, at);
            return Ok(());
        }
        check_text(&report.text)?;
        let current = !record.superseded
            && (turn.pilot_id == self.pilot.as_ref().map(|p| p.id) || self.result_id.is_some());
        let outgoing = if current && let Some(peer) = &report.peer_message {
            Some(self.prepare_peer_message(
                &turn,
                peer,
                matches!(report.outcome, Outcome::WaitForPeer),
            )?)
        } else {
            None
        };
        let reply = &record.reply;
        let tail = report
            .text
            .strip_prefix(reply)
            .map(str::to_owned)
            .unwrap_or_else(|| format!("\n{}", report.text));
        if !tail.is_empty() {
            self.apply(&turn.id, ProviderEvent::TextDelta { text: tail })?;
        }
        if matches!(report.outcome, Outcome::Done) && repair::may_submit(self, &turn.input) {
            self.apply(
                &turn.id,
                ProviderEvent::Submitted {
                    key: "worker-report".into(),
                    text: report.text.clone(),
                },
            )?;
        }
        self.apply(&turn.id, ProviderEvent::Completed)?;
        let progress_report = matches!(turn.input.source, Source::Autopilot)
            && matches!(report.outcome, Outcome::Continue)
            && report.peer_message.is_none();
        if let Some(msg) = outgoing {
            self.queue_peer_message(msg);
        }
        if matches!(report.outcome, Outcome::NeedsHuman) && current {
            if let Some(record) = self.turns.last_mut() {
                record.transition_activity(&report.text, at);
            }
            self.stop("needs_human", report.text.clone());
        }
        if current {
            repair::finish_turn(self, &turn);
        }
        self.release_turn(
            turn.pilot_id,
            at,
            progress_report.then_some(report.text.as_str()),
            matches!(report.outcome, Outcome::WaitForPeer) || repair::awaiting_retest(self, &turn),
        );
        Ok(())
    }

    pub fn end_stream(&mut self, missing_outcome: Option<ProviderEvent>) -> Result<()> {
        let turn = self
            .active
            .clone()
            .ok_or_else(|| anyhow::anyhow!("no active turn"))?;
        // A terminal observation wins over a later process exit or daemon restart.
        if let Some(event) = missing_outcome {
            self.apply(&turn.id, event)?;
        }
        self.release_stream(turn.pilot_id, now());
        Ok(())
    }

    /// Older provider streams could save a turn record without a worker claim.
    pub fn recover_stream(&mut self) -> Result<bool> {
        let (id, pilot_id) = if let Some(claim) = &self.active {
            (claim.id.clone(), claim.pilot_id)
        } else if let Some(open) = self.turns.last().filter(|turn| turn.outcome.is_none()) {
            (open.id.clone(), open.pilot_id)
        } else {
            return Ok(false);
        };
        self.apply(
            &id,
            ProviderEvent::Interrupted {
                reason: Some(
                    "Orb restarted during a turn. Inspect its effects before continuing.".into(),
                ),
            },
        )?;
        self.release_stream(pilot_id, now());
        Ok(true)
    }

    fn release_stream(&mut self, pilot_id: Option<Uuid>, at: u64) {
        let wait_for_retest = if let Some(turn) = self.active.clone()
            && self.turns.last().is_some_and(|record| {
                !record.superseded
                    && matches!(record.outcome, Some(lifecycle::TurnOutcome::Completed))
            }) {
            repair::finish_turn(self, &turn);
            repair::awaiting_retest(self, &turn)
        } else {
            false
        };
        let progress = self
            .turns
            .last()
            .filter(|t| {
                pilot_id.is_some()
                    && t.input
                        .as_ref()
                        .is_some_and(|i| i.source == Source::Autopilot)
                    && matches!(t.outcome, Some(lifecycle::TurnOutcome::Completed))
            })
            .map(|t| t.reply.clone());
        self.release_turn(pilot_id, at, progress.as_deref(), wait_for_retest);
    }
}

#[cfg(test)]
mod tests;
