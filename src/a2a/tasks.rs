use super::transport::PeerAccess;
use crate::{
    catalog::Catalog,
    model::{State, TurnRecord},
};
use anyhow::{Result, ensure};
use chrono::{DateTime, SecondsFormat};
use serde::Deserialize;
use serde_json::{Value, json};

/// A committed provider turn is one A2A task, even after a later turn starts.
#[derive(Clone, PartialEq)]
pub struct Task {
    pub id: String,
    pub context_id: String,
    session_host: String,
    session_id: String,
    state: &'static str,
    activity: String,
    at: u64,
    revision: u64,
    turn_number: u64,
}

impl Task {
    pub fn from_turn(thread: &State, turn: &TurnRecord) -> Self {
        Self {
            id: turn.id.clone(),
            context_id: thread.thread.clone(),
            session_host: thread.context.session_host.clone(),
            session_id: thread.context.session_id.clone(),
            state: turn.task_state(),
            activity: turn.teammate_activity().into(),
            at: turn.activity_at,
            revision: turn.activity_revision,
            turn_number: (thread
                .turns
                .iter()
                .rposition(|t| t.id == turn.id)
                .expect("task belongs to its thread")
                + 1) as u64,
        }
    }

    pub fn terminal(&self) -> bool {
        matches!(
            self.state,
            "TASK_STATE_COMPLETED" | "TASK_STATE_FAILED" | "TASK_STATE_CANCELED"
        )
    }

    fn status(&self) -> Value {
        let mut status = json!({
            "state": self.state,
            "message": {
                "role": "ROLE_AGENT",
                "messageId": format!("status/{}/{}/{}", self.id, self.revision, self.state),
                "taskId": self.id, "contextId": self.context_id,
                "metadata": {"revision": self.revision, "turnNumber": self.turn_number,
                             "sessionHost": self.session_host, "sessionId": self.session_id},
                "parts": [{"text": self.activity}]
            }
        });
        if let Some(time) = i64::try_from(self.at)
            .ok()
            .and_then(|s| DateTime::from_timestamp(s, 0))
        {
            status["timestamp"] = time.to_rfc3339_opts(SecondsFormat::Secs, true).into();
        }
        status
    }

    pub fn snapshot(&self) -> Value {
        let (host, thread) = self
            .context_id
            .split_once('/')
            .expect("validated thread address");
        json!({
            "id": self.id, "contextId": self.context_id, "status": self.status(),
            "metadata": {"executionHost": host, "threadId": thread,
                         "sessionHost": self.session_host, "sessionId": self.session_id}
        })
    }

    pub fn update(&self) -> Value {
        json!({"statusUpdate":{"taskId":self.id,"contextId":self.context_id,"status":self.status()}})
    }
}

fn visible_turns<'a>(
    catalog: &'a Catalog,
    peer: &'a PeerAccess,
) -> impl Iterator<Item = (&'a State, &'a TurnRecord)> {
    catalog
        .threads
        .values()
        .filter(move |thread| peer.permits(thread))
        .flat_map(|thread| thread.turns.iter().rev().map(move |turn| (thread, turn)))
}

pub(super) fn lookup(catalog: &Catalog, peer: &PeerAccess, id: &str) -> Option<Task> {
    visible_turns(catalog, peer)
        .find(|(_, turn)| turn.id == id)
        .map(|(s, t)| Task::from_turn(s, t))
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ListOptions {
    context_id: Option<String>,
    status: Option<String>,
    status_timestamp_after: Option<String>,
    page_size: Option<usize>,
    page_token: String,
    include_artifacts: bool,
    #[serde(rename = "historyLength")]
    _history_length: Option<u32>,
}

impl ListOptions {
    pub(super) fn list(self, catalog: &Catalog, peer: &PeerAccess) -> Result<Value> {
        let size = self.page_size.unwrap_or(50);
        ensure!(
            (1..=100).contains(&size),
            "pageSize must be between 1 and 100"
        );
        let status = self
            .status
            .as_deref()
            .filter(|s| *s != "TASK_STATE_UNSPECIFIED");
        if let Some(state) = status {
            ensure!(
                matches!(
                    state,
                    "TASK_STATE_SUBMITTED"
                        | "TASK_STATE_WORKING"
                        | "TASK_STATE_COMPLETED"
                        | "TASK_STATE_FAILED"
                        | "TASK_STATE_CANCELED"
                        | "TASK_STATE_REJECTED"
                        | "TASK_STATE_INPUT_REQUIRED"
                        | "TASK_STATE_AUTH_REQUIRED"
                ),
                "invalid task status"
            );
        }
        let after = self
            .status_timestamp_after
            .as_deref()
            .map(DateTime::parse_from_rfc3339)
            .transpose()?
            .map(|time| {
                (time.timestamp() + i64::from(time.timestamp_subsec_nanos() > 0)).max(0) as u64
            });
        let mut turns: Vec<_> = visible_turns(catalog, peer)
            .filter(|(s, t)| {
                self.context_id.as_ref().is_none_or(|id| id == &s.thread)
                    && status.is_none_or(|v| v == t.task_state())
                    && after.is_none_or(|at| t.activity_at >= at)
            })
            .collect();
        turns
            .sort_unstable_by(|(_, a), (_, b)| (b.activity_at, &b.id).cmp(&(a.activity_at, &a.id)));
        let total = turns.len();
        let start = if self.page_token.is_empty() {
            0
        } else {
            let (at, id): (u64, String) = serde_json::from_str(&self.page_token)?;
            turns.partition_point(|(_, t)| (t.activity_at, &t.id) >= (at, &id))
        };
        let page = &turns[start..(start + size).min(total)];
        let next = match page.last() {
            Some((_, t)) if start + page.len() < total => {
                serde_json::to_string(&(t.activity_at, &t.id))?
            }
            _ => String::new(),
        };
        let tasks: Vec<_> = page
            .iter()
            .map(|(s, t)| {
                let mut task = Task::from_turn(s, t).snapshot();
                if self.include_artifacts {
                    task["artifacts"] = json!([]);
                }
                task
            })
            .collect();
        Ok(json!({"tasks":tasks,"pageSize":size,"nextPageToken":next,"totalSize":total}))
    }
}
