use super::{Request, TurnOutput, model_id, prompt_parts};
use crate::{
    model::{ProviderEvent, lifecycle::ReadingUpdate},
    provider::process::{PipeDrain, ProviderProcess, stderr_tail},
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{future::Future, process::Stdio};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::Command,
};
use uuid::Uuid;

#[derive(Default)]
struct HeadlessTurn {
    session: Option<String>,
    output: TurnOutput,
    result_seen: bool,
    failure: Option<ProviderEvent>,
}

impl HeadlessTurn {
    fn accept(&mut self, frame: &Value, resume: Option<&str>) -> Result<Vec<ProviderEvent>> {
        ensure!(!self.result_seen, "ZCode wrote output after its result");
        let session = frame["sessionId"]
            .as_str()
            .filter(|id| !id.is_empty())
            .context("missing ZCode session ID")?;
        ensure!(
            resume.is_none_or(|id| id == session),
            "ZCode resumed a different session"
        );
        let mut events = Vec::new();
        if let Some(id) = &self.session {
            ensure!(id == session, "ZCode changed session during the turn");
        } else {
            self.session = Some(session.into());
            events.push(ProviderEvent::Started {
                provider: Some("ZCode".into()),
                provider_thread_id: self.session.clone(),
            });
        }
        if frame["type"] == "result" {
            self.result_seen = true;
            let response = frame["response"]
                .as_str()
                .context("missing ZCode result text")?;
            if self.output.text.is_empty()
                && let Some(turns) = frame["turnResponses"].as_array()
            {
                let turns = turns
                    .iter()
                    .map(|text| text.as_str().context("invalid ZCode turn response"))
                    .collect::<Result<Vec<_>>>()?;
                self.output.finish_text(&turns.join("\n\n"), &mut events);
            } else {
                self.output.finish_text(response, &mut events);
            }
            let projection = &frame["projection"];
            events.push(ProviderEvent::Readings(ReadingUpdate {
                context_used: Some(projection["contextUsed"].as_u64()),
                context_limit: Some(projection["contextWindow"].as_u64().filter(|n| *n != 0)),
                ..Default::default()
            }));
            if projection["status"] == "error" {
                self.failure.get_or_insert_with(|| ProviderEvent::Failed {
                    error: json!({"message":"ZCode reported a failed turn"}),
                });
            }
        } else {
            for event in self.output.events(frame) {
                match event {
                    ProviderEvent::Completed => {}
                    ProviderEvent::Interrupted { .. } | ProviderEvent::Failed { .. } => {
                        self.failure = Some(event)
                    }
                    event => events.push(event),
                }
            }
            if frame["type"] == "session.updated"
                && let Some(model) = model_id(&frame["payload"])
            {
                events.push(ProviderEvent::Readings(ReadingUpdate {
                    model: Some(Some(model)),
                    ..Default::default()
                }));
            }
        }
        Ok(events)
    }
}

pub(super) async fn run<F: Future<Output = Result<Option<Uuid>>>>(
    argv: &[String],
    request: &Request,
    mut observe: impl FnMut(ProviderEvent) -> F,
) -> Result<()> {
    ensure!(
        request.model.is_none(),
        "ZCode's standalone CLI uses its configured model. Set the default in ZCode or configure a zcode app-server --stdio worker for per-thread model selection."
    );
    let (program, args) = argv.split_first().context("missing ZCode executable")?;
    let mut prompt = prompt_parts(request).join("\n\n");
    // A standalone --prompt beginning with /login or /logout invokes a local CLI command.
    if prompt.trim_start().starts_with('/') {
        prompt = format!("Orbmux user message:\n{prompt}");
    }
    let mut command = Command::new(program);
    command.args(args);
    if !args
        .iter()
        .any(|arg| arg == "--mode" || arg.starts_with("--mode="))
    {
        command.args(["--mode", "build"]);
    }
    command
        .args(["--output-format", "stream-json"])
        .arg("--cwd")
        .arg(&request.directory);
    if let Some(id) = &request.provider_thread_id {
        command.arg("--resume").arg(id);
    }
    command.arg(format!("--prompt={prompt}"));
    let (child, (stdout, stderr)) = ProviderProcess::spawn(
        command
            .current_dir(&request.directory)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped()),
        |child| (child.stdout.take(), child.stderr.take()),
    )
    .with_context(|| format!("starting ZCode ({program})"))?;
    let mut stdout = BufReader::new(stdout.context("opening ZCode stdout")?).lines();
    let stderr = stderr.context("opening ZCode stderr")?;
    let mut turn = HeadlessTurn::default();
    let read = async {
        let mut drain = PipeDrain::default();
        while let Some(line) = drain
            .io(&child, stdout.next_line())
            .await
            .transpose()?
            .flatten()
        {
            let record = serde_json::from_str(&line).context("invalid ZCode stream-json record")?;
            for event in turn.accept(&record, request.provider_thread_id.as_deref())? {
                observe(event).await?;
            }
        }
        Ok::<(), anyhow::Error>(())
    };
    let diagnostics = async {
        stderr_tail(&child, stderr)
            .await
            .context("reading ZCode stderr")
    };
    let ((), stderr, exit) = tokio::try_join!(read, diagnostics, child.wait())?;
    if let Some(failure) = turn.failure {
        observe(failure).await?;
    } else {
        ensure!(exit.success(), "ZCode exited with {exit}: {stderr}");
        ensure!(
            turn.result_seen,
            "ZCode exited before its stream-json result: {stderr}"
        );
        observe(ProviderEvent::Completed).await?;
    }
    Ok(())
}
