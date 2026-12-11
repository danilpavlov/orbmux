//! One Claude Code stream-json session per Orbmux turn.
use super::{
    Decision, OperatorReply, Request,
    process::{EXIT_GRACE, PipeDrain, ProviderProcess, stderr_tail},
};
use crate::model::{
    ProviderEvent, check_text,
    lifecycle::{ReadingUpdate, RequestId, RequestKind},
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    future::Future,
    process::{ExitStatus, Stdio},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines},
    process::{ChildStdin, ChildStdout, Command},
    sync::mpsc,
};
use uuid::Uuid;

#[derive(Default)]
struct Output {
    partial: String,
    last_block: String,
    input_tokens: Option<u64>,
}

impl Output {
    fn delta(&mut self, text: &str, events: &mut Vec<ProviderEvent>) {
        if text.is_empty() {
            return;
        }
        let separate = self.partial.is_empty() && !self.last_block.is_empty();
        self.partial.push_str(text);
        events.push(ProviderEvent::TextDelta {
            text: if separate {
                format!("\n\n{text}")
            } else {
                text.into()
            },
        });
    }

    fn finish_block(&mut self) {
        if !self.partial.is_empty() {
            self.last_block = std::mem::take(&mut self.partial);
        }
    }

    fn snapshot(&mut self, text: &str, events: &mut Vec<ProviderEvent>) {
        // The CLI emits the complete assistant block alongside its stream events.
        if let Some(tail) = text.strip_prefix(&self.partial) {
            self.delta(tail, events);
        }
        self.finish_block();
    }

    fn usage(&mut self, usage: &Value, events: &mut Vec<ProviderEvent>) {
        if let Some(input) = usage["input_tokens"].as_u64() {
            let cached = usage["cache_read_input_tokens"].as_u64().unwrap_or(0);
            let created = usage["cache_creation_input_tokens"].as_u64().unwrap_or(0);
            self.input_tokens = Some(input.saturating_add(cached).saturating_add(created));
        }
        if let Some((input, output)) = self.input_tokens.zip(usage["output_tokens"].as_u64()) {
            events.push(ProviderEvent::Readings(ReadingUpdate {
                context_used: Some(Some(input.saturating_add(output))),
                ..Default::default()
            }));
        }
    }

    fn record(&mut self, frame: &Value) -> Result<Vec<ProviderEvent>> {
        let mut events = Vec::new();
        match frame["type"].as_str() {
            Some("stream_event") => {
                let event = &frame["event"];
                match event["type"].as_str() {
                    Some("message_start") => {
                        self.input_tokens = None;
                        self.usage(&event["message"]["usage"], &mut events);
                    }
                    Some("message_delta") => self.usage(&event["usage"], &mut events),
                    Some("content_block_start") => {
                        self.finish_block();
                        if let Some(text) = event["content_block"]["text"].as_str() {
                            self.delta(text, &mut events);
                        }
                    }
                    Some("content_block_delta") if event["delta"]["type"] == "text_delta" => {
                        self.delta(
                            event["delta"]["text"]
                                .as_str()
                                .context("missing Claude text delta")?,
                            &mut events,
                        );
                    }
                    _ => {}
                }
            }
            Some("assistant") => {
                let blocks = frame["message"]["content"]
                    .as_array()
                    .context("missing Claude assistant content")?;
                for block in blocks {
                    match block["type"].as_str() {
                        Some("text") => self.snapshot(
                            block["text"]
                                .as_str()
                                .context("missing Claude assistant text")?,
                            &mut events,
                        ),
                        Some("tool_use" | "server_tool_use") => {
                            if let Some(name) = block["name"].as_str() {
                                events.push(ProviderEvent::Activity {
                                    text: format!("Running {name}"),
                                });
                            }
                        }
                        _ => {}
                    }
                }
            }
            Some("result") => {
                if let Some(text) = frame["result"].as_str()
                    && !text.is_empty()
                    && text != self.last_block
                {
                    self.snapshot(text, &mut events);
                }
                // modelUsage counts tokens across a whole turn. Only its per-model limit
                // describes context occupancy, and only when this turn used one model.
                if let Some(models) = frame["modelUsage"].as_object()
                    && models.len() == 1
                    && let Some(limit) = models
                        .values()
                        .next()
                        .and_then(|m| m["contextWindow"].as_u64())
                        .filter(|&n| n > 0)
                {
                    events.push(ProviderEvent::Readings(ReadingUpdate {
                        context_limit: Some(Some(limit)),
                        ..Default::default()
                    }));
                }
            }
            _ => {}
        }
        Ok(events)
    }
}

struct Permission {
    input: Value,
    questions: Vec<String>,
}

impl Permission {
    fn open(request: &Value, id: RequestId) -> Result<(Self, ProviderEvent)> {
        let tool = request["tool_name"]
            .as_str()
            .context("missing Claude tool name")?;
        ensure!(
            request["input"].is_object(),
            "missing Claude tool arguments"
        );
        let input = &request["input"];
        let mut questions = Vec::new();
        let mut lines = Vec::new();
        let kind = if tool == "AskUserQuestion" {
            for entry in input["questions"]
                .as_array()
                .context("missing Claude questions")?
            {
                let question = entry["question"]
                    .as_str()
                    .context("missing Claude question text")?
                    .to_owned();
                ensure!(!questions.contains(&question), "duplicate Claude question");
                lines.push(question.clone());
                questions.push(question);
                for option in entry["options"].as_array().into_iter().flatten() {
                    if let Some(label) = option["label"].as_str() {
                        let description = option["description"].as_str().unwrap_or_default();
                        lines.push(format!("  {label}  {description}"));
                    }
                }
                if entry["multiSelect"] == true {
                    lines.push("You can choose several options, separated by commas.".into());
                }
            }
            ensure!(!questions.is_empty(), "empty Claude question request");
            if questions.len() > 1 {
                lines.push("Answer with a JSON object mapping each question to its answer.".into());
            }
            RequestKind::Question
        } else {
            lines.push(format!("Allow Claude Code to use {tool}?"));
            for key in ["description", "decision_reason", "blocked_path"] {
                if let Some(detail) = request[key].as_str() {
                    lines.push(detail.to_owned());
                }
            }
            lines.push(serde_json::to_string_pretty(input)?);
            RequestKind::Approval
        };
        Ok((
            Self {
                input: input.clone(),
                questions,
            },
            ProviderEvent::Request {
                kind,
                id,
                text: lines.join("\n"),
                approval_choices: Default::default(),
            },
        ))
    }

    fn answer(&self, action: &Decision) -> Result<Value> {
        match action {
            Decision::Approve if self.questions.is_empty() => {
                Ok(json!({"behavior":"allow", "updatedInput":self.input}))
            }
            Decision::Decline if self.questions.is_empty() => {
                Ok(json!({"behavior":"deny", "message":"The operator declined this tool call."}))
            }
            Decision::Answer { text } if !self.questions.is_empty() => {
                let answers = match self.questions.as_slice() {
                    [question] => HashMap::from([(question.clone(), text.to_owned())]),
                    _ => serde_json::from_str::<HashMap<String, String>>(text)
                        .context("supply a JSON object mapping each question to its answer")?,
                };
                ensure!(
                    answers.len() == self.questions.len(),
                    "answer every Claude question"
                );
                for question in &self.questions {
                    check_text(
                        answers
                            .get(question)
                            .with_context(|| format!("missing answer for {question}"))?,
                    )?;
                }
                let mut input = self.input.clone();
                input["answers"] = json!(answers);
                Ok(json!({"behavior":"allow", "updatedInput":input}))
            }
            _ => bail!("response does not match this Claude request"),
        }
    }
}

struct Connection<'a> {
    process: &'a ProviderProcess,
    input: ChildStdin,
    output: Lines<BufReader<ChildStdout>>,
    drain: PipeDrain,
}

impl Connection<'_> {
    async fn write(&mut self, frame: Value) -> Result<()> {
        let mut bytes = serde_json::to_vec(&frame)?;
        bytes.push(b'\n');
        tokio::select! {
            result = self.input.write_all(&bytes) => result.context("writing a Claude Code frame"),
            status = self.process.wait() => bail!("Claude Code exited while reading input ({})", status?),
        }
    }

    async fn next(&mut self) -> Result<String> {
        self.drain
            .io(self.process, self.output.next_line())
            .await
            .transpose()?
            .flatten()
            .context("Claude Code closed stdout before reporting a result")
    }

    async fn close(self) -> Result<Option<ExitStatus>> {
        // EOF asks Claude to flush its transcript. It can still write shutdown notifications.
        drop(self.input);
        let mut output = self.output.into_inner();
        let mut sink = tokio::io::sink();
        let shutdown = async {
            tokio::select! {
                status = self.process.wait() => status,
                _ = tokio::io::copy(&mut output, &mut sink) => self.process.wait().await,
            }
        };
        match tokio::time::timeout(EXIT_GRACE, shutdown).await {
            Ok(status) => status.map(Some),
            Err(_) => {
                self.process.terminate();
                self.process.wait().await?;
                Ok(None)
            }
        }
    }
}

fn failure(mut frame: Value) -> Value {
    let errors = frame["errors"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join("\n");
    let message = if errors.is_empty() {
        frame["result"]
            .as_str()
            .filter(|s| !s.is_empty())
            .or(frame["subtype"].as_str())
            .unwrap_or("Claude Code reported a failed turn")
            .into()
    } else {
        errors
    };
    // Keep Claude's diagnostic fields with the message shown in the thread summary.
    let mut error = json!({"message":message});
    for key in [
        "subtype",
        "is_error",
        "errors",
        "result",
        "api_error_status",
        "terminal_reason",
        "stop_reason",
    ] {
        if let Some(value) = frame.get_mut(key) {
            error[key] = value.take();
        }
    }
    error
}

async fn exchange<F: Future<Output = Result<Option<Uuid>>>>(
    peer: &mut Connection<'_>,
    request: &Request,
    session: &str,
    mut replies: mpsc::Receiver<OperatorReply>,
    prompt: String,
    observe: &mut impl FnMut(ProviderEvent) -> F,
) -> Result<ProviderEvent> {
    let mut prompt = Some(prompt);
    let mut started = false;
    let mut output = Output::default();
    let mut permissions: HashMap<RequestId, Option<Permission>> = HashMap::new();
    peer.write(
        json!({"type":"control_request", "request_id":"init", "request":{"subtype":"initialize"}}),
    )
    .await?;
    let initialize = tokio::time::sleep(Duration::from_secs(90));
    tokio::pin!(initialize);
    loop {
        let line = tokio::select! {
            line = peer.next() => line?,
            () = &mut initialize, if prompt.is_some() => bail!("timed out initializing Claude Code"),
            Some(OperatorReply { reply, ack }) = replies.recv() => {
                let decision = permissions.get(&reply.id).and_then(Option::as_ref)
                    .filter(|_| reply.turn_id == request.turn_id).context("this Claude Code request is closed")
                    .and_then(|permission| permission.answer(&reply.decision));
                let response = match decision {
                    Ok(response) => response,
                    Err(error) => { let _ = ack.send(Err(error)); continue; }
                };
                peer.write(json!({"type":"control_response","response":{"subtype":"success","request_id":reply.id,"response":response}})).await?;
                permissions.insert(reply.id.clone(), None);
                observe(ProviderEvent::RequestResolved { id:reply.id, reply:Some(reply.decision) }).await?;
                let _ = ack.send(Ok(()));
                continue;
            }
        };
        let frame: Value = serde_json::from_str(&line).context("invalid Claude Code JSON frame")?;
        let kind = frame["type"]
            .as_str()
            .context("missing Claude Code frame type")?;
        match kind {
            "control_response" if frame["response"]["request_id"] == "init" => {
                let response = &frame["response"];
                ensure!(
                    response["subtype"] == "success",
                    "Claude Code initialization failed: {}",
                    response["error"]
                );
                let content = prompt
                    .take()
                    .context("duplicate Claude Code initialization response")?;
                peer.write(
                    json!({"type":"user","session_id":session,"parent_tool_use_id":null,
                        "message":{"role":"user","content":content}}),
                )
                .await?;
            }
            "control_request" => {
                let id = RequestId::Text(
                    frame["request_id"]
                        .as_str()
                        .context("missing Claude control request ID")?
                        .into(),
                );
                let control = &frame["request"];
                if control["subtype"] != "can_use_tool" {
                    peer.write(json!({"type":"control_response","response":{"subtype":"error","request_id":id,
                            "error":format!("Unsupported Claude Code control request {}", control["subtype"])}})).await?;
                    continue;
                }
                let (permission, event) = Permission::open(control, id.clone())?;
                ensure!(
                    permissions.insert(id, Some(permission)).is_none(),
                    "Claude Code reused a request ID"
                );
                observe(event).await?;
            }
            "control_cancel_request" => {
                if let Some(id) = frame["request_id"]
                    .as_str()
                    .map(|s| RequestId::Text(s.into()))
                    && permissions.get_mut(&id).and_then(Option::take).is_some()
                {
                    observe(ProviderEvent::RequestResolved { id, reply: None }).await?;
                }
            }
            _ if !frame["parent_tool_use_id"].is_null() || frame["isReplay"] == true => {}
            "system" | "assistant" | "stream_event" | "result" => {
                if kind == "result"
                    && matches!(
                        frame["terminal_reason"].as_str(),
                        Some("aborted_streaming" | "aborted_tools")
                    )
                {
                    break Ok(ProviderEvent::Interrupted {
                        reason: Some("Claude Code interrupted the turn".into()),
                    });
                }
                if kind == "result" && (frame["subtype"] != "success" || frame["is_error"] == true)
                {
                    break Ok(ProviderEvent::Failed {
                        error: failure(frame),
                    });
                }
                if let Some(id) = frame["session_id"].as_str() {
                    ensure!(id == session, "Claude Code returned a different session");
                }
                let init = kind == "system" && frame["subtype"] == "init";
                if (init || kind == "result") && !started {
                    ensure!(
                        frame["session_id"] == session,
                        "missing Claude Code session ID"
                    );
                    observe(ProviderEvent::Started {
                        provider: Some("Claude Code".into()),
                        provider_thread_id: Some(session.to_owned()),
                    })
                    .await?;
                    started = true;
                }
                if init && let Some(model) = frame["model"].as_str() {
                    observe(ProviderEvent::Readings(ReadingUpdate {
                        model: Some(Some(model.into())),
                        ..Default::default()
                    }))
                    .await?;
                }
                for event in output.record(&frame)? {
                    observe(event).await?;
                }
                if kind == "result" {
                    ensure!(
                        prompt.is_none(),
                        "Claude Code returned a result before receiving the prompt"
                    );
                    break Ok(ProviderEvent::Completed);
                }
            }
            _ => {}
        }
    }
}

pub(super) async fn run<F: Future<Output = Result<Option<Uuid>>>>(
    argv: &[String],
    request: &Request,
    replies: mpsc::Receiver<OperatorReply>,
    prompt: String,
    mut observe: impl FnMut(ProviderEvent) -> F,
) -> Result<()> {
    let (program, args) = argv
        .split_first()
        .context("missing Claude Code executable")?;
    let mut command = Command::new(program);
    command.args(args).args([
        "--print",
        "--verbose",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--include-partial-messages",
        "--permission-prompt-tool",
        "stdio",
    ]);
    let session = match &request.provider_thread_id {
        Some(id) => {
            command.arg("--resume").arg(id);
            id.clone()
        }
        None => {
            let id = Uuid::new_v4().to_string();
            command.arg("--session-id").arg(&id);
            id
        }
    };
    if let Some(model) = &request.model {
        command.arg("--model").arg(model);
    }
    let (process, (stdin, stdout, stderr)) = ProviderProcess::spawn(
        command
            .current_dir(&request.directory)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped()),
        |child| (child.stdin.take(), child.stdout.take(), child.stderr.take()),
    )
    .with_context(|| format!("starting Claude Code ({program})"))?;
    let input = stdin.context("opening Claude Code stdin")?;
    let output = BufReader::new(stdout.context("opening Claude Code stdout")?).lines();
    let stderr = stderr.context("opening Claude Code stderr")?;

    // Keep stdin open for permission answers. EOF after the result lets Claude flush the transcript.
    let close = async {
        let mut peer = Connection {
            process: &process,
            input,
            output,
            drain: PipeDrain::default(),
        };
        let outcome = exchange(&mut peer, request, &session, replies, prompt, &mut observe).await;
        (outcome, peer.close().await)
    };
    let ((outcome, status), stderr) = tokio::join!(close, stderr_tail(&process, stderr));
    let status = status?;
    let stderr = stderr.unwrap_or_else(|error| error.to_string());
    // Keep an explicit terminal error even when the CLI also exits nonzero.
    if let Some(status) = status.filter(|s| !s.success()) {
        match outcome {
            Ok(ProviderEvent::Completed) => bail!("Claude Code exited with {status}: {stderr}"),
            Err(error) => {
                return Err(error.context(format!("Claude Code exited with {status}: {stderr}")));
            }
            _ => {}
        }
    }
    observe(outcome?).await?;
    Ok(())
}
