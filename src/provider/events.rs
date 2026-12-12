use super::{Decision, codex::Message};
use crate::model::{
    ProviderEvent, check_text,
    lifecycle::{ApprovalChoices, ReadingUpdate, RequestId, RequestKind},
};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};

pub enum Incoming {
    Event(ProviderEvent),
    Finished {
        remaining_text: Vec<String>,
        outcome: ProviderEvent,
    },
    Tool {
        id: Value,
        event: ProviderEvent,
    },
    Reject {
        id: Value,
        code: i32,
        reason: String,
        on_current_turn: bool,
    },
}

fn reading<T: DeserializeOwned>(source: &Value, key: &str) -> Result<Option<Option<T>>> {
    source
        .get(key)
        .map(|v| serde_json::from_value(v.clone()))
        .transpose()
        .with_context(|| format!("invalid Codex reading {key}"))
}

pub fn settings(source: &Value, effort_key: &str) -> Result<ProviderEvent> {
    Ok(ProviderEvent::Readings(ReadingUpdate {
        model: reading(source, "model")?,
        effort: reading(source, effort_key)?,
        ..ReadingUpdate::default()
    }))
}

enum Pending {
    Questions(Vec<String>),
    Approval(ApprovalChoices),
    Permissions(Value),
}

impl Pending {
    fn response(&self, action: &Decision) -> Result<Value> {
        match (self, action) {
            (Self::Questions(ids), Decision::Answer { text }) => {
                let answers = if ids.len() == 1 {
                    BTreeMap::from([(ids[0].clone(), text.clone())])
                } else {
                    serde_json::from_str::<BTreeMap<String, String>>(text)
                        .context("supply a JSON object mapping each question ID to its answer")?
                };
                ensure!(
                    answers.len() == ids.len(),
                    "answer each question in this request"
                );
                let mut result = serde_json::Map::new();
                for id in ids {
                    let answer = answers
                        .get(id)
                        .with_context(|| format!("missing answer for {id}"))?;
                    check_text(answer)?;
                    result.insert(id.clone(), json!({"answers": [answer]}));
                }
                Ok(json!({"answers": result}))
            }
            (Self::Approval(choices), Decision::Approve | Decision::Decline) => {
                let (value, allowed) = if matches!(action, Decision::Approve) {
                    ("accept", choices.allow)
                } else {
                    ("decline", choices.decline)
                };
                ensure!(allowed, "Codex did not offer this decision");
                Ok(json!({"decision": value}))
            }
            (Self::Permissions(permissions), Decision::Approve | Decision::Decline) => {
                let granted = if matches!(action, Decision::Approve) {
                    permissions.clone()
                } else {
                    json!({})
                };
                Ok(json!({"permissions": granted, "scope":"turn"}))
            }
            _ => bail!("response does not match this request's kind"),
        }
    }
}

fn field<'a>(source: &'a Value, key: &str) -> Result<&'a str> {
    source[key]
        .as_str()
        .with_context(|| format!("missing Codex {key}"))
}

fn questions(params: &Value) -> Result<(Pending, String)> {
    let values = params["questions"]
        .as_array()
        .context("missing questions")?;
    ensure!(!values.is_empty(), "empty Codex question request");
    let mut ids = Vec::new();
    let mut lines = Vec::new();
    for question in values {
        let id = field(question, "id")?.to_owned();
        ensure!(!ids.contains(&id), "duplicate question ID {id}");
        lines.push(format!("[{id}] {}", field(question, "question")?));
        ids.push(id);
        if let Some(options) = question["options"].as_array() {
            for option in options {
                lines.push(format!(
                    "  {}  {}",
                    field(option, "label")?,
                    option["description"].as_str().unwrap_or_default()
                ));
            }
        }
    }
    Ok((Pending::Questions(ids), lines.join("\n")))
}

pub struct TurnEvents {
    thread: String,
    turn: String,
    pending: HashMap<RequestId, Pending>,
    resolved: HashSet<RequestId>,
    // Keep the streamed prefix until completion, then only the ID to recognize replays.
    messages: HashMap<String, Option<String>>,
    last_text_item: Option<String>,
    // App Server retains a thread's original dynamic tools on resume.
    pub legacy_peer_turn: Option<String>,
    legacy_peer_message: Option<(String, crate::model::DirectedMessage)>,
    compaction_item: Option<String>,
    pub last_error: Option<Value>,
}

impl TurnEvents {
    pub fn new(thread: String, turn: String) -> Self {
        Self {
            thread,
            turn,
            pending: HashMap::new(),
            resolved: HashSet::new(),
            messages: HashMap::new(),
            last_text_item: None,
            legacy_peer_turn: None,
            legacy_peer_message: None,
            compaction_item: None,
            last_error: None,
        }
    }

    fn request(&mut self, id: &Value, method: &str, params: &Value) -> Result<Incoming> {
        let reject = |code, reason| Incoming::Reject {
            id: id.clone(),
            code,
            reason,
            on_current_turn: true,
        };
        if !matches!(
            method,
            "item/tool/requestUserInput"
                | "item/commandExecution/requestApproval"
                | "item/fileChange/requestApproval"
                | "item/permissions/requestApproval"
                | "item/tool/call"
        ) {
            return Ok(reject(
                -32601,
                format!("Unsupported Codex request {method}"),
            ));
        }
        ensure!(
            params["threadId"] == self.thread && params["turnId"] == self.turn,
            "request belongs to another Codex thread or turn"
        );
        if method == "item/tool/call" {
            if !matches!(
                params["tool"].as_str(),
                Some("orbmux_submit_result" | "orbmux_send_peer" | "orbmux_teammate_test")
            ) || !params["namespace"].is_null()
            {
                return Ok(reject(
                    -32601,
                    format!("Unsupported Codex tool {}", params["tool"]),
                ));
            }
            let key = field(params, "callId")?.to_owned();
            let event = if params["tool"] != "orbmux_submit_result" {
                let message = match serde_json::from_value(params["arguments"].clone()) {
                    Ok(message)
                        if matches!(message, crate::model::DirectedMessage::Test { .. })
                            == (params["tool"] == "orbmux_teammate_test") =>
                    {
                        message
                    }
                    _ => {
                        return Ok(reject(
                            -32602,
                            "Invalid arguments for this peer tool".into(),
                        ));
                    }
                };
                ProviderEvent::PeerMessage { key, message }
            } else {
                let text = field(&params["arguments"], "text")?.to_owned();
                check_text(&text)?;
                ProviderEvent::Submitted { key, text }
            };
            return Ok(Incoming::Tool {
                id: id.clone(),
                event,
            });
        }
        let (pending, kind, text) = if method == "item/tool/requestUserInput" {
            let (pending, text) = questions(params)?;
            (pending, RequestKind::Question, text)
        } else {
            // Include the command, target, reason, and any additional permissions in the prompt.
            let mut details = params
                .as_object()
                .context("missing approval parameters")?
                .clone();
            details.remove("threadId");
            details.remove("turnId");
            let title = match method {
                "item/fileChange/requestApproval" => "Allow these file changes?",
                "item/permissions/requestApproval" => "Grant these permissions for this turn?",
                _ if params["kind"] == "writeStdin" => "Allow input to the running command?",
                _ => "Allow this command?",
            };
            let text = format!("{title}\n{}", serde_json::to_string_pretty(&details)?);
            let pending = if method == "item/permissions/requestApproval" {
                let mut permissions = params["permissions"]
                    .as_object()
                    .context("missing permissions")?
                    .clone();
                permissions.retain(|_, value| !value.is_null());
                Pending::Permissions(Value::Object(permissions))
            } else {
                Pending::Approval(params["availableDecisions"].as_array().map_or_else(
                    ApprovalChoices::default,
                    |values| ApprovalChoices {
                        allow: values.iter().any(|v| v == "accept"),
                        decline: values.iter().any(|v| v == "decline"),
                    },
                ))
            };
            (pending, RequestKind::Approval, text)
        };
        let id: RequestId = serde_json::from_value(id.clone())?;
        ensure!(
            !self.resolved.contains(&id),
            "this Codex request was already resolved"
        );
        let approval_choices = match &pending {
            Pending::Approval(choices) => *choices,
            _ => ApprovalChoices::default(),
        };
        self.pending.insert(id.clone(), pending);
        Ok(Incoming::Event(ProviderEvent::Request {
            id,
            kind,
            text,
            approval_choices,
        }))
    }

    pub fn response(&self, id: &RequestId, action: &Decision) -> Result<Value> {
        self.pending
            .get(id)
            .context("no open Codex request with this ID")?
            .response(action)
    }

    pub fn resolve(&mut self, id: RequestId, reply: Option<Decision>) -> Option<ProviderEvent> {
        self.pending.remove(&id)?;
        self.resolved.insert(id.clone());
        Some(ProviderEvent::RequestResolved { id, reply })
    }

    pub fn translate(&mut self, message: Message) -> Result<Option<Incoming>> {
        let Message { method, params, id } = message;
        if let Some(id) = id {
            if params["threadId"]
                .as_str()
                .is_some_and(|v| v != self.thread)
                || params["turnId"].as_str().is_some_and(|v| v != self.turn)
            {
                return Ok(Some(Incoming::Reject {
                    id,
                    code: -32602,
                    reason: "request belongs to another Codex thread or turn".into(),
                    on_current_turn: false,
                }));
            }
            let reply =
                self.request(&id, &method, &params)
                    .unwrap_or_else(|error| Incoming::Reject {
                        id,
                        code: -32602,
                        reason: format!("{method}: {error:#}"),
                        on_current_turn: true,
                    });
            return Ok(Some(reply));
        }
        if params["threadId"] != self.thread {
            return Ok(None);
        }
        let event = match method.as_str() {
            "thread/settings/updated" => Some(settings(&params["threadSettings"], "effort")?),
            "serverRequest/resolved" => {
                self.resolve(serde_json::from_value(params["requestId"].clone())?, None)
            }
            "turn/completed" if params["turn"]["id"] == self.turn => {
                let turn = &params["turn"];
                let error = turn
                    .get("error")
                    .filter(|v| !v.is_null())
                    .cloned()
                    .or(self.last_error.take());
                let outcome = match field(turn, "status")? {
                    "completed" => ProviderEvent::Completed,
                    "failed" => ProviderEvent::Failed {
                        error: error.unwrap_or(Value::Null),
                    },
                    "interrupted" => ProviderEvent::Interrupted {
                        reason: error.and_then(|e| e["message"].as_str().map(str::to_owned)),
                    },
                    status => bail!("unexpected completed Codex turn status {status}"),
                };
                let mut remaining_text = Vec::new();
                if let Some(items) = turn["items"].as_array() {
                    for item in items {
                        if let Some(text) = self.completed_text(item)? {
                            remaining_text.push(text);
                        }
                    }
                }
                return Ok(Some(Incoming::Finished {
                    remaining_text,
                    outcome,
                }));
            }
            _ if params["turnId"] != self.turn => None,
            "item/agentMessage/delta" | "item/plan/delta" => self
                .message_text(field(&params, "itemId")?, field(&params, "delta")?, false)
                .map(|text| ProviderEvent::TextDelta { text }),
            "thread/tokenUsage/updated" => {
                let usage = &params["tokenUsage"];
                // 'total' is cumulative billing. 'last' measures the occupied context.
                let used = match usage.get("last") {
                    Some(Value::Null) => Some(None),
                    Some(last) => reading(last, "totalTokens")?,
                    None => None,
                };
                Some(ProviderEvent::Readings(ReadingUpdate {
                    context_used: used,
                    context_limit: reading(usage, "modelContextWindow")?,
                    ..ReadingUpdate::default()
                }))
            }
            "model/rerouted" => Some(ProviderEvent::Readings(ReadingUpdate {
                model: reading(&params, "toModel")?,
                ..ReadingUpdate::default()
            })),
            "item/started" | "item/completed" => {
                self.item(&params["item"], method == "item/completed")?
            }
            "thread/compacted" if self.compaction_item.is_none() => Some(clear_occupancy()),
            "error" => {
                let error = &params["error"];
                if params["willRetry"] == false {
                    self.last_error = Some(error.clone());
                }
                Some(ProviderEvent::Activity {
                    text: field(error, "message")?.into(),
                })
            }
            _ => None,
        };
        Ok(event.map(Incoming::Event))
    }

    fn message_text(&mut self, id: &str, text: &str, completed: bool) -> Option<String> {
        let prefix = self
            .messages
            .entry(id.into())
            .or_insert_with(|| Some(String::new()));
        let mut new_paragraph = self
            .last_text_item
            .as_deref()
            .is_some_and(|last| last != id);
        let fragment = if completed {
            let streamed = prefix.take()?;
            match text.strip_prefix(&streamed) {
                Some(tail) => tail,
                None => {
                    // Preserve the partial stream and the provider's corrected final text.
                    new_paragraph = true;
                    text
                }
            }
        } else {
            prefix.as_mut()?.push_str(text);
            text
        };
        if fragment.is_empty() {
            return None;
        }
        self.last_text_item = Some(id.into());
        Some(if new_paragraph {
            format!("\n\n{fragment}")
        } else {
            fragment.to_owned()
        })
    }

    fn completed_message(&mut self, item: &Value) -> Result<Option<String>> {
        let id = field(item, "id")?;
        let text = field(item, "text")?;
        if let Some(turn) = &self.legacy_peer_turn {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Envelope {
                orbmux_send_peer: String,
                message: crate::model::DirectedMessage,
            }
            if item["phase"] != "commentary" {
                self.legacy_peer_message = serde_json::from_str::<Envelope>(text)
                    .ok()
                    .filter(|e| &e.orbmux_send_peer == turn)
                    .map(|e| (id.into(), e.message));
            }
        }
        Ok(self.message_text(id, text, true))
    }

    fn completed_text(&mut self, item: &Value) -> Result<Option<String>> {
        let text = match item["type"].as_str() {
            Some("agentMessage") => return self.completed_message(item),
            Some("plan") => field(item, "text")?,
            Some("exitedReviewMode") => field(item, "review")?,
            _ => return Ok(None),
        };
        Ok(self.message_text(field(item, "id")?, text, true))
    }

    pub fn final_peer_message(&mut self) -> Option<ProviderEvent> {
        let (id, message) = self.legacy_peer_message.take()?;
        (Some(&id) == self.last_text_item.as_ref()).then(|| ProviderEvent::PeerMessage {
            key: format!("final/{id}"),
            message,
        })
    }

    fn item(&mut self, item: &Value, completed: bool) -> Result<Option<ProviderEvent>> {
        let kind = field(item, "type")?;
        let detail = match kind {
            "agentMessage" | "plan" | "exitedReviewMode" if completed => {
                return Ok(self
                    .completed_text(item)?
                    .map(|text| ProviderEvent::TextDelta { text }));
            }
            "commandExecution" => field(item, "command")?,
            "fileChange" => "File changes",
            "mcpToolCall" | "dynamicToolCall" => field(item, "tool")?,
            "contextCompaction" => {
                let id = field(item, "id")?;
                if self.compaction_item.as_deref() != Some(id) {
                    self.compaction_item = Some(id.into());
                    return Ok(Some(clear_occupancy()));
                }
                "Context compaction"
            }
            _ => return Ok(None),
        };
        let status = if completed {
            item["status"].as_str().unwrap_or("completed")
        } else {
            "started"
        };
        if kind == "commandExecution" {
            return Ok(Some(ProviderEvent::CommandActivity {
                command: detail.into(),
                status: status.into(),
            }));
        }
        Ok(Some(ProviderEvent::Activity {
            text: format!("{detail} ({status})"),
        }))
    }
}

fn clear_occupancy() -> ProviderEvent {
    ProviderEvent::Readings(ReadingUpdate {
        context_used: Some(None),
        context_percent: Some(None),
        ..ReadingUpdate::default()
    })
}
