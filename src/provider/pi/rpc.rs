//! Pi's discoverable commands and extension dialogs live on its JSONL RPC interface.
use super::Turn;
use crate::{
    model::{
        ProviderEvent, check_text,
        lifecycle::{ReadingUpdate, RequestId, RequestKind},
    },
    provider::{
        Decision, OperatorReply, Request, commands,
        process::{EXIT_GRACE, ProviderProcess},
    },
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{collections::HashMap, future::Future, path::Path, process::Stdio};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines},
    process::{ChildStdin, ChildStdout, Command},
    sync::mpsc,
};
use uuid::Uuid;

struct Rpc {
    process: ProviderProcess,
    input: ChildStdin,
    output: Lines<BufReader<ChildStdout>>,
}

impl Rpc {
    fn open(
        argv: &[String],
        cwd: &Path,
        model: Option<&str>,
        session: Option<&str>,
        discovery: bool,
    ) -> Result<Self> {
        let (program, args) = argv.split_first().context("missing Pi executable")?;
        let mut cmd = Command::new(program);
        cmd.args(args).args(["--mode", "rpc"]).current_dir(cwd);
        if discovery {
            cmd.arg("--no-session");
        } else if let Some(id) = session {
            cmd.arg("--session").arg(id);
        }
        if let Some(model) = model {
            cmd.arg("--model").arg(model);
        }
        let (process, (input, output)) = ProviderProcess::spawn(
            cmd.stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::inherit()),
            |child| (child.stdin.take(), child.stdout.take()),
        )
        .with_context(|| format!("starting Pi RPC ({program})"))?;
        Ok(Self {
            process,
            input: input.context("opening Pi stdin")?,
            output: BufReader::new(output.context("opening Pi stdout")?).lines(),
        })
    }

    async fn write(&mut self, value: Value) -> Result<()> {
        let mut line = serde_json::to_vec(&value)?;
        line.push(b'\n');
        self.input
            .write_all(&line)
            .await
            .context("writing a Pi RPC request")
    }

    async fn read(&mut self) -> Result<Value> {
        let line = self
            .output
            .next_line()
            .await?
            .context("Pi RPC closed its output")?;
        serde_json::from_str(&line).context("invalid Pi RPC record")
    }

    async fn query(&mut self, command: &str) -> Result<Value> {
        tokio::time::timeout(commands::TIMEOUT, async {
            self.write(json!({"type":command, "id":command})).await?;
            loop {
                let record = self.read().await?;
                if record["type"] == "response" && record["id"] == command {
                    return response(record, command);
                }
                // Catalog lookups have no operator attached to answer startup dialogs.
                if dialog(&record) {
                    let cancel = json!({"type":"extension_ui_response", "id":record["id"], "cancelled":true});
                    self.write(cancel).await?;
                }
            }
        })
        .await
        .with_context(|| format!("timed out waiting for Pi {command}"))?
    }

    async fn close(self) {
        drop(self.input);
        let _ = tokio::time::timeout(EXIT_GRACE, self.process.wait()).await;
    }

    async fn commands(&mut self) -> Result<Vec<commands::Command>> {
        let data = self.query("get_commands").await?;
        let mut list = Vec::new();
        for item in data["commands"]
            .as_array()
            .context("missing Pi command list")?
        {
            let Some(name) = item["name"].as_str().filter(|n| commands::valid_name(n)) else {
                continue;
            };
            list.push(commands::Command {
                name: name.into(),
                description: item["description"]
                    .as_str()
                    .or(item["source"].as_str())
                    .unwrap_or_default()
                    .into(),
                choices: None,
                current: None,
            });
        }
        Ok(list)
    }
}

fn response(mut record: Value, command: &str) -> Result<Value> {
    ensure!(
        record["command"] == command,
        "unexpected Pi RPC response for {command}"
    );
    ensure!(
        record["success"] == true,
        "Pi {command} failed · {}",
        record["error"].as_str().unwrap_or("request failed")
    );
    Ok(record["data"].take())
}

pub(in crate::provider) async fn discover(
    argv: &[String],
    cwd: &Path,
    model: Option<&str>,
) -> Result<Vec<commands::Command>> {
    let mut rpc = Rpc::open(argv, cwd, model, None, true)?;
    let mut list = rpc.commands().await?;
    rpc.close().await;
    list.push(commands::Command {
        name: "compact".into(),
        description: "Compact this Pi session’s context".into(),
        choices: None,
        current: None,
    });
    // Keep an installed extension if it supplies its own /compact.
    list.sort_by(|a, b| a.name.cmp(&b.name));
    list.dedup_by(|a, b| a.name == b.name);
    Ok(list)
}

fn dialog(record: &Value) -> bool {
    record["type"] == "extension_ui_request"
        && matches!(
            record["method"].as_str(),
            Some("confirm" | "input" | "editor" | "select")
        )
}

fn question(record: &Value, id: RequestId) -> ProviderEvent {
    let mut lines: Vec<_> = ["title", "message", "placeholder", "prefill"]
        .iter()
        .filter_map(|&key| record[key].as_str())
        .collect();
    if let Some(options) = record["options"].as_array() {
        lines.extend(options.iter().filter_map(Value::as_str));
    }
    let text = if lines.is_empty() {
        "Pi requests input".into()
    } else {
        lines.join("\n")
    };
    ProviderEvent::Request {
        id,
        text,
        approval_choices: Default::default(),
        kind: if record["method"] == "confirm" {
            RequestKind::Approval
        } else {
            RequestKind::Question
        },
    }
}

fn answer(dialog: &Value, decision: &Decision) -> Result<Value> {
    let mut message = json!({"type":"extension_ui_response", "id":dialog["id"]});
    match (dialog["method"].as_str(), decision) {
        (Some("confirm"), Decision::Approve | Decision::Decline) => {
            message["confirmed"] = json!(matches!(decision, Decision::Approve));
        }
        (Some("input" | "editor" | "select"), Decision::Answer { text }) => {
            check_text(text)?;
            if dialog["method"] == "select" {
                ensure!(
                    dialog["options"]
                        .as_array()
                        .is_some_and(|options| options.iter().any(|o| o == text)),
                    "enter one of the listed Pi options"
                );
            }
            message["value"] = json!(text);
        }
        _ => bail!("this reply does not match the Pi dialog"),
    }
    Ok(message)
}

pub(in crate::provider) async fn run_command<F: Future<Output = Result<Option<Uuid>>>>(
    argv: &[String],
    request: &Request,
    mut replies: mpsc::Receiver<OperatorReply>,
    mut observe: impl FnMut(ProviderEvent) -> F,
) -> Result<()> {
    let saved = request.provider_thread_id.as_deref();
    let mut rpc = Rpc::open(
        argv,
        &request.directory,
        request.model.as_deref(),
        saved,
        false,
    )?;
    let state = rpc.query("get_state").await?;
    let id = state["sessionId"]
        .as_str()
        .context("missing Pi session ID")?;
    ensure!(
        saved.is_none_or(|s| s == id),
        "Pi resumed a different session"
    );
    let session_file = state["sessionFile"].as_str().map(Path::new);
    let mut have_session = saved.is_some() || session_file.is_some_and(Path::is_file);
    let text = &request.input.text;
    let tail = text.strip_prefix('/').context("missing Pi command")?;
    let (name, args) = tail.split_once(char::is_whitespace).unwrap_or((tail, ""));
    // Resources can change after the menu was opened. Never submit a missing command as a prompt.
    let method = if rpc.commands().await?.iter().any(|c| c.name == name) {
        "prompt"
    } else if name == "compact" {
        "compact"
    } else {
        bail!("Pi command /{name} is no longer available");
    };
    observe(ProviderEvent::Started {
        provider: Some("Pi".into()),
        provider_thread_id: have_session.then(|| id.to_owned()),
    })
    .await?;
    observe(readings(&state)).await?;
    let mut invocation = json!({"type":method, "id":"invoke"});
    if method == "prompt" {
        invocation["message"] = json!(text);
    } else if !args.is_empty() {
        invocation["customInstructions"] = json!(args);
    }
    rpc.write(invocation).await?;
    let mut turn = Turn::default();
    let mut dialogs = HashMap::new();
    let mut acknowledged = false;
    let mut settled = false;
    let mut idle_state = None;
    loop {
        let record = tokio::select! {
            record = rpc.read() => record?,
            Some(OperatorReply { reply, ack }) = replies.recv() => {
                let result = dialogs.get(&reply.id).context("this Pi dialog has closed")
                    .and_then(|d| answer(d, &reply.decision));
                let message = match result {
                    Ok(message) => message,
                    Err(error) => { let _ = ack.send(Err(error)); continue; }
                };
                rpc.write(message).await?;
                dialogs.remove(&reply.id);
                observe(ProviderEvent::RequestResolved {id:reply.id, reply:Some(reply.decision)}).await?;
                let _ = ack.send(Ok(()));
                continue;
            }
        };
        match record["type"].as_str() {
            Some("response") if record["id"] == "invoke" => {
                let result = response(record, method)?;
                acknowledged = true;
                if method == "compact" {
                    observe(ProviderEvent::Readings(ReadingUpdate {
                        context_used: Some(None),
                        context_percent: Some(None),
                        ..Default::default()
                    }))
                    .await?;
                    observe(ProviderEvent::TextDelta {
                        text: result["summary"]
                            .as_str()
                            .unwrap_or("Pi compacted the session.")
                            .into(),
                    })
                    .await?;
                    break;
                }
                if result["disposition"] != "started" && result["disposition"] != "queued" {
                    // A handled extension can return without a run, or start a run of its own.
                    rpc.write(json!({"type":"get_state", "id":"after-command"}))
                        .await?;
                }
            }
            Some("response") if record["id"] == "after-command" => {
                let result = response(record, "get_state")?;
                if result["isStreaming"] != true && result["isCompacting"] != true {
                    idle_state = Some(result);
                    break;
                }
            }
            Some("extension_ui_request") if dialog(&record) => {
                let id = RequestId::Text(
                    record["id"]
                        .as_str()
                        .context("missing Pi dialog ID")?
                        .into(),
                );
                observe(question(&record, id.clone())).await?;
                dialogs.insert(id, record);
            }
            Some("extension_ui_request") if record["method"] == "notify" => {
                if let Some(message) = record["message"].as_str() {
                    observe(ProviderEvent::TextDelta {
                        text: format!("{message}\n"),
                    })
                    .await?;
                }
            }
            _ => {
                if !have_session
                    && matches!(
                        record["type"].as_str(),
                        Some("message_end" | "tool_execution_start")
                    )
                    && session_file.is_some_and(Path::is_file)
                {
                    observe(ProviderEvent::Started {
                        provider: Some("Pi".into()),
                        provider_thread_id: Some(id.to_owned()),
                    })
                    .await?;
                    have_session = true;
                }
                if record["type"] == "agent_start" {
                    settled = false;
                }
                if record["type"] == "agent_settled" {
                    settled = true;
                }
                for event in turn.events(&record, saved)? {
                    observe(event).await?;
                }
            }
        }
        if acknowledged && settled {
            break;
        }
    }
    // Pi may never create a file for a command that only showed a notification.
    // Save new sessions after Pi has written them, so an empty session can start normally.
    let state = match idle_state {
        Some(state) => state,
        None => rpc.query("get_state").await?,
    };
    observe(readings(&state)).await?;
    if let Some(final_id) = state["sessionId"].as_str()
        && (!have_session || final_id != id)
        && state["sessionFile"]
            .as_str()
            .is_some_and(|file| Path::new(file).is_file())
    {
        observe(ProviderEvent::Started {
            provider: Some("Pi".into()),
            provider_thread_id: Some(final_id.into()),
        })
        .await?;
    }
    rpc.close().await;
    if let Some(reason) = turn.failure {
        bail!("{reason}");
    }
    let outcome = if turn.aborted {
        ProviderEvent::Interrupted {
            reason: Some("Pi aborted the command".into()),
        }
    } else {
        ProviderEvent::Completed
    };
    observe(outcome).await?;
    Ok(())
}

fn readings(state: &Value) -> ProviderEvent {
    ProviderEvent::Readings(ReadingUpdate {
        model: state["model"]["id"].as_str().map(|s| Some(s.into())),
        effort: state["thinkingLevel"].as_str().map(|s| Some(s.into())),
        ..Default::default()
    })
}
