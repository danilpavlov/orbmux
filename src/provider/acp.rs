//! ACP v1 over stdio. Each provider process serves exactly one Orbmux turn.
use super::{
    Decision, OperatorReply, Provider, Request, RequestReply,
    process::{EXIT_GRACE, PipeDrain, ProviderProcess, stderr_tail},
};
use crate::model::{
    ProviderEvent,
    lifecycle::{ApprovalChoices, ReadingUpdate, RequestId, RequestKind},
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{collections::HashMap, future::Future, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines},
    process::{ChildStdin, ChildStdout, Command},
    sync::mpsc,
    time::{Instant, timeout, timeout_at},
};
use uuid::Uuid;

enum Frame {
    Response(Result<Value, Value>),
    Incoming {
        method: String,
        params: Value,
        id: Option<RequestId>,
    },
}

#[derive(Debug)]
struct RpcError(Value);

impl std::fmt::Display for RpcError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(&self.0, formatter)
    }
}

impl std::error::Error for RpcError {}

struct Connection<'a> {
    process: &'a ProviderProcess,
    input: Option<ChildStdin>,
    output: Lines<BufReader<ChildStdout>>,
    drain: PipeDrain,
    next_id: u64,
}

impl Connection<'_> {
    async fn write(&mut self, frame: Value) -> Result<()> {
        let mut bytes = serde_json::to_vec(&frame)?;
        bytes.push(b'\n');
        let input = self.input.as_mut().context("ACP stdin is closed")?;
        tokio::select! {
            result = input.write_all(&bytes) => result.context("writing ACP stdio frame"),
            status = self.process.wait() => bail!("ACP agent exited while writing ({})", status?),
        }
    }

    async fn request(&mut self, method: &str, params: Value) -> Result<u64> {
        let id = self.next_id;
        self.next_id += 1;
        self.write(json!({"jsonrpc":"2.0", "id":id, "method":method, "params":params}))
            .await?;
        Ok(id)
    }

    async fn respond(&mut self, id: &RequestId, result: Value) -> Result<()> {
        self.write(json!({"jsonrpc":"2.0", "id":id, "result":result}))
            .await
    }

    async fn reject(&mut self, id: &RequestId, code: i32, message: &str) -> Result<()> {
        self.write(json!({"jsonrpc":"2.0", "id":id, "error":{"code":code, "message":message}}))
            .await
    }

    async fn next(&mut self, expected: u64) -> Result<Frame> {
        let line = self
            .drain
            .io(self.process, self.output.next_line())
            .await
            .context("ACP agent exited with stdout still open")??
            .context("ACP agent closed stdout before responding")?;
        let mut frame: Value = serde_json::from_str(&line).context("invalid ACP stdio frame")?;
        ensure!(frame["jsonrpc"] == "2.0", "invalid ACP JSON-RPC version");
        // Client and agent request IDs have independent namespaces.
        if let Some(method) = frame.get("method") {
            let method = method.as_str().context("invalid ACP method")?.to_owned();
            let id = frame
                .get_mut("id")
                .map(|v| serde_json::from_value(v.take()))
                .transpose()
                .context("invalid ACP request ID")?;
            return Ok(Frame::Incoming {
                method,
                params: frame["params"].take(),
                id,
            });
        }
        ensure!(
            frame["id"].as_u64() == Some(expected),
            "unexpected ACP response ID"
        );
        if let Some(error) = frame.get_mut("error") {
            return Ok(Frame::Response(Err(error.take())));
        }
        Ok(Frame::Response(Ok(frame
            .get_mut("result")
            .context("missing ACP response result")?
            .take())))
    }

    async fn setup_call(&mut self, method: &str, params: Value) -> Result<Value> {
        let setup = async {
            let id = self.request(method, params).await?;
            loop {
                match self.next(id).await? {
                    Frame::Response(Ok(result)) => return Ok::<_, anyhow::Error>(result),
                    Frame::Response(Err(error)) => return Err(RpcError(error).into()),
                    Frame::Incoming {
                        method,
                        id: Some(id),
                        ..
                    } => {
                        if method == "session/request_permission" {
                            self.respond(&id, cancelled()).await?;
                        } else {
                            self.reject(&id, -32601, "Unsupported ACP client method")
                                .await?;
                        }
                    }
                    // session/load replays the transcript before its response. Process
                    // these frames in wire order and never append them to the new turn.
                    Frame::Incoming { id: None, .. } => {}
                }
            }
        };
        timeout(Duration::from_secs(90), setup)
            .await
            .with_context(|| format!("timed out waiting for ACP {method}"))?
            .with_context(|| format!("ACP {method}"))
    }
}

fn model_option(settings: &Value) -> Option<&Value> {
    settings["configOptions"].as_array()?.iter().find(|option| {
        option["type"] == "select"
            && (option["category"] == "model"
                || (option["category"].is_null() && option["id"] == "model"))
    })
}

fn current_model(settings: &Value) -> Option<&str> {
    model_option(settings)
        .and_then(|option| option["currentValue"].as_str())
        .or_else(|| settings["models"]["currentModelId"].as_str())
}

async fn select_model(
    peer: &mut Connection<'_>,
    session: &str,
    settings: &Value,
    requested: Option<&str>,
) -> Result<Option<String>> {
    let current = current_model(settings);
    let Some(model) = requested.filter(|requested| Some(*requested) != current) else {
        return Ok(current.map(str::to_owned));
    };
    if let Some(option) = model_option(settings) {
        let id = option["id"]
            .as_str()
            .context("missing ACP model selector ID")?;
        let options = option["options"]
            .as_array()
            .context("missing ACP model choices")?;
        ensure!(
            options.iter().any(|entry| entry["value"] == model
                || entry["options"]
                    .as_array()
                    .is_some_and(|group| group.iter().any(|v| v["value"] == model))),
            "ACP agent did not offer model {model}"
        );
        let changed = peer
            .setup_call(
                "session/set_config_option",
                json!({"sessionId":session, "configId":id, "value":model}),
            )
            .await?;
        ensure!(
            current_model(&changed) == Some(model),
            "ACP agent did not select model {model}"
        );
    } else {
        // Earlier v1 implementations expose the model list and this method together.
        let choices = settings["models"]["availableModels"]
            .as_array()
            .context("ACP agent did not advertise a model selector")?;
        ensure!(
            choices.iter().any(|choice| choice["modelId"] == model),
            "ACP agent did not offer model {model}"
        );
        peer.setup_call(
            "session/set_model",
            json!({"sessionId":session, "modelId":model}),
        )
        .await?;
    }
    Ok(Some(model.to_owned()))
}

async fn open_session(
    peer: &mut Connection<'_>,
    request: &Request,
    prompt: &mut String,
) -> Result<(String, Value)> {
    let init = peer.setup_call("initialize", json!({
        "protocolVersion":1, "clientCapabilities":{},
        "clientInfo":{"name":"orbmux", "title":"Orbmux", "version":env!("CARGO_PKG_VERSION")}
    })).await?;
    ensure!(
        init["protocolVersion"] == 1,
        "agent did not negotiate ACP version 1"
    );
    let offered = |id: &str| {
        init["authMethods"]
            .as_array()
            .is_some_and(|methods| methods.iter().any(|method| method["id"] == id))
    };
    let configured = |name| std::env::var_os(name).is_some_and(|value| !value.is_empty());
    if request.provider == Provider::Grok {
        let method = if configured("XAI_API_KEY") && offered("xai.api_key") {
            Some("xai.api_key")
        } else if offered("cached_token") {
            Some("cached_token")
        } else {
            // A configured launcher can set the key in the agent process.
            offered("xai.api_key").then_some("xai.api_key")
        };
        if let Some(method) = method {
            peer.setup_call(
                "authenticate",
                json!({"methodId":method, "_meta":{"headless":true}}),
            )
            .await?;
        }
    }
    let caps = &init["agentCapabilities"];
    let mut params = json!({"cwd":request.directory, "mcpServers":[]});
    let mut method = "session/new";
    if let Some(saved) = &request.provider_thread_id {
        ensure!(!saved.trim().is_empty(), "empty saved ACP session ID");
        if caps["sessionCapabilities"]["resume"].is_object() {
            method = "session/resume";
        } else if caps["loadSession"] == true {
            method = "session/load";
        } else if !request.recent_events.is_empty() {
            // A new conversation needs the transcript when the process cannot reopen a session.
            let history = serde_json::to_string(&request.recent_events)?;
            *prompt = format!(
                "Recent Orbmux conversation history:\n{history}\n\nCurrent request:\n{prompt}"
            );
        }
        if method != "session/new" {
            params["sessionId"] = json!(saved);
        }
    }
    let opened = match peer.setup_call(method, params.clone()).await {
        // agy can require explicit selection of its environment credentials. A
        // working cached login succeeds above without changing auth methods.
        Err(error)
            if request.provider == Provider::Antigravity
                && error
                    .downcast_ref::<RpcError>()
                    .is_some_and(|e| e.0["code"] == -32000) =>
        {
            let auth = if configured("GEMINI_API_KEY") && offered("gemini-api-key") {
                "gemini-api-key"
            } else if std::env::var("AGY_ADC_AUTH").is_ok_and(|v| v.eq_ignore_ascii_case("true"))
                && offered("agent-platform")
            {
                "agent-platform"
            } else {
                return Err(error);
            };
            peer.setup_call("authenticate", json!({"methodId":auth}))
                .await?;
            peer.setup_call(method, params.clone()).await?
        }
        result => result?,
    };
    if let Some(saved) = params["sessionId"].as_str() {
        ensure!(
            opened.is_object() && opened.get("sessionId").is_none_or(|id| id == saved),
            "ACP agent resumed a different or invalid session"
        );
        return Ok((saved.to_owned(), opened));
    }
    let session = opened["sessionId"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .context("missing ACP session ID")?
        .to_owned();
    Ok((session, opened))
}

fn cancelled() -> Value {
    json!({"outcome":{"outcome":"cancelled"}})
}

struct Permission {
    allow: Option<String>,
    reject: Option<String>,
}

impl Permission {
    fn response(&self, decision: &Decision) -> Result<Value> {
        let option = match decision {
            Decision::Approve => self
                .allow
                .as_ref()
                .context("ACP agent did not offer a one-time approval")?,
            Decision::Decline => match &self.reject {
                Some(reject) => reject,
                None => return Ok(cancelled()),
            },
            Decision::Answer { .. } => bail!("this ACP request requires an approval decision"),
        };
        Ok(json!({"outcome":{"outcome":"selected","optionId":option}}))
    }
}

#[derive(Default)]
struct ToolCall {
    title: Option<String>,
    input: Option<Value>,
}

#[derive(Default)]
struct Turn {
    // Keep resolved IDs to prevent a delayed operator reply approving a different call.
    permissions: HashMap<RequestId, Option<Permission>>,
    tools: HashMap<String, ToolCall>,
}

impl Turn {
    fn permission(&mut self, id: RequestId, params: &Value) -> Result<ProviderEvent> {
        ensure!(
            !self.permissions.contains_key(&id),
            "ACP agent reused a permission request ID"
        );
        let tool = &params["toolCall"];
        let tool_id = tool["toolCallId"]
            .as_str()
            .context("missing permission tool call ID")?;
        let previous = self.tools.get(tool_id);
        let mut text = tool["title"]
            .as_str()
            .or_else(|| previous.and_then(|t| t.title.as_deref()))
            .unwrap_or(tool_id)
            .to_owned();
        if let Some(raw) = tool
            .get("rawInput")
            .filter(|v| !v.is_null())
            .or_else(|| previous.and_then(|t| t.input.as_ref()))
        {
            text.push_str(&format!("\n{raw}"));
        }
        let options = params["options"]
            .as_array()
            .context("missing ACP permission options")?;
        let mut seen = std::collections::HashSet::new();
        let mut permission = Permission {
            allow: None,
            reject: None,
        };
        for option in options {
            let option_id = option["optionId"]
                .as_str()
                .context("missing ACP permission option ID")?;
            ensure!(seen.insert(option_id), "duplicate ACP permission option ID");
            // Orbmux's approve action says "Allow once". Never bind it to a
            // remembered grant, even when the agent lists that option first.
            match option["kind"].as_str() {
                Some("allow_once") if permission.allow.is_none() => {
                    permission.allow = Some(option_id.to_owned());
                    if let Some(name) = option["name"].as_str() {
                        text.push_str(&format!("\n{name}"));
                    }
                }
                Some("reject_once") if permission.reject.is_none() => {
                    permission.reject = Some(option_id.to_owned());
                }
                _ => {}
            }
        }
        let approval_choices = ApprovalChoices {
            allow: permission.allow.is_some(),
            decline: true,
        };
        self.permissions.insert(id.clone(), Some(permission));
        Ok(ProviderEvent::Request {
            kind: RequestKind::Approval,
            id,
            text,
            approval_choices,
        })
    }

    fn operator_response(&self, turn_id: &str, reply: &RequestReply) -> Result<Value> {
        ensure!(
            reply.turn_id == turn_id,
            "this approval belongs to another Orbmux turn"
        );
        self.permissions
            .get(&reply.id)
            .and_then(Option::as_ref)
            .context("unknown or resolved ACP permission request")?
            .response(&reply.decision)
    }

    fn update(&mut self, update: &Value) -> Option<ProviderEvent> {
        match update["sessionUpdate"].as_str()? {
            "agent_message_chunk" if update["content"]["type"] == "text" => {
                let text = update["content"]["text"].as_str()?.to_owned();
                (!text.is_empty()).then_some(ProviderEvent::TextDelta { text })
            }
            "tool_call" | "tool_call_update" => {
                let id = update["toolCallId"].as_str()?;
                let tool = self.tools.entry(id.to_owned()).or_default();
                if let Some(title) = update["title"].as_str() {
                    tool.title = Some(title.to_owned());
                }
                if let Some(input) = update.get("rawInput").filter(|v| !v.is_null()) {
                    tool.input = Some(input.clone());
                }
                let title = tool.title.as_deref().unwrap_or(id);
                let text = update["status"]
                    .as_str()
                    .map_or_else(|| title.to_owned(), |status| format!("{title} ({status})"));
                Some(ProviderEvent::Activity { text })
            }
            "usage_update" => Some(ProviderEvent::Readings(ReadingUpdate {
                context_used: update["used"].as_u64().map(Some),
                context_limit: update["size"].as_u64().map(Some),
                ..Default::default()
            })),
            "config_option_update" => current_model(update).map(|model| {
                ProviderEvent::Readings(ReadingUpdate {
                    model: Some(Some(model.to_owned())),
                    ..Default::default()
                })
            }),
            _ => None,
        }
    }
}

fn outcome(response: Result<Value, Value>) -> Result<ProviderEvent> {
    match response {
        Err(error) if error["code"] == -32800 => Ok(ProviderEvent::Interrupted {
            reason: Some(
                error["message"]
                    .as_str()
                    .unwrap_or("ACP request cancelled")
                    .into(),
            ),
        }),
        Err(error) => Ok(ProviderEvent::Failed { error }),
        Ok(result) => Ok(
            match result["stopReason"]
                .as_str()
                .context("missing ACP prompt stop reason")?
            {
                "end_turn" => ProviderEvent::Completed,
                "cancelled" => ProviderEvent::Interrupted {
                    reason: Some("ACP prompt cancelled".into()),
                },
                reason => ProviderEvent::Failed {
                    error: format!("ACP prompt stopped: {reason}").into(),
                },
            },
        ),
    }
}

async fn session<F: Future<Output = Result<Option<Uuid>>>>(
    peer: &mut Connection<'_>,
    request: &Request,
    mut replies: mpsc::Receiver<OperatorReply>,
    mut prompt: String,
    mut observe: impl FnMut(ProviderEvent) -> F,
) -> Result<()> {
    let (session, opened) = open_session(peer, request, &mut prompt).await?;
    observe(ProviderEvent::Started {
        provider: Some(request.provider.label().into()),
        provider_thread_id: Some(session.clone()),
    })
    .await?;
    if let Some(model) = select_model(peer, &session, &opened, request.model.as_deref()).await? {
        observe(ProviderEvent::Readings(ReadingUpdate {
            model: Some(Some(model)),
            ..Default::default()
        }))
        .await?;
    }
    let id = peer
        .request(
            "session/prompt",
            json!({"sessionId":session, "prompt":[{"type":"text","text":prompt}]}),
        )
        .await?;
    let mut turn = Turn::default();
    let terminal = loop {
        let frame = tokio::select! {
            frame = peer.next(id) => frame?,
            Some(OperatorReply { reply, ack }) = replies.recv() => {
                match turn.operator_response(&request.turn_id, &reply) {
                    Ok(result) => {
                        peer.respond(&reply.id, result).await?;
                        turn.permissions.insert(reply.id.clone(), None);
                        observe(ProviderEvent::RequestResolved { id:reply.id, reply:Some(reply.decision) }).await?;
                        let _ = ack.send(Ok(()));
                    }
                    Err(error) => { let _ = ack.send(Err(error)); }
                }
                continue;
            }
        };
        match frame {
            Frame::Response(result) => break outcome(result)?,
            Frame::Incoming {
                method,
                params,
                id: Some(incoming),
            } => {
                if method != "session/request_permission" {
                    peer.reject(&incoming, -32601, "Unsupported ACP client method")
                        .await?;
                } else if params["sessionId"] != session {
                    peer.reject(
                        &incoming,
                        -32602,
                        "Permission request belongs to another session",
                    )
                    .await?;
                } else {
                    let event = turn.permission(incoming, &params)?;
                    observe(event).await?;
                }
            }
            Frame::Incoming {
                method,
                params,
                id: None,
            } => {
                if method == "session/update" && params["sessionId"] == session {
                    if let Some(event) = turn.update(&params["update"]) {
                        observe(event).await?;
                    }
                } else if method == "$/cancel_request"
                    && let Ok(id) = serde_json::from_value::<RequestId>(params["requestId"].clone())
                    && turn
                        .permissions
                        .get_mut(&id)
                        .and_then(Option::take)
                        .is_some()
                {
                    peer.respond(&id, cancelled()).await?;
                    observe(ProviderEvent::RequestResolved { id, reply: None }).await?;
                }
            }
        }
    };
    if matches!(terminal, ProviderEvent::Interrupted { .. }) {
        let _ = timeout(EXIT_GRACE, async {
            for (request_id, pending) in &turn.permissions {
                if pending.is_some() && peer.respond(request_id, cancelled()).await.is_err() {
                    break;
                }
            }
        })
        .await;
    }
    if request.provider == Provider::MimoCode && matches!(terminal, ProviderEvent::Completed) {
        // MiMo can write the final text chunks after end_turn (MiMo-Code#2709).
        // Keep the connection alive briefly for queued updates before sending EOF.
        let mut deadline = Instant::now() + EXIT_GRACE;
        while Instant::now() < deadline {
            let until = if peer.input.is_some() {
                deadline.min(Instant::now() + Duration::from_millis(150))
            } else {
                deadline
            };
            let frame = match timeout_at(until, peer.next(id)).await {
                Ok(Ok(frame)) => frame,
                Err(_) if peer.input.take().is_some() => continue,
                _ => break,
            };
            if let Frame::Incoming {
                method,
                params,
                id: None,
            } = frame
                && method == "session/update"
                && params["sessionId"] == session
                && let Some(event) = turn.update(&params["update"])
            {
                let saving = Instant::now();
                observe(event).await?;
                deadline += saving.elapsed();
            }
        }
    }
    observe(terminal).await?;
    Ok(())
}

pub(super) async fn run<F: Future<Output = Result<Option<Uuid>>>>(
    command: &[String],
    request: &Request,
    replies: mpsc::Receiver<OperatorReply>,
    prompt: String,
    observe: impl FnMut(ProviderEvent) -> F,
) -> Result<()> {
    let label = request.provider.label();
    let (program, args) = command.split_first().context("missing ACP executable")?;
    let mut command = Command::new(program);
    command
        .args(args)
        .current_dir(&request.directory)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if request.provider == Provider::Muse {
        command.env("MUSE_EXPERIMENTAL_ACP", "on");
    }
    let (process, (stdin, stdout, stderr)) = ProviderProcess::spawn(&mut command, |child| {
        (child.stdin.take(), child.stdout.take(), child.stderr.take())
    })
    .with_context(|| format!("starting {label} ACP ({program})"))?;
    let mut peer = Connection {
        process: &process,
        input: stdin,
        output: BufReader::new(stdout.context("opening ACP stdout")?).lines(),
        drain: PipeDrain::default(),
        next_id: 1,
    };
    let communicate = async {
        let result = session(&mut peer, request, replies, prompt, observe).await;
        peer.input.take(); // Let the agent flush its session before a follow-up resumes it.
        if result.is_err() {
            process.terminate();
        }
        if timeout(EXIT_GRACE, process.wait()).await.is_err() {
            process.terminate();
        }
        result
    };
    let (result, diagnostics) = tokio::join!(
        communicate,
        stderr_tail(&process, stderr.context("opening ACP stderr")?)
    );
    result.with_context(|| {
        let diagnostics = diagnostics.unwrap_or_else(|error| error.to_string());
        if diagnostics.is_empty() {
            format!("{label} ACP")
        } else {
            format!("{label} ACP: {diagnostics}")
        }
    })
}

#[cfg(test)]
mod tests;
