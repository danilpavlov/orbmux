use super::{
    client::{Frame, editor_frame},
    layout::{Theme, clip, fields, wrap},
};
use crate::model::{
    Control, GoalEnd, Pilot, State, ThreadSummary, check_text, lifecycle::RequestKind,
};
use anyhow::{Context, Result, ensure};

pub(super) struct Details {
    pilot: Option<Pilot>,
    state: String,
    next_at: Option<u64>,
    resume: bool,
}

impl Details {
    pub fn from_thread(thread: &State, summary: &ThreadSummary) -> Self {
        let stopped = thread.stopped_pilot.as_ref();
        let mut next_at = None;
        let state = if let Some(request) = &summary.pending_request {
            match request.kind {
                RequestKind::Approval => "Waiting for your approval".into(),
                RequestKind::Question => "Waiting for your answer".into(),
            }
        } else if let Some(stop) = &thread.needs_you {
            match stop.reason.as_str() {
                "goal_reported" => "Submitted for review".into(),
                _ => stop.text.clone(),
            }
        } else if let Some(stopped) = stopped {
            match stopped.reason {
                GoalEnd::TurnLimit => "Turn allowance exhausted".into(),
                GoalEnd::GoalReported if thread.accepted_current_result().is_some() => {
                    "Result accepted".into()
                }
                GoalEnd::GoalReported => "Goal submitted".into(),
            }
        } else if thread.paused {
            "Manual control".into()
        } else if let Some(pilot) = &thread.pilot {
            if thread.active.is_some() {
                "Turn in progress".into()
            } else if thread.waiting_for_peer && thread.inbox.is_empty() {
                "Waiting for a peer reply".into()
            } else if thread.inbox.is_empty() {
                next_at = Some(pilot.next_at);
                "Next check".into()
            } else {
                "Input queued".into()
            }
        } else {
            "Off".into()
        };
        let resume = thread.paused || thread.can_retry_pilot();
        Self {
            pilot: thread.latest_pilot().cloned(),
            state,
            next_at,
            resume,
        }
    }

    pub fn control(&self) -> (char, &'static str) {
        if self.resume {
            ('r', "resume")
        } else {
            ('p', "take control")
        }
    }

    pub fn status(&self, at: u64) -> String {
        match self.next_at {
            Some(due) if due > at => format!("Next check in {}s", due - at),
            Some(_) => "Check due".into(),
            None => self.state.clone(),
        }
    }

    pub fn has_goal(&self) -> bool {
        self.pilot.is_some()
    }

    pub fn frame(
        &self,
        scroll: &mut usize,
        width: usize,
        height: usize,
        at: u64,
        theme: Theme,
    ) -> Frame {
        let style = theme.active_label;
        let mut body = vec![format!("{style}{}{style:#}", clip("Autopilot", width))];
        body.extend(wrap(&self.status(at), width));
        if let Some(p) = &self.pilot {
            let turns = if p.turns_left == 1 { "turn" } else { "turns" };
            body.extend(fields(
                [
                    format!("Every {}s", p.every_seconds),
                    format!("{} {turns} left", p.turns_left),
                ],
                width,
            ));
            body.extend(wrap(&format!("Goal · {}", p.goal), width));
            if !p.directive.is_empty() {
                body.extend(wrap(
                    &format!("Standing instructions · {}", p.directive),
                    width,
                ));
            }
        }
        let (key, action) = self.control();
        let mut footer = fields(
            [
                "g set goal".into(),
                format!("{key} {action}"),
                "Esc thread".into(),
            ],
            width,
        );
        if body.len() > height.saturating_sub(footer.len()) {
            footer.extend(wrap("↑/↓ scroll", width));
        }
        footer.truncate(height.saturating_sub(1));
        let room = height.saturating_sub(footer.len());
        *scroll = (*scroll).min(body.len().saturating_sub(room));
        let mut lines: Vec<_> = body.into_iter().skip(*scroll).take(room).collect();
        lines.resize(room, String::new());
        lines.extend(footer);
        lines.truncate(height);
        (lines, None)
    }
}

#[derive(Default)]
pub(super) enum Panel {
    #[default]
    Closed,
    Details {
        scroll: usize,
    },
    Edit(GoalForm),
}

#[derive(Default)]
pub(super) struct GoalForm {
    values: [String; 4],
    field: usize,
}

impl GoalForm {
    pub fn input(&mut self) -> &mut String {
        &mut self.values[self.field]
    }

    pub fn back(&mut self) {
        self.field = self.field.saturating_sub(1);
    }

    pub fn advance(&mut self) -> Result<Option<Control>> {
        let [goal, directive, _, turns] = &self.values;
        match self.field {
            0 => check_text(goal)?,
            1 => ensure!(directive.len() <= 16384, "directive is too long"),
            2 => {
                let cadence = self.cadence()?;
                ensure!(
                    (1..=86400).contains(&cadence),
                    "cadence must be 1 to 86400 seconds"
                );
            }
            _ => {
                let turns = if turns.is_empty() {
                    8
                } else {
                    turns
                        .trim()
                        .parse()
                        .context("enter a positive turn limit")?
                };
                ensure!(turns > 0, "turn limit must be positive");
                return Ok(Some(Control::Autopilot {
                    goal: goal.clone(),
                    directive: directive.clone(),
                    every_seconds: self.cadence()?,
                    turns,
                }));
            }
        }
        self.field += 1;
        Ok(None)
    }

    fn cadence(&self) -> Result<u64> {
        let value = self.values[2].trim();
        if value.is_empty() {
            Ok(30)
        } else {
            value.parse().context("enter a cadence in seconds")
        }
    }

    pub fn frame(&self, width: usize, height: usize, theme: Theme) -> Frame {
        let label = [
            "Goal",
            "Standing instructions (optional)",
            "Cadence in seconds (default 30)",
            "Turn limit (default 8)",
        ][self.field];
        let action = if self.field == 3 {
            "Enter start goal"
        } else {
            "Enter next"
        };
        let mut lines = vec![clip("Set Autopilot goal", width)];
        lines.extend(wrap(label, width));
        let footer = fields(
            [action, "Shift+Tab back", "Esc cancel"].map(str::to_owned),
            width,
        );
        editor_frame(
            lines,
            &self.values[self.field],
            footer,
            width,
            height,
            theme,
        )
    }
}
