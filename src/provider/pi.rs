//! One Pi JSON-mode invocation per turn. Pi owns the on-disk conversation.
pub(super) mod rpc;
use super::{
    Request,
    process::{PipeDrain, ProviderProcess},
    prompt_parts,
};
use crate::model::{ProviderEvent, lifecycle::ReadingUpdate};
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::{future::Future, process::Stdio};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::Command,
};
use uuid::Uuid;

#[derive(Default)]
struct Turn {
    session: Option<String>,
    streamed: String,
    wrote_message: bool,
    settled: bool,
    failure: Option<String>,
    aborted: bool,
}

impl Turn {
    fn append(&mut self, text: &str) -> Option<ProviderEvent> {
        if text.is_empty() {
            return None;
        }
        let separate = self.wrote_message && self.streamed.is_empty();
        self.streamed.push_str(text);
        Some(ProviderEvent::TextDelta {
            text: if separate {
                format!("\n\n{text}")
            } else {
                text.to_owned()
            },
        })
    }

    fn events(&mut self, record: &Value, resume: Option<&str>) -> Result<Vec<ProviderEvent>> {
        let mut events = Vec::new();
        let message = &record["message"];
        match record["type"].as_str() {
            Some("session") => {
                let id = record["id"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .context("missing Pi session ID")?;
                ensure!(
                    resume.is_none_or(|saved| saved == id),
                    "Pi resumed a different session"
                );
                self.session = Some(id.to_owned());
                events.push(ProviderEvent::Started {
                    provider: Some("Pi".into()),
                    provider_thread_id: self.session.clone(),
                });
            }
            Some("agent_start") => self.settled = false,
            Some("message_update") if record["assistantMessageEvent"]["type"] == "text_delta" => {
                let delta = record["assistantMessageEvent"]["delta"]
                    .as_str()
                    .context("missing Pi text delta")?;
                events.extend(self.append(delta));
            }
            Some("message_end") if message["role"] == "assistant" => {
                let text: String = message["content"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|block| block["type"] == "text")
                    .filter_map(|block| block["text"].as_str())
                    .collect();
                if let Some(tail) = text.strip_prefix(&self.streamed) {
                    events.extend(self.append(tail));
                }
                self.wrote_message |= !self.streamed.is_empty();
                self.streamed.clear();
                self.failure = (message["stopReason"] == "error").then(|| {
                    message["errorMessage"]
                        .as_str()
                        .unwrap_or("Pi reported a model error")
                        .to_owned()
                });
                self.aborted = message["stopReason"] == "aborted";
                events.push(ProviderEvent::Readings(ReadingUpdate {
                    model: message["model"].as_str().map(|m| Some(m.to_owned())),
                    context_used: message["usage"]["totalTokens"].as_u64().map(Some),
                    ..Default::default()
                }));
            }
            Some("tool_execution_start") => {
                if let Some(tool) = record["toolName"].as_str() {
                    events.push(ProviderEvent::Activity {
                        text: format!("Running {tool}"),
                    });
                }
            }
            Some("agent_end") => self.settled = record["willRetry"] != true,
            Some("agent_settled") => {
                self.settled = true;
                self.aborted |= record["aborted"] == true;
            }
            _ => {}
        }
        Ok(events)
    }
}

pub(super) async fn run<F: Future<Output = Result<Option<Uuid>>>>(
    argv: &[String],
    request: &Request,
    mut observe: impl FnMut(ProviderEvent) -> F,
) -> Result<()> {
    let (program, args) = argv.split_first().context("missing Pi executable")?;
    let mut command = Command::new(program);
    command.args(args).args(["--mode", "json", "--print"]);
    if let Some(id) = &request.provider_thread_id {
        command.arg("--session").arg(id);
    }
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
    .with_context(|| format!("starting Pi ({program})"))?;
    let mut stdin = stdin.context("opening Pi stdin")?;
    let mut stdout = BufReader::new(stdout.context("opening Pi stdout")?).lines();
    let mut stderr = stderr.context("opening Pi stderr")?;
    let mut diagnostics = Vec::new();
    let mut turn = Turn::default();
    let read = async {
        let mut drain = PipeDrain::default();
        while let Some(line) = drain
            .io(&process, stdout.next_line())
            .await
            .transpose()?
            .flatten()
        {
            let record = serde_json::from_str(&line).context("invalid Pi JSON event")?;
            for event in turn.events(&record, request.provider_thread_id.as_deref())? {
                observe(event).await?;
            }
        }
        Ok::<(), anyhow::Error>(())
    };
    // Piped text stays a prompt even when it begins with an option or @filename.
    let prompt = prompt_parts(request).join("\n\n");
    let mut input_drain = PipeDrain::default();
    let write = async {
        Ok(input_drain
            .io(
                &process,
                async move { stdin.write_all(prompt.as_bytes()).await },
            )
            .await)
    };
    let errors = async {
        PipeDrain::default()
            .io(&process, stderr.read_to_end(&mut diagnostics))
            .await
            .transpose()?;
        Ok(())
    };
    let ((), write, (), status) = tokio::try_join!(read, write, errors, process.wait())?;
    if let Some(reason) = turn.failure {
        anyhow::bail!("{reason}");
    }
    ensure!(
        status.success(),
        "Pi exited with {status}: {}",
        String::from_utf8_lossy(&diagnostics).trim()
    );
    write.transpose()?;
    ensure!(
        turn.session.is_some() && turn.settled,
        "Pi exited before completing its turn"
    );
    let outcome = if turn.aborted {
        ProviderEvent::Interrupted {
            reason: Some("Pi aborted the turn".into()),
        }
    } else {
        ProviderEvent::Completed
    };
    observe(outcome).await?;
    Ok(())
}
