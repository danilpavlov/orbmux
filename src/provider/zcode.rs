//! The standalone ZCode CLI and its bidirectional app-server share session events.
mod headless;
use super::{
    Decision, OperatorReply, Request,
    codex::{Connection, Message},
    process::EXIT_GRACE,
    prompt_parts,
};
use crate::{
    model::{
        ProviderEvent,
        lifecycle::{ApprovalChoices, ReadingUpdate, RequestId, RequestKind},
    },
    runtime::TeammateUpdates,
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{collections::HashMap, future::Future, path::Path, time::Duration};
use tokio::sync::mpsc;
use uuid::Uuid;

const SETUP_TIMEOUT: Duration = Duration::from_secs(90);

// ZCode makes reverse requests even while creating or restoring a session.
async fn host_request(peer: &mut Connection, id: &Value, method: &str) -> Result<()> {
    let response = match method {
        "session/requestRuntimePreferences" => json!({
            "nativeSearchEnhancementsEnabled": true,
            "askUserQuestionAutoResolutionEnabled": false
        }),
        "session/readReplyLanguage" => json!({"language": null}),
        "interaction/requestProviderRuntimeHeaders" => json!({
            "headersApplied": false,
            "errorMessage": "This ZCode account route requires host-provided authorization. Select a ZCode API-key provider for this app-server connection."
        }),
        _ => {
            return peer
                .reject(
                    id,
                    -32601,
                    &format!("Unsupported ZCode host method {method}"),
                )
                .await;
        }
    };
    peer.respond(id, response).await
}

async fn setup_call(peer: &mut Connection, method: &str, params: Value) -> Result<Value> {
    let response = peer.request(method, params).await?.result();
    tokio::pin!(response);
    tokio::time::timeout(SETUP_TIMEOUT, async {
        loop {
            tokio::select! {
                biased;
                result = &mut response => return result,
                frame = peer.next() => {
                    let frame = frame?;
                    if let Some(id) = frame.id {
                        host_request(peer, &id, &frame.method).await?;
                    }
                }
            }
        }
    })
    .await
    .with_context(|| format!("timed out waiting for ZCode {method}"))?
}

fn model_id(model: &Value) -> Option<String> {
    Some(format!(
        "{}/{}",
        model["providerId"].as_str()?,
        model["modelId"].as_str()?
    ))
}

fn select_model(snapshot: &Value, requested: Option<&str>) -> Result<Option<Value>> {
    let settings = &snapshot["settings"]["model"];
    let current = &settings["current"];
    if let Some(id) = requested {
        if model_id(current).as_deref() == Some(id) || current["modelId"].as_str() == Some(id) {
            return Ok(None);
        }
        if let Some((provider, model)) = id.split_once('/') {
            ensure!(
                !provider.is_empty() && !model.is_empty(),
                "use provider/model for a ZCode model ID"
            );
            return Ok(Some(json!({"providerId":provider, "modelId":model})));
        }
        let mut matches = settings["available"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|option| option["disabledReason"].is_null() && option["ref"]["modelId"] == id);
        let selection = matches
            .next()
            .with_context(|| format!("ZCode has no enabled model {id}; specify provider/model"))?;
        ensure!(
            matches.next().is_none(),
            "multiple ZCode providers offer {id}; specify provider/model"
        );
        return Ok(Some(selection["ref"].clone()));
    }
    if model_id(current).is_some() {
        return Ok(None);
    }
    if model_id(&settings["lastUsed"]).is_some() {
        return Ok(Some(settings["lastUsed"].clone()));
    }
    let mut available = settings["available"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|option| option["disabledReason"].is_null() && model_id(&option["ref"]).is_some());
    if let Some(only) = available.next()
        && available.next().is_none()
    {
        return Ok(Some(only["ref"].clone()));
    }
    bail!(
        "ZCode has no selected model; configure its default or specify provider/model when setting up the thread"
    )
}

fn readings(snapshot: &Value) -> ProviderEvent {
    let usage = &snapshot["runtime"]["contextUsage"];
    let projection = &snapshot["projection"];
    ProviderEvent::Readings(ReadingUpdate {
        model: Some(model_id(&snapshot["settings"]["model"]["current"])),
        effort: Some(
            snapshot["settings"]["thoughtLevel"]["current"]
                .as_str()
                .map(str::to_owned),
        ),
        context_used: Some(
            usage["used"]
                .as_u64()
                .or_else(|| projection["contextUsed"].as_u64()),
        ),
        context_limit: Some(
            usage["size"]
                .as_u64()
                .or_else(|| projection["contextWindow"].as_u64())
                .filter(|limit| *limit != 0),
        ),
        ..Default::default()
    })
}

fn check_session(snapshot: &Value, expected: Option<&str>, directory: &Path) -> Result<String> {
    let session = &snapshot["session"];
    let id = session["sessionId"]
        .as_str()
        .filter(|id| !id.is_empty())
        .context("missing ZCode session ID")?;
    ensure!(
        expected.is_none_or(|expected| id == expected),
        "ZCode returned a different session"
    );
    let actual = Path::new(
        session["workspace"]["workspacePath"]
            .as_str()
            .context("missing ZCode workspace path")?,
    );
    ensure!(
        directory == actual || directory.canonicalize()? == actual.canonicalize()?,
        "ZCode opened a different working directory"
    );
    Ok(id.into())
}

enum Interaction {
    Permission {
        allow: Option<Value>,
        deny: Option<Value>,
    },
    Questions(Vec<String>),
}

impl Interaction {
    fn from_request(method: &str, params: &Value, id: RequestId) -> Result<(Self, ProviderEvent)> {
        let (kind, text, choices, pending) = if method == "interaction/requestPermission" {
            let options = params["options"]
                .as_array()
                .context("missing ZCode permission options")?;
            let option = |kind: &str, decision: &str| {
                options
                    .iter()
                    .find(|o| o["kind"] == kind && o["response"]["decision"] == decision)
                    .map(|o| o["response"].clone())
            };
            let allow = option("allow_once", "allow");
            let deny = option("deny", "deny");
            let choices = ApprovalChoices {
                allow: allow.is_some(),
                decline: deny.is_some(),
            };
            ensure!(
                choices.allow || choices.decline,
                "ZCode offered no supported one-time permission decision"
            );
            let text = format!(
                "{}: {}\n{}",
                params["toolName"].as_str().unwrap_or("Tool"),
                params["reason"].as_str().unwrap_or("Permission requested"),
                params["input"]
            );
            (
                RequestKind::Approval,
                text,
                choices,
                Self::Permission { allow, deny },
            )
        } else {
            let mut labels = Vec::new();
            let mut text = params["prompt"].as_str().unwrap_or("ZCode asks").to_owned();
            for question in params["questions"].as_array().into_iter().flatten() {
                let label = question["question"]
                    .as_str()
                    .context("missing ZCode question")?;
                ensure!(
                    !labels.iter().any(|q| q == label),
                    "duplicate ZCode question"
                );
                labels.push(label.to_owned());
                text.push_str(&format!("\n{label}"));
                for option in question["options"].as_array().into_iter().flatten() {
                    if let Some(label) = option["label"].as_str() {
                        text.push_str(&format!("\n  {label}"));
                    }
                }
            }
            (
                RequestKind::Question,
                text,
                ApprovalChoices::default(),
                Self::Questions(labels),
            )
        };
        Ok((
            pending,
            ProviderEvent::Request {
                kind,
                id,
                text,
                approval_choices: choices,
            },
        ))
    }

    fn response(&self, action: &Decision) -> Result<Value> {
        match (self, action) {
            (Self::Permission { allow, .. }, Decision::Approve) => allow
                .clone()
                .context("ZCode did not offer a one-time approval"),
            (Self::Permission { deny, .. }, Decision::Decline) => {
                deny.clone().context("ZCode did not offer a denial")
            }
            (Self::Questions(labels), Decision::Answer { text }) => {
                let content = match labels.as_slice() {
                    [] => json!({"answer":text}),
                    [label] => json!({"answers":{(label):text}}),
                    _ => {
                        let answers: HashMap<String, String> = serde_json::from_str(text).context(
                            "supply a JSON object mapping each ZCode question to its answer",
                        )?;
                        ensure!(
                            answers.len() == labels.len()
                                && labels
                                    .iter()
                                    .all(|q| answers.get(q).is_some_and(|s| !s.trim().is_empty())),
                            "answer each ZCode question"
                        );
                        json!({"answers":answers})
                    }
                };
                Ok(json!({"action":"accept", "content":content}))
            }
            _ => bail!("response does not match the ZCode request"),
        }
    }
}

struct LiveTurn<'a> {
    session: &'a str,
    input: &'a str,
    turn: Option<String>,
    watermark: u64,
    output: TurnOutput,
    pending: HashMap<RequestId, (String, Interaction)>,
}

impl LiveTurn<'_> {
    async fn reverse(
        &mut self,
        peer: &mut Connection,
        frame: Message,
        wire_id: Value,
    ) -> Result<Option<ProviderEvent>> {
        let params = &frame.params;
        if !matches!(
            frame.method.as_str(),
            "interaction/requestPermission" | "interaction/requestUserInput"
        ) {
            host_request(peer, &wire_id, &frame.method).await?;
            return Ok(None);
        }
        if params["sessionId"] != self.session || !self.matches_turn(params) {
            peer.reject(
                &wire_id,
                -32602,
                "ZCode interaction belongs to another session or turn",
            )
            .await?;
            return Ok(None);
        }
        let id: RequestId = serde_json::from_value(wire_id.clone())?;
        let request_id = params["requestId"]
            .as_str()
            .context("missing ZCode interaction requestId")?;
        if self.pending.contains_key(&id) {
            bail!("ZCode reused a pending request ID");
        }
        match Interaction::from_request(&frame.method, params, id.clone()) {
            Ok((pending, event)) => {
                self.pending.insert(id, (request_id.into(), pending));
                Ok(Some(event))
            }
            Err(error) => {
                peer.reject(&wire_id, -32602, &error.to_string()).await?;
                Ok(None)
            }
        }
    }

    fn matches_turn(&self, frame: &Value) -> bool {
        self.turn
            .as_ref()
            .is_none_or(|id| frame["turnId"].as_str().is_none_or(|t| t == id))
    }

    fn notification(&mut self, frame: Message) -> Vec<ProviderEvent> {
        let event = frame.params;
        if event["sessionId"] != self.session {
            return vec![];
        }
        // Admission can fail before the runtime ever starts a turn.
        if frame.method == "state.updated" && event["reason"] == "prompt_failed" {
            return vec![ProviderEvent::Failed {
                error: json!({"message":"ZCode failed to run this prompt"}),
            }];
        }
        if frame.method != "session/event"
            || !self.matches_turn(&event)
            || event["seq"]
                .as_u64()
                .is_some_and(|seq| seq <= self.watermark)
        {
            return vec![];
        }
        let payload = &event["payload"];
        if payload["inputId"]
            .as_str()
            .is_some_and(|id| id != self.input)
        {
            return vec![];
        }
        match event["type"].as_str().unwrap_or_default() {
            "turn.started" => {
                self.turn = event["turnId"].as_str().map(str::to_owned);
                vec![]
            }
            "permission.resolved" | "userInput.resolved" => {
                if let Some((id, _)) = self
                    .pending
                    .iter()
                    .find(|(_, (request_id, _))| payload["requestId"] == *request_id)
                {
                    let id = id.clone();
                    self.pending.remove(&id);
                    return vec![ProviderEvent::RequestResolved { id, reply: None }];
                }
                vec![]
            }
            _ => self.output.events(&event),
        }
    }
}

#[derive(Default)]
struct TurnOutput {
    // Both stream shapes exist. Pick the first one so mirrors cannot duplicate text.
    stream: Option<&'static str>,
    text: String,
}

impl TurnOutput {
    fn events(&mut self, event: &Value) -> Vec<ProviderEvent> {
        let payload = &event["payload"];
        let mut events = Vec::new();
        match event["type"].as_str().unwrap_or_default() {
            "model.streaming" if payload["kind"] == "text_delta" => {
                self.delta("model.streaming", payload, &mut events);
            }
            "part.delta" if payload["field"] == "text" => {
                self.delta("part.delta", payload, &mut events);
            }
            "tool.updated" if payload["kind"] == "started" => {
                if let Some(tool) = payload["toolName"].as_str() {
                    events.push(ProviderEvent::Activity {
                        text: format!("Running {tool}"),
                    });
                }
            }
            "turn.failed" => events.push(ProviderEvent::Failed {
                error: payload["error"].clone(),
            }),
            "turn.completed" => {
                if let Some(final_text) = payload["response"].as_str() {
                    self.finish_text(final_text, &mut events);
                }
                let outcome = match payload["resultType"].as_str() {
                    Some("success") => ProviderEvent::Completed,
                    Some("cancelled") => ProviderEvent::Interrupted {
                        reason: Some("ZCode cancelled the turn".into()),
                    },
                    other => ProviderEvent::Failed {
                        error: json!({"message": format!("ZCode ended the turn with {}", other.unwrap_or("no result type")), "details": payload}),
                    },
                };
                events.push(outcome);
            }
            _ => {}
        }
        events
    }

    fn finish_text(&mut self, final_text: &str, events: &mut Vec<ProviderEvent>) {
        let suffix = if let Some(suffix) = final_text.strip_prefix(&self.text) {
            suffix.to_owned()
        } else if self.text.ends_with(final_text) {
            return;
        } else {
            format!("\n\n{final_text}")
        };
        if !suffix.is_empty() {
            self.text.push_str(&suffix);
            events.push(ProviderEvent::TextDelta { text: suffix });
        }
    }

    fn delta(&mut self, source: &'static str, payload: &Value, events: &mut Vec<ProviderEvent>) {
        if let Some(delta) = payload["delta"].as_str().filter(|d| !d.is_empty())
            && *self.stream.get_or_insert(source) == source
        {
            self.text.push_str(delta);
            events.push(ProviderEvent::TextDelta { text: delta.into() });
        }
    }
}

pub(crate) fn app_server_command(argv: &[String]) -> bool {
    matches!(
        argv.get(1).map(String::as_str),
        Some("app-server" | "agent-server")
    )
}

pub(super) async fn run<F: Future<Output = Result<Option<Uuid>>>>(
    command: &[String],
    request: &Request,
    mut replies: mpsc::Receiver<OperatorReply>,
    _status: TeammateUpdates<'_>,
    mut observe: impl FnMut(ProviderEvent) -> F,
) -> Result<()> {
    if !app_server_command(command) {
        return headless::run(command, request, observe).await;
    }
    let mut peer = Connection::spawn_named("ZCode", command, &request.directory)?;
    let workspace = json!({"workspaceKey":request.directory, "workspacePath":request.directory});
    let saved = request.provider_thread_id.as_deref();
    let mut snapshot = match saved {
        Some(id) => {
            setup_call(
                &mut peer,
                "session/resume",
                json!({"sessionId":id, "workspace":workspace}),
            )
            .await?
        }
        None => setup_call(&mut peer, "session/create", json!({"workspace":workspace})).await?,
    };
    let session = check_session(&snapshot, saved, &request.directory)?;
    if let Some(model) = select_model(&snapshot, request.model.as_deref())? {
        snapshot = setup_call(
            &mut peer,
            "session/setModel",
            json!({
                "sessionId":session, "model":model, "persistAsWorkspaceLastUsed":false
            }),
        )
        .await?;
        check_session(&snapshot, Some(&session), &request.directory)?;
        ensure!(
            model_id(&snapshot["settings"]["model"]["current"]) == model_id(&model),
            "ZCode selected a different model"
        );
    }
    let subscribed = setup_call(
        &mut peer,
        "session/subscribe",
        json!({
            "sessionId":session, "deliveryKind":"desktop-continuous", "includeSnapshot": false
        }),
    )
    .await?;
    ensure!(
        subscribed["sessionId"] == session,
        "ZCode subscribed to a different session"
    );
    observe(ProviderEvent::Started {
        provider: Some("ZCode".into()),
        provider_thread_id: Some(session.clone()),
    })
    .await?;
    observe(readings(&snapshot)).await?;

    let mut live = LiveTurn {
        session: &session,
        input: &request.turn_id,
        turn: None,
        watermark: subscribed["eventSeq"]
            .as_u64()
            .context("missing ZCode subscription sequence")?,
        output: TurnOutput::default(),
        pending: HashMap::new(),
    };
    let sent = peer.request("session/send", json!({
        "sessionId":session, "inputId":request.turn_id, "content":prompt_parts(request).join("\n\n")
    })).await?.result();
    tokio::pin!(sent);
    let mut accepted = false;
    let mut terminal = None;
    while !accepted || terminal.is_none() {
        tokio::select! {
            biased;
            result = &mut sent, if !accepted => {
                let ack = result?;
                ensure!(ack["sessionId"] == session && ack["accepted"] == true, "ZCode did not accept the prompt");
                accepted = true;
            }
            frame = peer.next(), if terminal.is_none() => {
                let mut frame = frame?;
                let events = if let Some(id) = frame.id.take() {
                    live.reverse(&mut peer, frame, id).await?.into_iter().collect()
                } else {
                    live.notification(frame)
                };
                for event in events {
                    if matches!(event, ProviderEvent::Completed | ProviderEvent::Interrupted {..} | ProviderEvent::Failed {..}) {
                        terminal = Some(event);
                    } else {
                        observe(event).await?;
                    }
                }
            }
            Some(OperatorReply { reply, ack }) = replies.recv() => {
                let value = live.pending.get(&reply.id).context("unknown ZCode request")
                    .and_then(|(_, pending)| pending.response(&reply.decision));
                match value {
                    Ok(value) => {
                        peer.respond(&reply.id, value).await?;
                        live.pending.remove(&reply.id);
                        observe(ProviderEvent::RequestResolved { id: reply.id, reply: Some(reply.decision) }).await?;
                        let _ = ack.send(Ok(()));
                    }
                    Err(error) => { let _ = ack.send(Err(error)); }
                }
            }
        }
    }
    // The completed turn's usage lives in the session snapshot, independently of billing.
    let final_snapshot = setup_call(
        &mut peer,
        "session/read",
        json!({
            "sessionId":session, "messageLimit":1
        }),
    );
    if let Ok(Ok(snapshot)) = tokio::time::timeout(EXIT_GRACE, final_snapshot).await
        && snapshot["session"]["sessionId"] == session
    {
        observe(readings(&snapshot)).await?;
    }
    // EOF flushes the session for a future resume.
    peer.close_input();
    let _ = tokio::time::timeout(EXIT_GRACE, peer.wait_for_exit()).await;
    observe(terminal.expect("terminal event received")).await?;
    Ok(())
}
