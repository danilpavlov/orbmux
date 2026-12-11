use super::{Input, MAX_PEER_HOPS, Message, State, check_text, review::FindingOutcome};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::PathBuf};
use uuid::Uuid;

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GitRevision {
    pub repository: String,
    #[serde(rename = "ref")]
    pub reference: String,
    pub commit: String,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum TestRevision {
    Git(GitRevision),
    Shared,
    Build {
        #[serde(default)]
        version: String,
        #[serde(default)]
        artifact: String,
    },
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum Artifact {
    /// A path in the tested checkout, or in a separately pinned data repository.
    File {
        path: PathBuf,
        revision: Option<GitRevision>,
    },
    Attachment {
        base64: String,
    },
}

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TestSpec {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revision: Option<TestRevision>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub check: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub setup: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub expected: String,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub artifacts: BTreeMap<String, Artifact>,
}

impl TestSpec {
    fn supplement(&mut self, update: &Self) -> Result<()> {
        if let Some(revision) = &update.revision {
            if let Some(previous) = &self.revision {
                let same = match (previous, revision) {
                    (TestRevision::Git(a), TestRevision::Git(b)) => {
                        a.commit.trim().is_empty() || a.commit.eq_ignore_ascii_case(&b.commit)
                    }
                    (
                        TestRevision::Build { version: a, .. },
                        TestRevision::Build { version: b, .. },
                    ) => a.trim().is_empty() || a == b,
                    (TestRevision::Shared, _) => true, // A remote tester can ask for a published revision.
                    _ => previous == revision,
                };
                ensure!(same, "a different revision needs a new test attempt");
            }
            self.revision = Some(revision.clone());
        }
        for (saved, supplied) in [
            (&mut self.check, &update.check),
            (&mut self.expected, &update.expected),
        ] {
            if !supplied.is_empty() {
                ensure!(
                    saved.trim().is_empty() || saved == supplied,
                    "a different check or expectation needs a new attempt"
                );
                saved.clone_from(supplied);
            }
        }
        if !update.setup.is_empty() {
            self.setup.clone_from(&update.setup);
        }
        self.artifacts.extend(update.artifacts.clone());
        Ok(())
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TestReport {
    pub tested: String,
    pub checks: Vec<String>,
    pub outcome: FindingOutcome,
    #[serde(default)]
    pub output: String,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum TestAction {
    Request(TestSpec),
    NeedsInput { missing: String },
    Supply(TestSpec),
    Report(TestReport),
}

impl TestAction {
    pub fn starts_test(&self) -> bool {
        matches!(self, Self::Request(_) | Self::Supply(_))
    }

    pub(super) fn can_run_at(&self, hops: u8) -> bool {
        hops < MAX_PEER_HOPS
            || (hops == MAX_PEER_HOPS
                && matches!(self,
            Self::Report(report) if report.outcome == FindingOutcome::Passed))
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestMessage {
    pub request_id: Uuid,
    pub attempt_id: Uuid,
    #[serde(flatten)]
    pub action: TestAction,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScopedTest {
    pub session: String,
    /// Set by the requesting orb for an explicit operator-initiated replacement.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supersedes: Option<Uuid>,
    /// The failed attempt that authorized this automatic retest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_of: Option<Uuid>,
    #[serde(flatten)]
    pub message: TestMessage,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct TestAttempt {
    /// Reconstructed predecessor of a replacement found in a version-five outbox.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub legacy_predecessor: Option<Uuid>,
    /// Version five restarted the hop count when a person supplied a missing fixture.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    legacy_supply: bool,
    /// Reserved on the requesting orb when this attempt first fails.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repair_attempt_id: Option<Uuid>,
    pub request_id: Uuid,
    pub session: String,
    pub requester: String,
    pub tester: String,
    pub spec: TestSpec,
    pub missing: Option<String>,
    /// The execution orb records the actual target before handing it to the provider.
    pub tested: Option<String>,
    pub report: Option<TestReport>,
    /// Depth of the last committed message, including sends already acknowledged by the peer.
    #[serde(default)]
    pub last_hops: u8,
}

impl ScopedTest {
    pub(super) fn effective_hops(&self, state: &State, hops: u8) -> u8 {
        let legacy_depth = matches!(
            (&self.message.action, hops),
            (TestAction::Supply(_), 1) | (TestAction::Report(_) | TestAction::NeedsInput { .. }, 2)
        );
        if legacy_depth
            && let Some(a) = state.test_attempts.get(&self.message.attempt_id)
            && a.legacy_supply
        {
            return hops.max(a.last_hops.saturating_add(1));
        }
        hops
    }

    pub(super) fn previous_hops(&self, state: &State) -> u8 {
        let previous = match self.message.action {
            TestAction::Request(_) if self.supersedes.is_some() => return 0,
            TestAction::Request(_) => super::repair::head(state, self.message.request_id),
            _ => Some(self.message.attempt_id),
        };
        previous
            .and_then(|id| state.test_attempts.get(&id))
            .map_or(0, |a| a.last_hops)
    }

    pub fn summary(&self) -> String {
        let detail = match &self.message.action {
            TestAction::Request(spec) => format!(
                "Test requested · {}\nExpected: {}",
                spec.check, spec.expected
            ),
            TestAction::NeedsInput { missing } => format!("Test needs input · {missing}"),
            TestAction::Supply(_) => "Test inputs supplied".into(),
            TestAction::Report(r) => format!(
                "Test {} · {}\n{}\n{}",
                r.outcome.label(),
                r.tested,
                r.checks.join(", "),
                r.output
            ),
        };
        format!(
            "{detail}\nRequest {} · attempt {}",
            self.message.request_id, self.message.attempt_id
        )
    }

    /// Validate the transition before committing it with the delivery or its receipt.
    pub fn transition(&self, state: &State, from: &str, to: &str, hops: u8) -> Result<TestAttempt> {
        ensure!(
            self.session == state.feature_key() && from != to,
            "test is outside this feature"
        );
        ensure!(
            serde_json::to_vec(self)?.len() <= 96 * 1024,
            "test message is too large"
        );
        let m = &self.message;
        let hops = self.effective_hops(state, hops);
        ensure!(
            hops > self.previous_hops(state),
            "test delivery reset its peer reply depth"
        );
        let previous = state.test_attempts.get(&m.attempt_id);
        if let TestAction::Request(spec) = &m.action {
            ensure!(previous.is_none(), "test attempt already exists");
            if let Some(original) = state
                .test_attempts
                .values()
                .find(|a| a.request_id == m.request_id)
            {
                ensure!(
                    original.requester == from
                        && original.tester == to
                        && original.session == self.session,
                    "request belongs to different teammates"
                );
            }
            return Ok(TestAttempt {
                legacy_predecessor: None,
                legacy_supply: false,
                repair_attempt_id: None,
                request_id: m.request_id,
                session: self.session.clone(),
                requester: from.into(),
                tester: to.into(),
                spec: spec.clone(),
                missing: None,
                tested: None,
                report: None,
                last_hops: hops,
            });
        }
        let mut attempt = previous.context("unknown test attempt")?.clone();
        ensure!(
            attempt.request_id == m.request_id && attempt.session == self.session,
            "test request or session does not match"
        );
        ensure!(attempt.report.is_none(), "test attempt already reported");
        let supplying = matches!(m.action, TestAction::Supply(_));
        let endpoints = if supplying { (to, from) } else { (from, to) };
        ensure!(
            endpoints == (&attempt.tester, &attempt.requester),
            "wrong participants for this test reply"
        );
        match &m.action {
            TestAction::NeedsInput { missing } => {
                check_text(missing)?;
                ensure!(
                    attempt.missing.is_none(),
                    "test is already waiting for inputs"
                );
                attempt.missing = Some(missing.clone());
                attempt.tested = None;
            }
            TestAction::Supply(update) => {
                ensure!(
                    attempt.missing.take().is_some(),
                    "test has not requested more input"
                );
                attempt.spec.supplement(update)?;
            }
            TestAction::Report(report) => {
                ensure!(attempt.missing.is_none(), "test still needs inputs");
                check_text(&report.tested)?;
                ensure!(
                    !report.checks.is_empty(),
                    "report must identify the checks run"
                );
                for check in &report.checks {
                    check_text(check)?;
                }
                if report.outcome == FindingOutcome::Failed {
                    check_text(&report.output)?;
                }
                let target = match &attempt.spec.revision {
                    Some(TestRevision::Git(git)) => Some(&git.commit),
                    Some(TestRevision::Build { version, .. }) => Some(version),
                    _ => None,
                };
                ensure!(
                    target.is_none_or(|t| t == &report.tested),
                    "report is for a different test target"
                );
                if from == state.thread {
                    ensure!(
                        attempt.tested.as_ref() == Some(&report.tested),
                        "this target has not been prepared for testing"
                    );
                }
                attempt.tested = Some(report.tested.clone());
                attempt.report = Some(report.clone());
            }
            TestAction::Request(_) => unreachable!(),
        }
        attempt.legacy_supply = false;
        attempt.last_hops = hops.min(MAX_PEER_HOPS);
        Ok(attempt)
    }
}

fn legacy_test_summary(text: &str) -> Option<(&str, Uuid, Uuid)> {
    let (detail, ids) = text.rsplit_once("\nRequest ")?;
    let (request, attempt) = ids.split_once(" · attempt ")?;
    Some((detail, request.parse().ok()?, attempt.parse().ok()?))
}

impl State {
    /// Version five retained every incoming test and each unacknowledged send.
    /// For an acknowledged command-worker send, the canonical summary and
    /// originating turn in history are its surviving identity and depth.
    pub fn migrate_test_attempts(&mut self) {
        if self.test_attempts.is_empty() {
            return;
        }
        let mut messages = BTreeMap::new();
        for msg in self
            .peer_receipts
            .values()
            .map(|r| &r.message)
            .chain(&self.outbox)
        {
            if let Some(test) = &msg.test
                && let Some(attempt) = self.test_attempts.get_mut(&test.message.attempt_id)
                && attempt.request_id == test.message.request_id
            {
                attempt.last_hops = attempt.last_hops.max(msg.hops);
                messages.insert(&msg.id, msg);
            }
        }
        let turns: BTreeMap<_, _> = self.turns.iter().map(|turn| (&turn.id, turn)).collect();
        let mut requests = BTreeMap::new();
        let mut failures = Vec::new();
        let mut depths = BTreeMap::<Uuid, u8>::new();
        let mut input_depths = BTreeMap::new();
        let goal = self.latest_pilot().map(|p| p.id);
        for (index, event) in self.history.iter().enumerate() {
            let Some(peer) = &event.peer else { continue };
            if !matches!(event.kind.as_str(), "peer_sent" | "peer_received") {
                continue;
            }
            let Some((detail, request, id)) = legacy_test_summary(&event.text) else {
                continue;
            };
            let Some(attempt) = self.test_attempts.get_mut(&id) else {
                continue;
            };
            if attempt.request_id != request || peer.kind.is_some() {
                continue;
            }
            let (raw_hops, participant_goal) = if let Some(msg) = messages.get(&peer.id) {
                if msg.test.as_ref().is_none_or(|t| t.message.attempt_id != id) {
                    continue;
                }
                let goal = if event.kind == "peer_sent" {
                    msg.goals.sender
                } else {
                    msg.goals.recipient
                };
                (Some(msg.hops), goal)
            } else {
                if event.kind != "peer_sent"
                    || (peer.address != attempt.requester && peer.address != attempt.tester)
                {
                    continue;
                }
                let turn = event.turn_id.as_ref().and_then(|id| turns.get(id));
                let hops = turn
                    .and_then(|t| t.input.as_ref())
                    .map(|i| i.hops.saturating_add(1));
                (hops, turn.and_then(|t| t.pilot_id))
            };
            // Old manual supplies could restart a conversation at hop one.
            // Rebuild its actual depth from the ordered transitions of this attempt.
            let depth = depths.entry(id).or_default();
            *depth = depth.saturating_add(1).max(raw_hops.unwrap_or(0));
            attempt.last_hops = attempt.last_hops.max(*depth).min(MAX_PEER_HOPS);
            if event.kind == "peer_received" {
                input_depths.insert(&peer.id, *depth);
            } else if detail == "Test inputs supplied" && raw_hops == Some(1) {
                attempt.legacy_supply = attempt.report.is_none() && attempt.missing.is_none();
            }
            if detail.starts_with("Test requested · ") {
                requests.entry(id).or_insert(index);
            }
            if detail.starts_with("Test Failed · ")
                && (participant_goal.is_none() || participant_goal == goal)
            {
                failures.push(id);
            }
        }
        let mut by_request = BTreeMap::<_, Vec<_>>::new();
        for (id, attempt) in &mut self.test_attempts {
            attempt.legacy_supply |= attempt.tester == self.thread && attempt.missing.is_some();
            by_request.entry(attempt.request_id).or_default().push(*id);
        }
        for (request, mut attempts) in by_request {
            if attempts.len() == 1 || attempts.iter().all(|id| requests.contains_key(id)) {
                attempts.sort_by_key(|id| requests.get(id));
                self.current_test_attempts
                    .insert(request, *attempts.last().unwrap());
                for pair in attempts.windows(2) {
                    let id = pair[1];
                    if self
                        .outbox
                        .iter()
                        .filter_map(|msg| msg.test.as_ref())
                        .any(|test| {
                            test.message.attempt_id == id
                                && matches!(test.message.action, TestAction::Request(_))
                        })
                    {
                        self.test_attempts.get_mut(&id).unwrap().legacy_predecessor = Some(pair[0]);
                    }
                }
            }
        }
        self.latest_test_failure = failures.into_iter().rev().find(|id| {
            let attempt = &self.test_attempts[id];
            self.current_test_attempts.get(&attempt.request_id) == Some(id)
                && attempt
                    .report
                    .as_ref()
                    .is_some_and(|r| r.outcome == FindingOutcome::Failed)
        });
        let mut limited = false;
        self.inbox.retain_mut(|input| {
            let Some(origin) = input.message_id.as_ref().or(input.test_origin.as_ref()) else {
                return true;
            };
            let Some(test) = messages.get(origin).and_then(|m| m.test.as_ref()) else {
                return true;
            };
            if let Some(depth) = input_depths.get(origin) {
                input.hops = input.hops.max(*depth);
            }
            let exhausted = self.current_test_attempts.get(&test.message.request_id)
                == Some(&test.message.attempt_id)
                && !test.message.action.can_run_at(input.hops);
            limited |=
                exhausted && (input.goals.recipient.is_none() || input.goals.recipient == goal);
            !exhausted
        });
        if limited && self.needs_you.is_none() && self.result_id.is_none() {
            self.stop(
                "reply_limit",
                "Peer reply limit reached. Review the exchange.".into(),
            );
        }
    }

    pub fn feature_key(&self) -> String {
        format!("{}/{}", self.context.session_host, self.context.session_id)
    }

    pub(super) fn test_input_hops(&self, msg: &Message) -> u8 {
        msg.test
            .as_ref()
            .and_then(|t| self.test_attempts.get(&t.message.attempt_id))
            .map_or(msg.hops, |a| a.last_hops.max(msg.hops))
    }

    pub(crate) fn test_delivery(&self, input: &Input) -> Option<&Message> {
        let id = input.message_id.as_ref().or(input.test_origin.as_ref())?;
        let message = &self.peer_receipts.get(id)?.message;
        message.test.is_some().then_some(message)
    }

    pub fn input_test(&self, input: &Input) -> Option<&ScopedTest> {
        self.test_delivery(input)?.test.as_ref()
    }

    pub(super) fn pending_test_question(&self) -> Option<&Message> {
        if self.needs_you.as_ref()?.reason != "needs_human" {
            return None;
        }
        let message = self.test_delivery(self.turns.last()?.input.as_ref()?)?;
        let test = message.test.as_ref()?;
        let attempt = self.test_attempts.get(&test.message.attempt_id)?;
        let awaiting_work = match &test.message.action {
            TestAction::Request(_) | TestAction::Supply(_) => {
                attempt.missing.is_none() && attempt.report.is_none()
            }
            TestAction::Report(report) => {
                report.outcome == FindingOutcome::Failed && attempt.repair_attempt_id.is_some()
            }
            TestAction::NeedsInput { .. } => false,
        };
        (awaiting_work
            && test.session == self.feature_key()
            && super::repair::current(self, &test.message))
        .then_some(message)
    }
}
