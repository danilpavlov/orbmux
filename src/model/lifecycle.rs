use super::{DirectedMessage, Event, Input, PeerMessage, State, Turn, now, review::Finding};
use anyhow::{Result, anyhow, ensure};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::PathBuf;
use uuid::Uuid;

#[derive(Clone, Serialize, Deserialize)]
pub struct ThreadContext {
    pub session_host: String,
    pub session_id: String,
    pub session_name: String,
    pub thread_name: String,
    pub directory: PathBuf,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Parked,
    Working,
    WaitingForYou,
    TurnFinished,
    Failed,
    Interrupted,
    ReadyForReview,
    Done,
}

impl Status {
    pub fn label(self) -> &'static str {
        match self {
            Self::Parked => "Parked",
            Self::Working => "working...",
            Self::WaitingForYou => "* Waiting for you",
            Self::TurnFinished => "Turn finished",
            Self::Failed => "Failed",
            Self::Interrupted => "Interrupted",
            Self::ReadyForReview => "Ready for review",
            Self::Done => "Done",
        }
    }
}

#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Readings {
    pub model: Option<String>,
    pub effort: Option<String>,
    pub context_used: Option<u64>,
    pub context_limit: Option<u64>,
    pub context_percent: Option<f64>,
}

// An omitted reading retains the last observation. An explicit null withdraws it.
fn supplied<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> std::result::Result<Option<Option<T>>, D::Error> {
    Option::deserialize(deserializer).map(Some)
}

#[derive(Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadingUpdate {
    #[serde(default, deserialize_with = "supplied")]
    pub model: Option<Option<String>>,
    #[serde(default, deserialize_with = "supplied")]
    pub effort: Option<Option<String>>,
    #[serde(default, deserialize_with = "supplied")]
    pub context_used: Option<Option<u64>>,
    #[serde(default, deserialize_with = "supplied")]
    pub context_limit: Option<Option<u64>>,
    #[serde(default, deserialize_with = "supplied")]
    pub context_percent: Option<Option<f64>>,
}

impl Readings {
    fn update(&mut self, patch: ReadingUpdate) -> Result<()> {
        if let Some(Some(percent)) = patch.context_percent {
            ensure!(
                (0.0..=100.0).contains(&percent),
                "invalid context percentage"
            );
        }
        if let Some(model) = patch.model {
            if self.model.is_some() && self.model != model {
                *self = Self::default();
            }
            self.model = model;
        }
        if let Some(effort) = patch.effort {
            self.effort = effort;
        }
        if let Some(used) = patch.context_used {
            if self.context_used != used {
                self.context_percent = None;
            }
            self.context_used = used;
        }
        if let Some(limit) = patch.context_limit {
            if self.context_limit != limit {
                self.context_percent = None;
            }
            self.context_limit = limit;
        }
        if let Some(percent) = patch.context_percent {
            self.context_percent = percent;
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(untagged)]
pub enum RequestId {
    Text(String),
    Number(serde_json::Number),
}

impl std::str::FromStr for RequestId {
    type Err = serde_json::Error;

    fn from_str(id: &str) -> Result<Self, Self::Err> {
        if id.starts_with('"') {
            return serde_json::from_str::<String>(id).map(Self::Text);
        }
        Ok(match serde_json::from_str(id) {
            Ok(Value::Number(number)) => Self::Number(number),
            _ => Self::Text(id.into()),
        })
    }
}

#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestKind {
    Question,
    Approval,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum ReplyAction {
    Answer { text: String },
    Approve,
    Decline,
}

#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ApprovalChoices {
    pub allow: bool,
    pub decline: bool,
}

impl Default for ApprovalChoices {
    fn default() -> Self {
        Self {
            allow: true,
            decline: true,
        }
    }
}

impl ApprovalChoices {
    fn both(&self) -> bool {
        self.allow && self.decline
    }
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct PendingRequest {
    pub kind: RequestKind,
    pub turn_id: String,
    pub id: RequestId,
    pub text: String,
    #[serde(default, skip_serializing_if = "ApprovalChoices::both")]
    pub approval_choices: ApprovalChoices,
}

#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum RequestState {
    Open,
    Resolved,
    Closed,
}

#[derive(Clone, Serialize, Deserialize)]
struct Decision {
    #[serde(flatten)]
    request: PendingRequest,
    state: RequestState,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TurnOutcome {
    Completed,
    Failed { error: Value },
    Interrupted { reason: Option<String> },
}

pub(crate) fn failure_message(error: &Value) -> String {
    match error {
        Value::Null => "Provider reported a failed turn.".into(),
        Value::String(text) => text.clone(),
        detail => detail
            .get("message")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| detail.to_string()),
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Submission {
    key: String,
    pub id: Uuid,
    pub text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub findings: Vec<Finding>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct TurnRecord {
    pub id: String,
    pub input: Option<Input>,
    pub pilot_id: Option<Uuid>,
    #[serde(default)]
    pub(super) superseded: bool,
    pub reply: String,
    pub outcome: Option<TurnOutcome>,
    requests: Vec<Decision>,
    pub(crate) submissions: Vec<Submission>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    peer_calls: BTreeMap<String, (DirectedMessage, Uuid)>,
    pub(crate) activity: String,
    pub(crate) activity_at: u64,
    #[serde(default, skip_serializing_if = "no_activity_revision")]
    pub(crate) activity_revision: u64,
}

fn no_activity_revision(revision: &u64) -> bool {
    *revision == 0
}

impl TurnRecord {
    pub(crate) fn task_state(&self) -> &'static str {
        match &self.outcome {
            Some(TurnOutcome::Completed) => "TASK_STATE_COMPLETED",
            Some(TurnOutcome::Failed { .. }) => "TASK_STATE_FAILED",
            Some(TurnOutcome::Interrupted { .. }) => "TASK_STATE_CANCELED",
            None if self.pending().is_some() => "TASK_STATE_INPUT_REQUIRED",
            None => "TASK_STATE_WORKING",
        }
    }

    pub(crate) fn teammate_activity(&self) -> &str {
        // Leave space for the envelope in a 128 KiB A2A response. Most reports
        // fit even under worst-case JSON escaping and need no scan.
        if self.activity.len() <= 16 * 1024 {
            return &self.activity;
        }
        let mut bytes = 0;
        for (index, ch) in self.activity.char_indices() {
            bytes += match ch {
                '"' | '\\' | '\n' | '\t' | '\r' | '\u{08}' | '\u{0C}' => 2,
                '\0'..='\u{1f}' => 6,
                ch => ch.len_utf8(),
            };
            if bytes > 112 * 1024 {
                return &self.activity[..index];
            }
        }
        &self.activity
    }

    pub fn requests(&self) -> impl Iterator<Item = &PendingRequest> {
        self.requests.iter().map(|decision| &decision.request)
    }

    pub fn submissions(&self) -> impl DoubleEndedIterator<Item = (Uuid, &str)> {
        self.submissions.iter().map(|s| (s.id, s.text.as_str()))
    }

    pub(super) fn new(id: String, at: u64) -> Self {
        Self {
            id,
            input: None,
            pilot_id: None,
            superseded: false,
            reply: String::new(),
            outcome: None,
            requests: vec![],
            submissions: vec![],
            peer_calls: BTreeMap::new(),
            activity: "Turn started".into(),
            activity_at: at,
            activity_revision: 0,
        }
    }

    pub(super) fn for_worker(turn: &Turn, at: u64) -> Self {
        Self {
            input: Some(turn.input.clone()),
            pilot_id: turn.pilot_id,
            ..Self::new(turn.id.clone(), at)
        }
    }

    fn submit(&mut self, key: String, text: String) -> Result<(Uuid, bool)> {
        if let Some(saved) = self.submissions.iter().find(|s| s.key == key) {
            ensure!(
                saved.text == text,
                "submission key already has a different result"
            );
            return Ok((saved.id, false));
        }
        super::check_text(&text)?;
        let id = Uuid::new_v4();
        self.submissions.push(Submission {
            key,
            id,
            text,
            findings: Vec::new(),
        });
        Ok((id, true))
    }

    fn activity(&mut self, text: &str, at: u64) {
        if self.activity != text || self.activity_at != at {
            self.activity_revision += 1;
        }
        self.activity = text.to_owned();
        self.activity_at = at;
    }

    // A task state transition is observable even if its label and second
    // happen to match the preceding activity report.
    pub(super) fn transition_activity(&mut self, text: &str, at: u64) {
        self.activity_revision += 1;
        self.activity = text.to_owned();
        self.activity_at = at;
    }

    pub(crate) fn pending(&self) -> Option<&PendingRequest> {
        self.requests
            .iter()
            .find(|r| r.state == RequestState::Open)
            .map(|r| &r.request)
    }

    pub fn has_open_request(&self, id: &RequestId) -> bool {
        self.requests
            .iter()
            .any(|d| d.state == RequestState::Open && d.request.id == *id)
    }

    fn open_request(
        &mut self,
        id: RequestId,
        kind: RequestKind,
        text: &str,
        approval_choices: ApprovalChoices,
    ) -> Result<bool> {
        if let Some(existing) = self.requests.iter().find(|d| d.request.id == id) {
            ensure!(
                existing.request.kind == kind
                    && existing.request.text == text
                    && existing.request.approval_choices == approval_choices,
                "conflicting request ID"
            );
            return Ok(false);
        }
        self.requests.push(Decision {
            request: PendingRequest {
                kind,
                id,
                turn_id: self.id.clone(),
                text: text.into(),
                approval_choices,
            },
            state: RequestState::Open,
        });
        Ok(true)
    }

    fn close(&mut self, outcome: TurnOutcome) {
        for decision in &mut self.requests {
            if decision.state == RequestState::Open {
                decision.state = RequestState::Closed;
            }
        }
        self.outcome = Some(outcome);
    }
}

#[derive(Clone, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case", deny_unknown_fields)]
pub enum ProviderEvent {
    Started {
        provider: Option<String>,
        provider_thread_id: Option<String>,
    },
    TextDelta {
        text: String,
    },
    Activity {
        text: String,
    },
    #[serde(skip)]
    CommandActivity {
        command: String,
        status: String,
    },
    Request {
        kind: RequestKind,
        id: RequestId,
        text: String,
        #[serde(default)]
        approval_choices: ApprovalChoices,
    },
    RequestResolved {
        id: RequestId,
        // Only the operator reply path knows what the user actually chose.
        #[serde(skip)]
        reply: Option<ReplyAction>,
    },
    Readings(ReadingUpdate),
    Submitted {
        key: String,
        text: String,
    },
    PeerMessage {
        key: String,
        #[serde(flatten)]
        message: DirectedMessage,
    },
    Completed,
    Failed {
        #[serde(default)]
        error: Value,
    },
    Interrupted {
        reason: Option<String>,
    },
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct ThreadSummary {
    #[serde(default)]
    pub archived: bool,
    pub session_host: String,
    pub session_id: String,
    pub session_name: String,
    pub execution_host: String,
    pub thread_id: String,
    pub thread_name: String,
    pub provider: Option<String>,
    pub status: Status,
    pub activity: Option<String>,
    pub activity_at: Option<u64>,
    pub pending_request: Option<PendingRequest>,
    pub result_id: Option<Uuid>,
    #[serde(flatten)]
    pub readings: Readings,
}

impl State {
    pub(super) fn supersede_result(&mut self) {
        self.result_id = None;
        if let Some(turn) = self.turns.last_mut() {
            turn.superseded = true;
        }
    }

    pub(super) fn result_text(&self) -> Option<String> {
        let id = self.result_id?;
        self.turns
            .last()?
            .submissions
            .iter()
            .find(|s| s.id == id)
            .map(|s| s.text.clone())
    }

    /// A command worker can ask one question in its final report and then exit.
    pub fn reported_question(&self) -> Option<PendingRequest> {
        let stop = self
            .needs_you
            .as_ref()
            .filter(|s| s.reason == "needs_human")?;
        let turn = self.turns.last()?;
        Some(PendingRequest {
            kind: RequestKind::Question,
            turn_id: turn.id.clone(),
            id: RequestId::Text(turn.id.clone()),
            text: stop.text.clone(),
            approval_choices: ApprovalChoices::default(),
        })
    }

    pub fn summary(&self) -> ThreadSummary {
        let (execution_host, thread_id) =
            self.thread.split_once('/').expect("validated thread key");
        let turn = self.turns.last();
        let pending = turn
            .and_then(|t| t.pending().cloned())
            .or_else(|| self.reported_question());
        let status = if pending.is_some() {
            Status::WaitingForYou
        } else if self.accepted_current_result().is_some() {
            Status::Done
        } else if self.result_id.is_some() {
            Status::ReadyForReview
        } else if let Some(stop) = &self.needs_you {
            match stop.reason.as_str() {
                "worker_failed" => Status::Failed,
                "interrupted" => Status::Interrupted,
                _ => Status::WaitingForYou,
            }
        } else {
            match turn.map(|t| t.outcome.as_ref()) {
                None => Status::Parked,
                Some(None) => Status::Working,
                Some(Some(TurnOutcome::Completed)) => Status::TurnFinished,
                Some(Some(TurnOutcome::Failed { .. })) => Status::Failed,
                Some(Some(TurnOutcome::Interrupted { .. })) => Status::Interrupted,
            }
        };
        ThreadSummary {
            archived: self.archived,
            session_host: self.context.session_host.clone(),
            session_id: self.context.session_id.clone(),
            session_name: self.context.session_name.clone(),
            execution_host: execution_host.into(),
            thread_id: thread_id.into(),
            thread_name: self.context.thread_name.clone(),
            provider: self.provider.clone().or_else(|| {
                self.provider_settings
                    .provider
                    .map(|p| p.label().to_owned())
            }),
            status,
            activity: super::repair::row_activity(self)
                .or_else(|| turn.map(|t| t.activity.clone())),
            activity_at: turn.map(|t| t.activity_at),
            pending_request: pending,
            result_id: self.result_id,
            readings: self.readings.clone(),
        }
    }

    /// Apply an observation to its originating turn. Only that turn can change its requests.
    pub fn apply(&mut self, turn_id: &str, event: ProviderEvent) -> Result<Option<Uuid>> {
        let at = now();
        let index = match self.turns.iter().rposition(|t| t.id == turn_id) {
            Some(i) => i,
            None if matches!(event, ProviderEvent::Started { .. }) => {
                ensure!(!turn_id.is_empty(), "missing turn ID");
                ensure!(
                    self.active.is_none() && self.turns.last().is_none_or(|t| t.outcome.is_some()),
                    "another turn is still open"
                );
                ensure!(
                    self.result_id.is_none() && self.needs_you.is_none(),
                    "thread is waiting for user input"
                );
                self.turns.push(TurnRecord::new(turn_id.into(), at));
                self.turns.len() - 1
            }
            None => return Err(anyhow!("unknown turn {turn_id}")),
        };
        let latest = index + 1 == self.turns.len();
        let current = latest && !self.turns[index].superseded;
        if matches!(event, ProviderEvent::Submitted { .. })
            && let Some(input) = &self.turns[index].input
        {
            ensure!(
                super::repair::may_submit(self, input),
                "wait for a passing retest before submitting"
            );
        }
        let turn = &mut self.turns[index];
        let mut history = None;
        match event {
            ProviderEvent::PeerMessage { key, message } => {
                super::check_text(&key)?;
                if let Some((previous, id)) = turn.peer_calls.get(&key) {
                    ensure!(
                        previous == &message,
                        "peer call ID already used for a different message"
                    );
                    return Ok(Some(*id));
                }
                ensure!(
                    current && turn.outcome.is_none(),
                    "the sending turn is no longer current"
                );
                let claim = self
                    .active
                    .as_ref()
                    .filter(|t| t.id == turn_id)
                    .ok_or_else(|| anyhow!("the sending turn is no longer active"))?;
                let msg = self.prepare_peer_message(
                    claim,
                    &PeerMessage::Directed(message.clone()),
                    false,
                )?;
                let id = Uuid::parse_str(&msg.message.id)?;
                if self.queue_peer_message(msg) {
                    self.turns[index].peer_calls.insert(key, (message, id));
                    return Ok(Some(id));
                }
                return Ok(None);
            }
            // A submission or usage reading can arrive after the final text.
            ProviderEvent::Submitted { key, text } => {
                let (id, fresh) = turn.submit(key, text)?;
                if fresh {
                    self.history.push(Event::for_turn(
                        turn_id,
                        "result_submitted",
                        id.to_string(),
                        at,
                    ));
                    if current && matches!(turn.outcome, None | Some(TurnOutcome::Completed)) {
                        turn.transition_activity("Ready for review", at);
                        self.result_id = Some(id);
                        self.finish_submission();
                    }
                }
                return Ok(Some(id));
            }
            ProviderEvent::Readings(patch) => {
                if current {
                    self.readings.update(patch)?;
                }
                return Ok(None);
            }
            ProviderEvent::CommandActivity { command, status } => {
                // Only the short label goes to the composer and teammates.
                let label = format!("Shell command ({status})");
                if turn.outcome.is_none() {
                    turn.activity(&label, at);
                } else if current {
                    return Ok(None);
                }
                let mut event = Event::for_turn(turn_id, "activity", label, at);
                event.command = Some(command);
                self.history.push(event);
            }
            event if turn.outcome.is_some() => {
                if !current {
                    match event {
                        ProviderEvent::TextDelta { text } => {
                            turn.reply.push_str(&text);
                            self.history
                                .push(Event::for_turn(turn_id, "agent_delta", text, at));
                        }
                        ProviderEvent::Activity { text } => self
                            .history
                            .push(Event::for_turn(turn_id, "activity", text, at)),
                        _ => {}
                    }
                }
                return Ok(None);
            }
            ProviderEvent::Started {
                provider,
                provider_thread_id,
            } => {
                if current || self.active.as_ref().is_some_and(|t| t.id == turn_id) {
                    if let Some(provider) = provider {
                        self.provider = Some(provider);
                    }
                    if let Some(id) = provider_thread_id {
                        self.provider_thread_id = Some(id);
                    }
                }
            }
            ProviderEvent::TextDelta { text } => {
                turn.reply.push_str(&text);
                turn.activity("Replying", at);
                history = Some(("agent_delta", text));
            }
            ProviderEvent::Activity { text } => {
                turn.activity(&text, at);
                history = Some(("activity", text));
            }
            ProviderEvent::Request {
                id,
                kind,
                text,
                approval_choices,
            } => {
                if turn.open_request(id, kind, &text, approval_choices)? {
                    turn.transition_activity(&text, at);
                    history = Some(("request", text));
                }
            }
            ProviderEvent::RequestResolved { id, reply } => {
                let decision = turn
                    .requests
                    .iter_mut()
                    .find(|r| r.request.id == id)
                    .ok_or_else(|| anyhow!("unknown request for turn {turn_id}"))?;
                if decision.state == RequestState::Open {
                    decision.state = RequestState::Resolved;
                    turn.activity_revision += 1;
                    turn.activity_at = at;
                    if let Some(reply) = reply {
                        let (kind, text) = match reply {
                            ReplyAction::Answer { text } => ("question_answered", text),
                            ReplyAction::Approve => (
                                "permission_allowed",
                                "You allowed this request once.".into(),
                            ),
                            ReplyAction::Decline => {
                                ("permission_declined", "You declined this request.".into())
                            }
                        };
                        let mut event = Event::for_turn(turn_id, kind, text, at);
                        event.request_id = Some(id);
                        self.history.push(event);
                    }
                }
            }
            ProviderEvent::Completed => {
                let label = if current && self.result_id.is_some() {
                    "Ready for review"
                } else {
                    "Turn finished"
                };
                turn.transition_activity(label, at);
                turn.close(TurnOutcome::Completed);
            }
            ProviderEvent::Failed { error } => {
                let message = failure_message(&error);
                turn.transition_activity(&message, at);
                turn.close(TurnOutcome::Failed { error });
                history = Some(("worker_failed", message));
            }
            ProviderEvent::Interrupted { reason } => {
                let message = reason.as_deref().unwrap_or("Turn interrupted").to_owned();
                turn.transition_activity(&message, at);
                turn.close(TurnOutcome::Interrupted { reason });
                history = Some(("interrupted", message));
            }
        }
        if turn.outcome.is_some() && !turn.reply.is_empty() {
            self.history
                .push(Event::for_turn(turn_id, "agent", turn.reply.clone(), at));
        }
        if let Some((kind, text)) = history {
            // Keep a published result available when the worker exits or the orb restarts.
            // A replaced goal can supersede this record while its provider is still
            // doing work. Its crash or interruption still requires a human decision.
            if latest && self.result_id.is_none() && matches!(kind, "worker_failed" | "interrupted")
            {
                self.waiting_for_peer = false;
                self.needs_you = Some(super::Stop {
                    reason: kind.into(),
                    text: text.clone(),
                });
            }
            self.history.push(Event::for_turn(turn_id, kind, text, at));
        }
        Ok(None)
    }

    /// Prototype files kept the conversation as a chronological event log.
    pub fn import_turn_history(&mut self) {
        for event in &self.history {
            match event.kind.as_str() {
                "user_turn" | "peer_turn" | "scheduled_turn" => {
                    self.turns
                        .push(TurnRecord::new(Uuid::new_v4().to_string(), event.at));
                }
                "agent" | "worker_failed" | "interrupted" => {
                    if let Some(turn) = self.turns.last_mut() {
                        turn.activity(&event.text, event.at);
                        turn.outcome = Some(match event.kind.as_str() {
                            "worker_failed" => TurnOutcome::Failed {
                                error: Value::String(event.text.clone()),
                            },
                            "interrupted" => TurnOutcome::Interrupted {
                                reason: Some(event.text.clone()),
                            },
                            _ => {
                                turn.reply = event.text.clone();
                                TurnOutcome::Completed
                            }
                        });
                    }
                }
                _ => {}
            }
        }
        if let Some(active) = &self.active {
            if let Some(turn) = self.turns.last_mut().filter(|t| t.outcome.is_none()) {
                turn.id.clone_from(&active.id);
                turn.input = Some(active.input.clone());
                turn.pilot_id = active.pilot_id;
            } else {
                self.turns.push(TurnRecord::for_worker(active, now()));
            }
        }
        if let Some(stop) = &self.needs_you
            && stop.reason == "goal_reported"
            && let Some(turn) = self.turns.last_mut()
        {
            let id = Uuid::new_v4();
            turn.submissions.push(Submission {
                key: "worker-report".into(),
                id,
                text: stop.text.clone(),
                findings: Vec::new(),
            });
            self.result_id = Some(id);
        }
    }
}
