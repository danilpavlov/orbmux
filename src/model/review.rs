use super::{Event, GoalEnd, State, check_text, lifecycle::Status, now};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FindingOutcome {
    Passed,
    Failed,
}

impl FindingOutcome {
    pub fn label(self) -> &'static str {
        match self {
            Self::Passed => "Passed",
            Self::Failed => "Failed",
        }
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FindingReport {
    pub id: Uuid,
    pub name: String,
    pub outcome: FindingOutcome,
    pub text: String,
}

pub fn check_review_name(name: &str) -> Result<()> {
    check_text(name)?;
    ensure!(
        name.trim() == name && !name.chars().any(char::is_control),
        "review names must be a single line without surrounding whitespace"
    );
    Ok(())
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Finding {
    pub reviewer: String,
    pub attached_at: u64,
    #[serde(flatten)]
    pub report: FindingReport,
}

impl State {
    pub fn accepted_current_result(&self) -> Option<Uuid> {
        self.result_id
            .filter(|id| Some(*id) == self.accepted_result_id)
    }

    pub(super) fn accept_result(&mut self, result_id: Uuid) -> Result<()> {
        ensure!(
            self.result_id == Some(result_id),
            "expected the current result ID for {} (received {result_id})",
            self.thread
        );
        if self.accepted_result_id == Some(result_id) {
            return Ok(());
        }
        ensure!(
            self.summary().status == Status::ReadyForReview,
            "resolve the pending request before accepting this result"
        );
        let turn = self.turns.last().context("submitted result has no turn")?;
        self.history.push(Event::for_turn(
            &turn.id,
            "result_accepted",
            result_id.to_string(),
            now(),
        ));
        self.accepted_result_id = Some(result_id);
        self.retire_pilot(GoalEnd::GoalReported);
        if self
            .needs_you
            .as_ref()
            .is_some_and(|s| s.reason == "goal_reported")
        {
            self.needs_you = None;
        }
        Ok(())
    }

    pub(super) fn finish_submission(&mut self) {
        self.retire_pilot(GoalEnd::GoalReported);
        // A valid submission can arrive after the last allowed turn completed.
        if let Some(stopped) = &mut self.stopped_pilot
            && self
                .turns
                .last()
                .is_some_and(|t| t.pilot_id == Some(stopped.pilot.id))
        {
            stopped.reason = GoalEnd::GoalReported;
        }
        if self.accepted_current_result().is_none()
            && self
                .needs_you
                .as_ref()
                .is_none_or(|s| s.reason != "needs_human")
            && let Some(text) = self.result_text()
        {
            self.stop("goal_reported", text);
        }
    }
}
