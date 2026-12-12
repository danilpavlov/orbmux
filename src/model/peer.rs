use super::teammate_test::{ScopedTest, TestAction, TestAttempt, TestMessage};
use super::{Event, MAX_PEER_HOPS, Message, PeerGoals, Source, State, Turn, check_text, now};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PeerKind {
    Question,
    Finding,
}

impl PeerKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Question => "Question",
            Self::Finding => "Finding",
        }
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum DirectedMessage {
    Paired {
        to: String,
        kind: PeerKind,
        text: String,
    },
    Test {
        to: String,
        test: TestMessage,
    },
}

#[derive(Clone, Deserialize)]
#[serde(untagged)]
pub enum PeerMessage {
    Text(String),
    Directed(DirectedMessage),
}

impl From<&str> for PeerMessage {
    fn from(text: &str) -> Self {
        Self::Text(text.into())
    }
}

pub(super) struct PreparedMessage {
    pub message: Message,
    attempt: Option<TestAttempt>,
}

/// A revoked grant retains its revision to fence delayed updates and queued messages.
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairGrant {
    pub revision: u64,
    pub token: Option<Uuid>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct PeerAttribution {
    pub id: String,
    pub address: String,
    pub kind: Option<PeerKind>,
}

impl Event {
    pub(super) fn delivery(msg: &Message, incoming: bool, turn_id: Option<String>) -> Self {
        let (kind, address) = if incoming {
            ("peer_received", &msg.from)
        } else {
            ("peer_sent", &msg.to)
        };
        let peer =
            (msg.kind.is_some() || msg.pair_revision.is_some() || msg.test.is_some()).then(|| {
                PeerAttribution {
                    id: msg.id.clone(),
                    address: address.clone(),
                    kind: msg.kind,
                }
            });
        let text = if peer.is_some() {
            msg.text.clone()
        } else {
            format!("{address} [{}] {}", msg.id, msg.text)
        };
        Self {
            at: now(),
            kind: kind.into(),
            turn_id,
            peer,
            text,
            command: None,
            request_id: None,
        }
    }
}

impl State {
    pub fn prune_teammate_status(&mut self) -> bool {
        let previous = self.teammate_status.len();
        let session = format!("{}/{}", self.context.session_host, self.context.session_id);
        let peers = self.peers();
        self.teammate_status
            .retain(|sender, report| report.sender_session == session || peers.contains(sender));
        self.teammate_status.len() != previous
    }

    pub fn is_paired(&self, other: &str) -> bool {
        self.pair_grants.get(other).map_or_else(
            || self.peer.as_deref() == Some(other),
            |grant| grant.token.is_some(),
        )
    }

    pub fn peers(&self) -> Vec<String> {
        let mut peers: Vec<_> = self
            .pair_grants
            .iter()
            .filter(|(_, grant)| grant.token.is_some())
            .map(|(key, _)| key.clone())
            .collect();
        if let Some(peer) = &self.peer
            && !self.pair_grants.contains_key(peer)
        {
            peers.push(peer.clone());
            peers.sort();
        }
        peers
    }

    pub fn pair_revision(&self, other: &str) -> Option<u64> {
        self.pair_grants.get(other).map(|g| g.revision)
    }

    pub fn permits_peer_revision(&self, other: &str, revision: Option<u64>) -> bool {
        let grant = self.pair_grants.get(other);
        match revision {
            Some(revision) => grant.is_some_and(|g| g.token.is_some() && g.revision == revision),
            // Confirming an existing configured pair preserves its original
            // credential and backlog. Its first revocation retires both.
            None => {
                self.peer.as_deref() == Some(other)
                    && grant.is_none_or(|g| g.revision == 1 && g.token.is_some())
            }
        }
    }

    pub(super) fn prepare_peer_message(
        &self,
        turn: &Turn,
        content: &PeerMessage,
        question: bool,
    ) -> Result<PreparedMessage> {
        let retry_of = super::repair::retry_predecessor(self, turn);
        ensure!(
            retry_of.is_none()
                || matches!(content, PeerMessage::Directed(DirectedMessage::Test { .. })),
            "publish the repair to the original tester"
        );
        let sender = if turn.input.test_origin.is_some() {
            self.test_delivery(&turn.input).map(|m| &m.from)
        } else if turn.input.source == Source::Peer {
            turn.input.from.as_ref().or(self.peer.as_ref())
        } else {
            None
        };
        let (to, kind, text, test) = match content {
            PeerMessage::Directed(DirectedMessage::Test { to, test }) => {
                if self.input_test(&turn.input).is_some() {
                    ensure!(
                        self.needs_you.is_none()
                            && self.turns.last().is_none_or(|t| t.pending().is_none()),
                        "resolve the pending decision before sending test work"
                    );
                }
                if matches!(
                    test.action,
                    TestAction::NeedsInput { .. } | TestAction::Report(_)
                ) {
                    ensure!(
                        self.input_test(&turn.input)
                            .is_some_and(|input| input.message.attempt_id == test.attempt_id
                                && input.message.action.starts_test()),
                        "this turn does not own the requested test"
                    );
                }
                let mut scoped = ScopedTest {
                    session: self.feature_key(),
                    supersedes: super::repair::manual_predecessor(self, turn, test),
                    retry_of,
                    message: test.clone(),
                };
                if turn.input.hops.max(scoped.previous_hops(self)) < MAX_PEER_HOPS {
                    scoped.message = super::repair::outgoing(self, turn, to, test)?;
                }
                (to.clone(), None, scoped.summary(), Some(scoped))
            }
            PeerMessage::Directed(DirectedMessage::Paired { to, kind, text }) => {
                (to.clone(), Some(*kind), text.clone(), None)
            }
            PeerMessage::Text(text) => {
                let to = if let Some(from) = sender {
                    from.clone()
                } else {
                    let peers = self.peers();
                    ensure!(peers.len() <= 1, "choose a paired thread by its address");
                    peers
                        .into_iter()
                        .next()
                        .context("this thread has no paired agent")?
                };
                let kind = self.pair_revision(&to).map(|_| {
                    if question || sender.is_none() {
                        PeerKind::Question
                    } else {
                        PeerKind::Finding
                    }
                });
                (to, kind, text.clone(), None)
            }
        };
        check_text(&text)?;
        let reply = sender == Some(&to);
        let revision = if test.is_some() {
            None
        } else {
            ensure!(
                self.is_paired(&to),
                "{to} is not paired with {}",
                self.thread
            );
            ensure!(
                !reply || self.permits_peer_revision(&to, turn.input.pair_revision),
                "the original pairing has changed"
            );
            self.pair_revision(&to)
        };
        let previous_hops = test.as_ref().map_or(0, |test| test.previous_hops(self));
        let hops = turn.input.hops.max(previous_hops).saturating_add(1);
        let attempt = test
            .as_ref()
            .filter(|_| hops <= MAX_PEER_HOPS)
            .map(|test| test.transition(self, &self.thread, &to, hops))
            .transpose()?;
        let message = Message {
            id: Uuid::new_v4().to_string(),
            from: self.thread.clone(),
            to,
            kind,
            text,
            test,
            pair_revision: revision,
            hops,
            goals: PeerGoals {
                sender: turn.pilot_id,
                recipient: if reply { turn.input.goals.sender } else { None },
            },
        };
        Ok(PreparedMessage { message, attempt })
    }

    pub(super) fn queue_peer_message(&mut self, prepared: PreparedMessage) -> bool {
        let msg = prepared.message;
        if msg.hops > MAX_PEER_HOPS {
            self.stop(
                "reply_limit",
                "Peer reply limit reached. Review the exchange.".into(),
            );
            return false;
        }
        if let (Some(test), Some(attempt)) = (&msg.test, prepared.attempt) {
            if test.supersedes.is_none() && super::repair::unchanged_target(self, &test.message) {
                self.stop(
                    "no_progress",
                    "The repair did not provide a new test target.".into(),
                );
                return false;
            }
            super::repair::record_attempt(self, &msg, attempt);
        }
        self.history.push(Event::delivery(
            &msg,
            false,
            self.active.as_ref().map(|t| t.id.clone()),
        ));
        self.outbox.push_back(msg);
        true
    }
}
