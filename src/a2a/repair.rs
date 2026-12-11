//! A failed test delivery owns one repair turn. Its receipt, successor ID and
//! inbox entry are committed by the same store edit. Publishing the successor
//! similarly advances the request together with its outbox entry.
use super::{
    Input, MAX_PEER_HOPS, Message, Source, State, Turn,
    review::FindingOutcome,
    teammate_test::{ScopedTest, TestAction, TestAttempt, TestMessage, TestRevision, TestSpec},
};
use anyhow::{Context, Result, ensure};
use uuid::Uuid;

pub(super) fn head(state: &State, request: Uuid) -> Option<Uuid> {
    state.current_test_attempts.get(&request).copied()
}

pub fn current(state: &State, test: &TestMessage) -> bool {
    head(state, test.request_id) == Some(test.attempt_id)
}

fn failed(attempt: &TestAttempt) -> bool {
    attempt
        .report
        .as_ref()
        .is_some_and(|r| r.outcome == FindingOutcome::Failed)
}

fn failed_input<'a>(state: &'a State, turn: &Turn) -> Option<(&'a TestMessage, &'a TestAttempt)> {
    let message = &state.input_test(&turn.input)?.message;
    if !matches!(&message.action, TestAction::Report(r) if r.outcome == FindingOutcome::Failed) {
        return None;
    }
    let attempt = state.test_attempts.get(&message.attempt_id)?;
    (attempt.requester == state.thread).then_some((message, attempt))
}

pub fn retry_predecessor(state: &State, turn: &Turn) -> Option<Uuid> {
    failed_input(state, turn).map(|(failure, _)| failure.attempt_id)
}

/// A queued failure from a pre-repair catalog is already durable. Assign its
/// successor in the same transaction that claims it; consumed deliveries never
/// reach this path on restart.
pub fn reserve_legacy(state: &mut State, turn: &Turn) {
    if let Some((test, attempt)) = failed_input(state, turn)
        && current(state, test)
        && attempt.repair_attempt_id.is_none()
        && turn.input.hops < MAX_PEER_HOPS
    {
        let id = test.attempt_id;
        let attempt = state.test_attempts.get_mut(&id).expect("observed failure");
        attempt.repair_attempt_id = Some(Uuid::new_v4());
        attempt.last_hops = attempt.last_hops.max(turn.input.hops);
        state.latest_test_failure = Some(id);
    }
}

pub fn manual_predecessor(state: &State, turn: &Turn, test: &TestMessage) -> Option<Uuid> {
    if turn.input.source == Source::User
        && turn.input.test_origin.is_none()
        && matches!(test.action, TestAction::Request(_))
    {
        head(state, test.request_id)
    } else {
        None
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Delivery {
    Work,
    /// A late observation can fill an older attempt without launching a turn.
    Evidence,
    /// Bind this transport ID to the already-recorded observation.
    Replay,
    ReplyLimit,
}

fn validate_request(state: &State, scoped: &ScopedTest, spec: &TestSpec) -> Result<()> {
    let request = scoped.message.request_id;
    match (scoped.supersedes, scoped.retry_of) {
        (None, None) => ensure!(
            !state
                .test_attempts
                .values()
                .any(|a| a.request_id == request),
            "an existing request must name the attempt it replaces"
        ),
        (Some(previous), None) => ensure!(
            head(state, request) == Some(previous),
            "test replacement is for a superseded attempt"
        ),
        (None, Some(previous)) => {
            ensure!(
                head(state, request) == Some(previous),
                "retest must name the current failed attempt"
            );
            let prior = state
                .test_attempts
                .get(&previous)
                .context("missing failed attempt")?;
            ensure!(failed(prior), "only a failed test can be retried");
            ensure!(
                prior.spec.check == spec.check
                    && prior.spec.expected == spec.expected
                    && prior.spec.setup == spec.setup
                    && prior
                        .spec
                        .artifacts
                        .keys()
                        .all(|key| spec.artifacts.contains_key(key)),
                "retest must keep the original check, setup, expectation and required artifacts"
            );
            ensure!(
                !same_target(prior, spec),
                "retest needs a revised commit or build"
            );
        }
        (Some(_), Some(_)) => anyhow::bail!("test request has conflicting predecessors"),
    }
    Ok(())
}

/// Classify under the receiving orb's store lock, before updating any records.
/// The ordinary test transition validates the payload of every fresh observation.
pub fn incoming(state: &State, msg: &Message) -> Result<Delivery> {
    let Some(scoped) = &msg.test else {
        return Ok(Delivery::Work);
    };
    let test = &scoped.message;
    let previous = state.test_attempts.get(&test.attempt_id);
    let already_recorded = match test.action {
        TestAction::Request(_) => previous.is_some(),
        TestAction::Report(_) => previous.is_some_and(|a| a.report.is_some()),
        _ => false,
    };
    if already_recorded
        && let Some(saved) = state.peer_receipts.values().find(|r| {
            r.message.from == msg.from && r.message.to == msg.to && r.message.test == msg.test
        })
    {
        ensure!(
            saved.message.hops == msg.hops && saved.message.goals == msg.goals,
            "replayed test has different peer depth or goal attribution"
        );
        return Ok(Delivery::Replay);
    }

    if let TestAction::Request(spec) = &test.action {
        validate_request(state, scoped, spec)?;
    } else {
        ensure!(
            scoped.supersedes.is_none() && scoped.retry_of.is_none(),
            "only requests may supersede a test"
        );
        if !current(state, test) {
            return Ok(Delivery::Evidence);
        }
    }

    if !current_goal(state, msg) {
        return Ok(Delivery::Evidence);
    }
    let depth = scoped.effective_hops(state, msg.hops);
    if !test.action.can_run_at(depth) {
        return Ok(Delivery::ReplyLimit);
    }
    Ok(Delivery::Work)
}

fn current_goal(state: &State, msg: &Message) -> bool {
    msg.to != state.thread
        || msg.goals.recipient.is_none()
        || msg.goals.recipient == state.latest_pilot().map(|pilot| pilot.id)
}

pub fn record_attempt(state: &mut State, msg: &Message, mut attempt: TestAttempt) {
    let scoped = msg.test.as_ref().expect("committing a test attempt");
    let test = &scoped.message;
    if !current_goal(state, msg) {
        state.test_attempts.insert(test.attempt_id, attempt);
        return;
    }
    let shows_this_request = state
        .latest_test_failure
        .and_then(|id| state.test_attempts.get(&id))
        .is_some_and(|a| a.request_id == test.request_id);
    if matches!(test.action, TestAction::Request(_)) {
        if let Some(previous) = scoped
            .retry_of
            .and_then(|id| state.test_attempts.get_mut(&id))
        {
            previous.repair_attempt_id = Some(test.attempt_id);
        } else if scoped.supersedes.is_some() && shows_this_request {
            state.latest_test_failure = None;
        }
        state
            .current_test_attempts
            .insert(test.request_id, test.attempt_id);
    }
    if current(state, test)
        && let TestAction::Report(report) = &test.action
    {
        if report.outcome == FindingOutcome::Failed {
            state.latest_test_failure = Some(test.attempt_id);
            if attempt.requester == state.thread && attempt.last_hops < MAX_PEER_HOPS {
                attempt.repair_attempt_id = Some(Uuid::new_v4());
            }
        } else if shows_this_request {
            state.latest_test_failure = None;
        }
    }
    if current(state, test)
        && !test.action.can_run_at(attempt.last_hops)
        && state.needs_you.is_none()
        && state.result_id.is_none()
    {
        state.stop(
            "reply_limit",
            "Peer reply limit reached. Review the test exchange.".into(),
        );
    }
    state.test_attempts.insert(test.attempt_id, attempt);
}

/// Workers publish the revised target and any changed fixtures. The owning orb
/// constructs the retest from the saved instructions and its reserved attempt ID.
pub fn outgoing(state: &State, turn: &Turn, to: &str, test: &TestMessage) -> Result<TestMessage> {
    let Some((failure, attempt)) = failed_input(state, turn) else {
        if matches!(test.action, TestAction::Request(_))
            && manual_predecessor(state, turn, test).is_none()
        {
            ensure!(
                !state
                    .test_attempts
                    .values()
                    .any(|a| a.request_id == test.request_id),
                "retesting an existing request requires its current failure"
            );
        }
        return Ok(test.clone());
    };
    let TestAction::Request(update) = &test.action else {
        anyhow::bail!("a repair must publish a retest request");
    };
    ensure!(
        current(state, failure)
            && to == attempt.tester
            && test.request_id == failure.request_id
            && Some(test.attempt_id) == attempt.repair_attempt_id,
        "retest must use the original request, tester and assigned repair attempt"
    );
    for (provided, original) in [
        (&update.check, &attempt.spec.check),
        (&update.setup, &attempt.spec.setup),
        (&update.expected, &attempt.spec.expected),
    ] {
        ensure!(
            provided.is_empty() || provided == original,
            "retest must keep the original check, setup and expectation"
        );
    }
    let mut spec = attempt.spec.clone();
    spec.revision = update.revision.clone();
    spec.artifacts.extend(update.artifacts.clone());
    Ok(TestMessage {
        action: TestAction::Request(spec),
        ..test.clone()
    })
}

fn same_target(prior: &TestAttempt, spec: &TestSpec) -> bool {
    let previous = prior.report.as_ref().map(|r| r.tested.as_str());
    match &spec.revision {
        Some(TestRevision::Git(git)) => {
            // A same-host check can start in a clean shared worktree and publish a
            // Git pin on the retry. In that case the original report includes its path.
            let previous_commit = match prior.spec.revision {
                None | Some(TestRevision::Shared) => previous
                    .and_then(|tested| tested.strip_suffix(" (clean)"))
                    .and_then(|tested| tested.rsplit_once(" at "))
                    .map(|(_, commit)| commit),
                Some(TestRevision::Git(_)) => previous,
                Some(TestRevision::Build { .. }) => None,
            };
            git.commit.trim().is_empty()
                || previous_commit.is_some_and(|p| p.eq_ignore_ascii_case(&git.commit))
        }
        Some(TestRevision::Build { version, .. }) => {
            version.trim().is_empty() || previous == Some(version.as_str())
        }
        // A live worktree does not identify the revised commit for a retest.
        Some(TestRevision::Shared) | None => true,
    }
}

/// Called before committing a new outbound request, while the previous attempt
/// is still the head. Returning the same artifact version cannot make progress.
pub fn unchanged_target(state: &State, test: &TestMessage) -> bool {
    let TestAction::Request(spec) = &test.action else {
        return false;
    };
    head(state, test.request_id)
        .and_then(|id| state.test_attempts.get(&id))
        .is_some_and(|prior| failed(prior) && same_target(prior, spec))
}

pub fn awaiting_retest(state: &State, turn: &Turn) -> bool {
    let Some(scoped) = state.input_test(&turn.input) else {
        return false;
    };
    let test = &scoped.message;
    let Some(attempt) = state.test_attempts.get(&test.attempt_id) else {
        return false;
    };
    if test.action.starts_test() {
        return current(state, test) && failed(attempt);
    }
    matches!(&test.action, TestAction::Report(r) if r.outcome == FindingOutcome::Failed)
        && attempt.repair_attempt_id.is_some_and(|id| {
            head(state, test.request_id) == Some(id)
                && state
                    .test_attempts
                    .get(&id)
                    .is_some_and(|a| a.report.is_none())
        })
}

fn tester_retest<'a>(state: &'a State, input: &Input) -> Option<&'a TestAttempt> {
    let scoped = state.input_test(input)?;
    let test = &scoped.message;
    if !test.action.starts_test() || !current(state, test) {
        return None;
    }
    let retest = scoped.retry_of.is_some()
        || (matches!(test.action, TestAction::Supply(_))
            && state
                .test_attempts
                .values()
                .any(|a| a.repair_attempt_id == Some(test.attempt_id)));
    retest
        .then(|| state.test_attempts.get(&test.attempt_id))
        .flatten()
}

pub fn may_submit(state: &State, input: &Input) -> bool {
    let Some(scoped) = state.input_test(input) else {
        return true;
    };
    let test = &scoped.message;
    current(state, test)
        && !matches!(&test.action, TestAction::Report(r) if r.outcome == FindingOutcome::Failed)
        && tester_retest(state, input).is_none()
}

/// A successful provider exit without a revised target would otherwise silently
/// lose the failure or let Autopilot start unrelated scheduled work.
pub fn finish_turn(state: &mut State, turn: &Turn) {
    if state.needs_you.is_some() {
        return;
    }
    if tester_retest(state, &turn.input).is_some_and(|a| a.report.is_none() && a.missing.is_none())
    {
        state.stop(
            "no_progress",
            "The tester finished without reporting the retest or asking for missing input.".into(),
        );
    } else if failed_input(state, turn).is_some_and(|(failure, _)| current(state, failure)) {
        state.stop(
            "no_progress",
            "The repair finished without publishing a revised commit or build for the tester."
                .into(),
        );
    }
}

/// Keep the most recent outstanding failure visible while a human decision or
/// peer/Autopilot bound holds the work on either execution host.
pub fn row_activity(state: &State) -> Option<String> {
    let id = state.latest_test_failure?;
    let attempt = state.test_attempts.get(&id)?;
    let failure = attempt.report.as_ref()?;
    if attempt.session != state.feature_key() || state.result_id.is_some() {
        return None;
    }
    let pending = state.turns.last().and_then(|t| t.pending());
    let status = if pending.is_some() {
        "Waiting for your decision".to_owned()
    } else if let Some(stop) = &state.needs_you {
        match stop.reason.as_str() {
            "no_progress" => "No progress".to_owned(),
            "turn_limit" => "Turn allowance exhausted".to_owned(),
            _ => stop.text.lines().next().unwrap_or(&stop.reason).to_owned(),
        }
    } else if state.paused {
        "Paused · manual control".to_owned()
    } else if state.active.as_ref().is_some_and(|t| {
        failed_input(state, t).is_some_and(|(failure, _)| failure.attempt_id == id)
    }) {
        format!("Fixing {}", attempt.spec.check)
    } else if head(state, attempt.request_id) != Some(id) {
        format!("Retesting {}", attempt.spec.check)
    } else if attempt.requester == state.thread
        && state.inbox.iter().any(|input| {
            state
                .input_test(input)
                .is_some_and(|t| t.message.attempt_id == id)
        })
    {
        "Repair queued".to_owned()
    } else {
        "Reported failure".to_owned()
    };
    Some(format!(
        "{status}\nFailed · {}\n{}",
        failure.checks.join(", "),
        failure.output.trim()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn publishing_the_head_of_an_already_tested_clean_shared_worktree_is_no_progress() {
        let commit = "781cc3a81555e4d61d180735496b870a5f67164a";
        let attempt: TestAttempt = serde_json::from_value(json!({
            "request_id": Uuid::new_v4(), "session": "host/feature",
            "requester": "host/build", "tester": "host/test", "spec": {"revision":{"kind":"shared"}},
            "report": {"tested": format!("shared worktree /dir at home at {commit} (clean)"),
                "outcome":"failed", "output":"expired", "checks":["callback"]}
        })).unwrap();
        let pin: TestSpec = serde_json::from_value(json!({"revision":{
            "kind":"git", "repository":"example", "ref":"main", "commit":commit
        }}))
        .unwrap();
        assert!(same_target(&attempt, &pin));
    }
}
