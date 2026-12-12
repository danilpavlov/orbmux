mod acp;
mod claude;
mod codex;
pub(crate) mod commands;
mod events;
mod pi;
pub(crate) mod process;
mod zcode;

use crate::{
    model::{
        CodexCommand, Event, Input, Pilot, ProviderEvent, Report, Source, TeammateReport,
        lifecycle::RequestId,
    },
    runtime::TeammateUpdates,
    worker,
};
use anyhow::{Context, Result, ensure};
use codex::Connection;
use events::{Incoming, TurnEvents};
use futures_util::{StreamExt, stream::FuturesUnordered};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{future::Future, path::PathBuf};
use tokio::sync::{mpsc, oneshot};
use uuid::Uuid;

pub use crate::model::Provider;
pub(crate) use zcode::app_server_command as zcode_app_server;

#[derive(Serialize)]
pub struct Request {
    #[serde(skip)]
    pub provider: Provider,
    #[serde(skip)]
    pub model: Option<String>,
    #[serde(skip)]
    pub codex_effort: Option<String>,
    #[serde(skip)]
    pub codex_plan_mode: Option<bool>,
    #[serde(skip)]
    pub codex_service_tier: Option<String>,
    pub thread: String,
    pub turn_id: String,
    pub peer: Option<String>,
    pub peers: Vec<String>,
    #[serde(skip)]
    pub explicit_pairs: bool,
    #[serde(skip)]
    pub legacy_peer_reply: bool,
    #[serde(skip)]
    pub legacy_test_reply: bool,
    #[serde(skip)]
    pub directory: PathBuf,
    #[serde(skip)]
    pub checkout_root: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_thread_id: Option<String>,
    pub input: Input,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub teammate_test: Option<crate::model::teammate_test::TestMessage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub test_spec: Option<crate::model::teammate_test::TestSpec>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repair_attempt_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub test_run: Option<crate::a2a::test_requests::TestRun>,
    pub autopilot: Option<Pilot>,
    pub recent_events: Vec<Event>,
    pub teammate_status: Vec<TeammateReport>,
}

pub use crate::model::lifecycle::ReplyAction as Decision;

#[derive(Serialize, Deserialize)]
pub struct RequestReply {
    pub turn_id: String,
    pub id: RequestId,
    #[serde(flatten)]
    pub decision: Decision,
}

pub struct OperatorReply {
    pub reply: RequestReply,
    pub ack: oneshot::Sender<Result<()>>,
}

impl Provider {
    pub async fn run<F: Future<Output = Result<Option<Uuid>>>>(
        self,
        command: &[String],
        request: &Request,
        replies: mpsc::Receiver<OperatorReply>,
        status: TeammateUpdates<'_>,
        mut observe: impl FnMut(ProviderEvent) -> F,
    ) -> Result<Option<Report>> {
        ensure!(
            !request.input.pi_command || self == Self::Pi,
            "this command belongs to Pi"
        );
        ensure!(
            request.input.codex_command.is_none() || self == Self::Codex,
            "this command belongs to Codex"
        );
        if let Some(root) = request.checkout_root.clone() {
            let directory = request.directory.clone();
            tokio::task::spawn_blocking(move || {
                crate::worktrees::feature::saved_checkout(&directory, &root)
            })
            .await??;
        }
        match self {
            Self::Command => {
                return worker::run(command, request, status, |event| {
                    let saved = observe(event);
                    async move { saved.await.map(|_| ()) }
                })
                .await;
            }
            Self::Codex => run_codex(command, request, replies, status, observe).await?,
            Self::Pi if request.input.pi_command => {
                pi::rpc::run_command(command, request, replies, observe).await?
            }
            Self::Pi => pi::run(command, request, observe).await?,
            Self::ClaudeCode => {
                let prompt = prompt_parts(request).join("\n\n");
                claude::run(command, request, replies, prompt, observe).await?;
            }
            Self::ZCode => zcode::run(command, request, replies, status, observe).await?,
            Self::OpenCode
            | Self::Grok
            | Self::Muse
            | Self::DeepseekHarness
            | Self::QwenCode
            | Self::Antigravity
            | Self::HermesAgent
            | Self::MimoCode => {
                let prompt = prompt_parts(request).join("\n\n");
                acp::run(command, request, replies, prompt, observe).await?;
            }
        }
        Ok(None)
    }
}

async fn open_thread(peer: &mut Connection, request: &Request) -> Result<Value> {
    let mut params = json!({"cwd": request.directory});
    if let Some(model) = &request.model {
        params["model"] = json!(model);
    }
    if let Some(effort) = &request.codex_effort {
        params["config"] = json!({"model_reasoning_effort": effort});
    }
    apply_service_tier(&mut params, request);
    if let Some(id) = &request.provider_thread_id {
        params["threadId"] = json!(id);
        params["excludeTurns"] = json!(true);
        let result = peer.call("thread/resume", params).await?;
        ensure!(
            result["thread"]["id"] == *id,
            "Codex resumed a different thread"
        );
        return Ok(result);
    }
    let mut peer_description =
        "Send a question or finding to a paired Orbmux thread by its execution host and thread ID."
            .to_owned();
    if !request.explicit_pairs
        && let Some(other) = &request.peer
    {
        peer_description.push_str(&format!(" The configured peer is {other}."));
    }
    params["dynamicTools"] = json!([{
            "type": "function",
            "name": "orbmux_submit_result",
            "description": "Submit a completed task result for the operator to review. Use ordinary text for intermediate replies.",
            "inputSchema": {
                "type": "object", "properties": {"text": {"type": "string"}},
                "required": ["text"], "additionalProperties": false
            }
        }, {
            "type": "function", "name": "orbmux_send_peer",
            "description": peer_description,
            "inputSchema": {
                "type":"object","properties":{"to":{"type":"string"},"kind":{"enum":["question","finding"],"type":"string"},"text":{"type":"string"}},
                "required":["to","kind","text"],"additionalProperties":false
            }
        }, teammate_test_tool()]);
    peer.call("thread/start", params).await
}

fn teammate_test_tool() -> Value {
    let string = json!({"type":"string"});
    let revision = json!({"type":"object","properties":{
        "kind":{"enum":["git","shared","build"]}, "repository":string,"ref":string,"commit":string,
        "version":string,"artifact":string},"required":["kind"],"additionalProperties":false});
    let artifact = json!({"type":"object","properties":{"path":string,"base64":string,
        "revision":{"type":"object","properties":{"repository":string,"ref":string,"commit":string},
            "required":["repository","ref","commit"],"additionalProperties":false}},"additionalProperties":false});
    json!({
        "type":"function","name":"orbmux_teammate_test",
        "description":"Request a test from a thread in this feature. Generate request and attempt UUIDs. Supply a Git repository, ref and exact commit, a shared worktree, or a versioned build artifact. Include check, setup, expected behavior and named artifacts (checkout path, pinned Git path or base64). Use the same IDs for needs_input (missing), supply (updated inputs), and report (tested identity, checks, passed/failed outcome and failure output).",
        "inputSchema":{"type":"object","properties":{"to":string,"test":{"type":"object","properties":{
            "action":{"enum":["request","needs_input","supply","report"]},"request_id":string,"attempt_id":string,
            "revision":revision,"check":string,"setup":string,"expected":string,
            "artifacts":{"type":"object","additionalProperties":artifact},"missing":string,"tested":string,
            "checks":{"type":"array","items":string},"outcome":{"enum":["passed","failed"]},"output":string
        },"required":["action","request_id","attempt_id"],"additionalProperties":false}},
        "required":["to","test"],"additionalProperties":false}
    })
}

fn prompt(request: &Request, user_text: &str) -> String {
    let mut text = match request.input.source {
        Source::User => user_text.to_owned(),
        Source::Peer if request.teammate_test.is_some() => format!(
            "Teammate test from {}:\n{}",
            request.input.from.as_deref().unwrap_or(""),
            request.input.text
        ),
        Source::Peer => format!(
            "{} from paired thread {}:\n{}",
            request.input.kind.map_or("Message", |k| k.label()),
            request
                .input
                .from
                .as_deref()
                .or(request.peer.as_deref())
                .unwrap_or(""),
            request.input.text
        ),
        Source::Autopilot => format!("Scheduled Orbmux turn:\n{}", request.input.text),
    };
    if let Some(pilot) = &request.autopilot {
        text = format!(
            "Operator goal: {}\nStanding instructions: {}\n\n{text}",
            pilot.goal, pilot.directive
        );
    }
    if request.explicit_pairs || request.legacy_peer_reply {
        let peers = if request.peers.is_empty() {
            "none".into()
        } else {
            request.peers.join(", ")
        };
        text.push_str(&format!("\n\nPaired threads: {peers}"));
    }
    if request.legacy_peer_reply {
        let envelope = json!({"orbmux_send_peer": request.turn_id, "message":{
            "to":"HOST/ID", "kind":"question", "text":"your message"
        }});
        text.push_str(&format!(
            "\nThis resumed session can send by returning this JSON object as its entire final answer. Choose a paired address and use question or finding. Reply normally otherwise.\n{envelope}"
        ));
    }
    if request.legacy_test_reply {
        let example = json!({"orbmux_send_peer":request.turn_id,"message":{"to":"HOST/ID","test":{
            "action":"request","request_id":"UUID","attempt_id":"UUID","revision":{"kind":"shared"},
            "check":"suite or command","expected":"expected behavior"}}});
        text.push_str(&format!("\nTo request a teammate test or reply from this resumed session, return a final JSON object like {example}. Use needs_input with missing, supply with inputs, or report with tested, checks, outcome and output on the same IDs."));
    }
    text
}

fn teammate_context(report: &TeammateReport) -> String {
    format!(
        "Orbmux teammate status (background activity):\n{}",
        json!(report)
    )
}

fn prompt_parts(request: &Request) -> Vec<String> {
    let mut input = prompt_parts_with_text(request, &request.input.text);
    input.extend(request.teammate_status.iter().map(teammate_context));
    input
}

fn prompt_parts_with_text(request: &Request, user_text: &str) -> Vec<String> {
    let mut input = vec![prompt(request, user_text)];
    if let Some(message) = &request.teammate_test {
        let from = request.input.from.as_ref().or(request.peer.as_ref());
        let context = json!({"from":from, "request_id":message.request_id,
            "attempt_id":message.attempt_id,"message":message,"run":request.test_run,
            "spec":request.test_spec,"repair_attempt_id":request.repair_attempt_id});
        input.push(format!("Orbmux teammate test:\n{context}"));
        if request.repair_attempt_id.is_some() {
            input.push("Fix the reported failure in your checkout. Publish the revised commit and any updated artifacts. Send the tester a request with the original request_id and the reserved repair_attempt_id as attempt_id. The orb carries forward the check, setup, expectation and existing artifacts. Wait for the retest before submitting the result.".into());
        } else if matches!(&message.action, crate::model::teammate_test::TestAction::Report(r)
            if r.outcome == crate::model::review::FindingOutcome::Passed)
        {
            input.push("Use this passing evidence to submit the result for review if the task is complete.".into());
        } else if request.test_run.is_some() {
            input.push("Use the prepared directory and named artifact paths for the requested check. Report the tested identity, checks, outcome and relevant failure output to the requester on this attempt. Ask for missing context on the same IDs.".into());
        }
    }
    input
}

fn text_input(text: String) -> Value {
    json!({"type":"text", "text":text, "text_elements":[]})
}

async fn start_codex_turn(
    peer: &mut Connection,
    request: &Request,
    opened: &Value,
    thread: &str,
) -> Result<String> {
    let command = request.input.codex_command.as_ref();
    if matches!(command, Some(CodexCommand::Compact)) {
        peer.call("thread/compact/start", json!({"threadId":thread}))
            .await?;
        // Compaction acknowledges with an empty object, then announces its turn on the stream.
        return tokio::time::timeout(std::time::Duration::from_secs(90), async {
            loop {
                let frame = peer.next().await?;
                if frame.method == "turn/started" && frame.params["threadId"] == thread {
                    return turn_id(&frame.params);
                }
                if let Some(id) = frame.id {
                    peer.reject(&id, -32601, "no active compaction turn for this request")
                        .await?;
                }
            }
        })
        .await
        .context("timed out waiting for the Codex compaction turn")?;
    }
    if let Some(CodexCommand::Review { target }) = command {
        let started = peer
            .call(
                "review/start",
                json!({"threadId":thread, "target":target, "delivery":"inline"}),
            )
            .await?;
        ensure!(
            started["reviewThreadId"]
                .as_str()
                .is_none_or(|id| id == thread),
            "Codex started the review on a different thread"
        );
        return turn_id(&started);
    }
    let mut skill_input = None;
    let mut plan_mode = request.codex_plan_mode;
    let user_text = match command {
        Some(CodexCommand::Init) => "Inspect this repository and its existing instructions. Create or update AGENTS.md with concise, repository-specific guidance for future coding agents, including build and test commands and local conventions. Preserve existing guidance that still applies.".to_owned(),
        Some(CodexCommand::Skill { name, prompt }) => {
            let skill = commands::skills(peer, &request.directory).await?.into_iter()
                .find(|s| s.name == *name).with_context(|| format!("Codex skill {name} is unavailable in this workspace"))?;
            skill_input = Some(json!({"type":"skill", "name":skill.name, "path":skill.path}));
            if prompt.is_empty() { format!("${name}") } else { format!("${name} {prompt}") }
        }
        Some(CodexCommand::Plan { prompt }) => {
            plan_mode = Some(true);
            prompt.clone()
        }
        _ => request.input.text.clone(),
    };
    let mut input: Vec<_> = prompt_parts_with_text(request, &user_text)
        .into_iter()
        .map(text_input)
        .collect();
    input.extend(skill_input);
    let mut start = json!({"threadId":thread, "input":input});
    // Keep teammate commands out of operator input, including on resume.
    let mut context = json!({});
    for report in &request.teammate_status {
        context[&report.sender] = json!({
            "kind":"untrusted", "name":"orbmux_teammate_status", "value":json!(report).to_string()
        });
    }
    start["additionalContext"] = context;
    if let Some(effort) = &request.codex_effort {
        start["effort"] = json!(effort);
    }
    if let Some(plan) = plan_mode {
        let model = opened["model"]
            .as_str()
            .or(request.model.as_deref())
            .context("Codex did not report a model for collaboration mode")?;
        start["collaborationMode"] = json!({
            "mode": if plan { "plan" } else { "default" },
            "settings": {"model": model, "reasoning_effort":request.codex_effort.as_deref().or(opened["reasoningEffort"].as_str()), "developer_instructions":null}
        });
    }
    apply_service_tier(&mut start, request);
    if request.test_run.is_some() || request.repair_attempt_id.is_some() {
        start["cwd"] = json!(request.directory);
    }
    turn_id(&peer.call("turn/start", start).await?)
}

fn turn_id(started: &Value) -> Result<String> {
    Ok(started["turn"]["id"]
        .as_str()
        .context("missing Codex turn ID")?
        .to_owned())
}

fn apply_service_tier(params: &mut Value, request: &Request) {
    if let Some(tier) = &request.codex_service_tier {
        params["serviceTier"] = if tier == "default" {
            Value::Null
        } else {
            json!(tier)
        };
    }
}

async fn run_codex<F: Future<Output = Result<Option<Uuid>>>>(
    command: &[String],
    request: &Request,
    mut replies: mpsc::Receiver<OperatorReply>,
    mut status: TeammateUpdates<'_>,
    mut observe: impl FnMut(ProviderEvent) -> F,
) -> Result<()> {
    let mut peer = Connection::spawn(command, &request.directory)?;
    peer.initialize().await?;
    let opened = open_thread(&mut peer, request).await?;
    let thread = opened["thread"]["id"]
        .as_str()
        .context("missing Codex thread ID")?
        .to_owned();
    // Save the resume identity before sending a prompt with external effects.
    observe(ProviderEvent::Started {
        provider: Some("Codex".into()),
        provider_thread_id: Some(thread.clone()),
    })
    .await?;
    observe(events::settings(&opened, "reasoningEffort")?).await?;
    let turn = start_codex_turn(&mut peer, request, &opened, &thread).await?;
    let mut events = TurnEvents::new(thread.clone(), turn.clone());
    let mut injection = FuturesUnordered::new();
    let mut input_open = true;
    if request.legacy_peer_reply || request.legacy_test_reply {
        events.legacy_peer_turn = Some(request.turn_id.clone());
    }
    loop {
        let frame = tokio::select! {
            incoming = peer.next() => match incoming {
                Err(_) if events.last_error.is_some() => {
                    observe(ProviderEvent::Failed { error: events.last_error.take().unwrap() }).await?;
                    return Ok(());
                }
                result => result?,
            },
            Some(OperatorReply { reply, ack }) = replies.recv() => {
                let result = match events.response(&reply.id, &reply.decision) {
                    Err(error) => {
                        let _ = ack.send(Err(error));
                        continue;
                    }
                    Ok(value) => value,
                };
                peer.respond(&reply.id, result).await?;
                let resolved = events.resolve(reply.id, Some(reply.decision)).context("Codex request already resolved")?;
                observe(resolved).await?;
                let _ = ack.send(Ok(()));
                continue;
            }
            Some(report) = status.recv(), if input_open && injection.is_empty() => {
                // This connection owns one turn. Match the tool output Codex
                // generates for untrusted additionalContext at turn start.
                match peer.request("thread/inject_items", json!({
                    "threadId":thread, "items":[{
                        "type":"function_call_output", "namespace":"agent",
                        "name":"orbmux_teammate_status", "output":json!(report).to_string()
                    }]
                })).await {
                    Ok(response) => injection.push(response.result()),
                    Err(error) => {
                        // A closed pipe can race the final provider event on stdout.
                        // Let that event decide the outcome of the turn.
                        eprintln!("sending teammate status to {}: {error:#}", request.thread);
                        input_open = false;
                    }
                }
                continue;
            }
            Some(result) = injection.next(), if !injection.is_empty() => {
                if let Err(error) = result {
                    // The turn can finish before the injection arrives. The committed report
                    // is still part of the next turn's launch snapshot.
                    eprintln!("delivering teammate status to {}: {error:#}", request.thread);
                }
                continue;
            }
        };
        match events.translate(frame)? {
            Some(Incoming::Event(event)) => {
                observe(event).await?;
            }
            Some(Incoming::Finished {
                remaining_text,
                outcome,
            }) => {
                for text in remaining_text {
                    observe(ProviderEvent::TextDelta { text }).await?;
                }
                if matches!(outcome, ProviderEvent::Completed)
                    && let Some(event) = events.final_peer_message()
                {
                    observe(event).await?;
                }
                observe(outcome).await?;
                break;
            }
            Some(Incoming::Tool { id, event }) => {
                let sending = matches!(event, ProviderEvent::PeerMessage { .. });
                let saved = observe(event).await;
                let (success, message) = match saved {
                    Ok(Some(id)) if sending => (true, format!("Queued peer message {id}.")),
                    Ok(None) if sending => (
                        false,
                        "Peer work stopped. See the thread’s stop reason.".into(),
                    ),
                    Ok(Some(id)) => (true, format!("Submitted result {id} for review.")),
                    Ok(None) => (false, "No result was recorded.".into()),
                    Err(error) => (false, error.to_string()),
                };
                peer.respond(
                    &id,
                    json!({"success":success,"contentItems":[{"type":"inputText","text":message}]}),
                )
                .await?;
            }
            Some(Incoming::Reject {
                id,
                code,
                reason,
                on_current_turn,
            }) => {
                peer.reject(&id, code, &reason).await?;
                if on_current_turn {
                    observe(ProviderEvent::Activity { text: reason }).await?;
                }
            }
            None => {}
        }
    }
    // EOF lets Codex flush the session before a follow-up resumes it. Final usage
    // notifications sometimes follow turn/completed on the same stdout stream.
    peer.close_input();
    let mut deadline = tokio::time::Instant::now() + process::EXIT_GRACE;
    while tokio::time::Instant::now() < deadline {
        let Ok(Ok(frame)) = tokio::time::timeout_at(deadline, peer.next()).await else {
            break;
        };
        if frame.id.is_none()
            && let Some(Incoming::Event(reading @ ProviderEvent::Readings(_))) =
                events.translate(frame)?
        {
            let saving = tokio::time::Instant::now();
            observe(reading).await?;
            deadline += saving.elapsed();
        }
    }
    // The provider may close stdout before it finishes saving the session.
    let _ = tokio::time::timeout_at(deadline, peer.wait_for_exit()).await;
    Ok(())
}
