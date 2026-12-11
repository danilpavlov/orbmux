use super::{Source, State, check_text, now};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Clone, Serialize, Deserialize)]
pub struct Pilot {
    pub id: Uuid,
    pub goal: String,
    pub directive: String,
    pub every_seconds: u64,
    pub turns_left: u32,
    pub next_at: u64,
    #[serde(default)]
    last_scheduled_report: Option<String>,
}

impl Pilot {
    fn record_progress(&mut self, at: u64, report: Option<&str>) -> bool {
        self.next_at = at.saturating_add(self.every_seconds);
        let report = report.map(str::trim);
        let repeated = report.is_some() && report == self.last_scheduled_report.as_deref();
        self.last_scheduled_report = report.map(str::to_owned);
        repeated
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GoalEnd {
    TurnLimit,
    GoalReported,
}

/// Keep the goal available for inspection after removing it from the scheduler.
#[derive(Clone, Serialize, Deserialize)]
pub struct StoppedPilot {
    #[serde(flatten)]
    pub pilot: Pilot,
    pub reason: GoalEnd,
}

/// A reply can concern a different goal on each side of the pairing.
#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerGoals {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sender: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recipient: Option<Uuid>,
}

impl PeerGoals {
    pub fn is_empty(&self) -> bool {
        self.sender.is_none() && self.recipient.is_none()
    }
}

impl State {
    pub fn latest_pilot(&self) -> Option<&Pilot> {
        self.pilot
            .as_ref()
            .or_else(|| self.stopped_pilot.as_ref().map(|s| &s.pilot))
    }

    pub(super) fn start_pilot(
        &mut self,
        goal: String,
        directive: String,
        every_seconds: u64,
        turns: u32,
    ) -> Result<()> {
        check_text(&goal)?;
        ensure!(directive.len() <= 16384, "directive is too long");
        ensure!(
            (1..=86400).contains(&every_seconds),
            "cadence must be 1 to 86400 seconds"
        );
        ensure!(turns > 0, "turn limit must be positive");

        // A new goal is explicit operator input. A worker question still needs
        // an answer, and live provider decisions remain on their original turn.
        if self
            .needs_you
            .as_ref()
            .is_some_and(|s| s.reason != "needs_human")
        {
            self.needs_you = None;
        }
        self.supersede_result();
        self.event("autopilot_enabled", &goal);
        self.pilot = Some(Pilot {
            id: Uuid::new_v4(),
            goal,
            directive,
            every_seconds,
            turns_left: turns,
            next_at: now(),
            last_scheduled_report: None,
        });
        self.stopped_pilot = None;
        self.inbox.retain(|input| input.goals.recipient.is_none());
        self.waiting_for_peer = false;
        self.paused = false;
        Ok(())
    }

    pub fn can_retry_pilot(&self) -> bool {
        self.pilot.as_ref().is_some_and(|p| p.turns_left > 0)
            && self.needs_you.as_ref().is_some_and(|s| {
                matches!(
                    s.reason.as_str(),
                    "no_progress" | "worker_failed" | "interrupted"
                )
            })
    }

    pub(super) fn resume(&mut self) {
        let retrying = self.can_retry_pilot();
        if retrying && let Some(pilot) = &mut self.pilot {
            pilot.last_scheduled_report = None;
            self.needs_you = None;
        }
        if self.paused || retrying {
            self.paused = false;
            self.event("resumed", "User resumed automatic turns");
        }
    }

    pub fn ready(&self, at: u64) -> bool {
        if self.active.is_some()
            || self.result_id.is_some()
            || self.turns.last().is_some_and(|t| t.outcome.is_none())
        {
            return false;
        }
        let next = self.next_input_index();
        let manual = next.is_some_and(|i| self.inbox[i].source == Source::User);
        if let Some(stop) = &self.needs_you {
            return manual && matches!(stop.reason.as_str(), "turn_limit" | "no_progress");
        }
        if manual {
            return true;
        }
        if self.paused
            || self
                .stopped_pilot
                .as_ref()
                .is_some_and(|p| p.reason == GoalEnd::TurnLimit)
        {
            return false;
        }
        match &self.pilot {
            Some(p) => {
                p.turns_left > 0 && (next.is_some() || (!self.waiting_for_peer && p.next_at <= at))
            }
            None => next.is_some(),
        }
    }

    pub(super) fn has_test_allowance(&self) -> bool {
        match &self.pilot {
            Some(pilot) => pilot.turns_left > 0,
            None => self
                .stopped_pilot
                .as_ref()
                .is_none_or(|p| p.reason != GoalEnd::TurnLimit),
        }
    }

    // Evidence for a stopped goal can remain in the inbox through review. It
    // cannot trigger another turn or block a later, independent peer question.
    pub(super) fn next_input_index(&self) -> Option<usize> {
        let active_goal = self.pilot.as_ref().map(|p| p.id);
        self.inbox.iter().position(|input| {
            if input.goals.recipient.is_some() && input.goals.recipient != active_goal {
                return false;
            }
            if input.test_origin.is_some() {
                return self.has_test_allowance()
                    && self.input_test(input).is_some_and(|test| {
                        test.session == self.feature_key()
                            && super::repair::current(self, &test.message)
                    });
            }
            if input.source != Source::Peer {
                return true;
            }
            if let Some(test) = self.input_test(input) {
                return test.session == self.feature_key()
                    && super::repair::current(self, &test.message);
            }
            input
                .from
                .as_ref()
                .or(self.peer.as_ref())
                .is_some_and(|sender| self.permits_peer_revision(sender, input.pair_revision))
        })
    }

    pub(super) fn retire_pilot(&mut self, reason: GoalEnd) {
        if let Some(pilot) = self.pilot.take() {
            self.stopped_pilot = Some(StoppedPilot { pilot, reason });
        }
    }

    /// Both adapters settle the same durable claim. The allowance was already
    /// charged at launch, including when recovery settles this after a restart.
    pub(super) fn release_turn(
        &mut self,
        pilot_id: Option<Uuid>,
        at: u64,
        progress: Option<&str>,
        wait_for_peer: bool,
    ) {
        if self.needs_you.is_none() && pilot_id == self.pilot.as_ref().map(|p| p.id) {
            if self.result_id.is_some() {
                self.finish_submission();
            } else {
                self.waiting_for_peer = wait_for_peer;
                if wait_for_peer {
                    self.event(
                        "waiting_for_peer",
                        "Waiting for a message from the paired thread",
                    );
                }
                if self
                    .pilot
                    .as_mut()
                    .is_some_and(|p| p.record_progress(at, progress))
                {
                    self.stop("no_progress", "Two scheduled turns returned the same progress report. Review before continuing.".into());
                }
            }
        }
        if self.pilot.as_ref().is_some_and(|p| p.turns_left == 0) {
            self.retire_pilot(GoalEnd::TurnLimit);
            let text = "Autopilot used its turn allowance.";
            if self.needs_you.is_some() {
                self.event("turn_limit", text);
            } else {
                self.stop("turn_limit", text.into());
            }
        }
        self.active = None;
    }
}
