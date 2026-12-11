use crate::{
    model::{ProviderEvent, Report},
    provider::{
        Request,
        process::{EXIT_GRACE, PipeDrain, ProviderProcess},
    },
    runtime::TeammateUpdates,
};
use anyhow::{Context, Result, ensure};
use std::{future::Future, io, os::fd::AsRawFd, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::unix::pipe::Sender,
    process::{ChildStdout, Command},
    sync::oneshot,
    time::sleep,
};

// Existing workers write one JSON report (possibly pretty-printed). Streaming
// workers can also emit newline-delimited lifecycle events as they happen.
async fn read_output<F: Future<Output = Result<()>>>(
    stdout: ChildStdout,
    process: &ProviderProcess,
    terminal: oneshot::Sender<()>,
    mut observe: impl FnMut(ProviderEvent) -> F,
) -> Result<Option<Report>> {
    let mut stdout = BufReader::new(stdout);
    let mut buffer = Vec::new();
    let mut report = None;
    let mut terminal = Some(terminal);
    let mut drain = PipeDrain::default();
    loop {
        let count = drain
            .io(process, stdout.read_until(b'\n', &mut buffer))
            .await
            .transpose()?
            .unwrap_or(0);
        if buffer.iter().all(u8::is_ascii_whitespace) {
            buffer.clear();
            if count == 0 {
                ensure!(
                    report.is_some() || terminal.is_none(),
                    "Provider exited before reporting a turn outcome."
                );
                return Ok(report);
            }
            continue;
        }
        ensure!(
            report.is_none(),
            "unexpected output after the worker report"
        );
        let value: serde_json::Value = match serde_json::from_slice(&buffer) {
            Err(error) if error.is_eof() && count != 0 => continue,
            result => result.context("reading worker output")?,
        };
        if value.get("event").is_some() {
            let event = serde_json::from_value(value).context("reading provider event")?;
            let ends_turn = matches!(
                event,
                ProviderEvent::Completed
                    | ProviderEvent::Interrupted { .. }
                    | ProviderEvent::Failed { .. }
            );
            observe(event).await?;
            if ends_turn && let Some(signal) = terminal.take() {
                let _ = signal.send(());
            }
        } else {
            report = Some(serde_json::from_value(value).context("reading worker report")?);
        }
        buffer.clear();
    }
}

async fn wait_for_worker(
    process: &ProviderProcess,
    terminal: oneshot::Receiver<()>,
) -> Result<std::process::ExitStatus> {
    let drain = async {
        // Start the grace period after a durable terminal event or after the
        // parser returns (including EOF or a malformed stream).
        let _ = terminal.await;
        sleep(EXIT_GRACE).await;
    };
    let reason = tokio::select! {
        status = process.wait() => return status,
        () = drain => "worker did not exit after closing its turn",
        () = sleep(Duration::from_secs(300)) => "worker exceeded its five-minute turn timeout",
    };
    process.terminate();
    process.wait().await?;
    anyhow::bail!(reason)
}

pub async fn run<F: Future<Output = Result<()>>>(
    command: &[String],
    request: &Request,
    mut status: TeammateUpdates<'_>,
    observe: impl FnMut(ProviderEvent) -> F,
) -> Result<Option<Report>> {
    let bytes = serde_json::to_vec(request)?;
    // Legacy workers read stdin through EOF. Give live context its own read end,
    // inherited only by this worker, so concurrent launches cannot read each other.
    let (reader, writer) = io::pipe()?;
    let fd = reader.as_raw_fd();
    let mut writer = Sender::from_owned_fd(writer.into())?;
    let mut cmd = Command::new(&command[0]);
    cmd.args(&command[1..])
        .current_dir(&request.directory)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("ORBMUX_TEAMMATE_STATUS_FD", fd.to_string());
    // SAFETY: reader owns fd through spawn. fcntl only changes the descriptor
    // flags in the forked child and is async-signal-safe.
    unsafe {
        cmd.pre_exec(move || {
            if libc::fcntl(fd, libc::F_SETFD, 0) == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let (process, (stdin, stdout, stderr)) = ProviderProcess::spawn(&mut cmd, |child| {
        (child.stdin.take(), child.stdout.take(), child.stderr.take())
    })
    .context("starting worker")?;
    drop(reader);
    let mut stdin = stdin.context("opening worker input")?;
    let stdout = stdout.context("opening worker output")?;
    let mut stderr = stderr.context("opening worker diagnostics")?;
    let (terminal, ended) = oneshot::channel();
    let mut diagnostics = Vec::new();
    let (mut input_drain, mut error_drain) = (PipeDrain::default(), PipeDrain::default());
    let feed = async {
        while let Some(report) = status.recv().await {
            let mut line = serde_json::to_vec(&report)?;
            line.push(b'\n');
            writer.write_all(&line).await?;
        }
        Ok::<(), anyhow::Error>(())
    };
    let context = async {
        tokio::select! {
            _ = process.wait() => {},
            result = feed => if let Err(error) = result {
                eprintln!("writing teammate status to {}: {error:#}", request.thread);
            }
        }
    };
    let (write, output, errors, status, ()) = tokio::join!(
        input_drain.io(&process, async move { stdin.write_all(&bytes).await }),
        read_output(stdout, &process, terminal, observe),
        error_drain.io(&process, stderr.read_to_end(&mut diagnostics)),
        wait_for_worker(&process, ended),
        context,
    );
    let status = status?;
    errors.transpose()?;
    let diagnostics = String::from_utf8_lossy(&diagnostics);
    ensure!(
        status.success(),
        "worker exited {status}: {}",
        diagnostics.trim()
    );
    write
        .context("worker exited while its input pipe was blocked")?
        .context("writing worker input")?;
    if diagnostics.trim().is_empty() {
        output
    } else {
        output.with_context(|| format!("worker diagnostics: {}", diagnostics.trim()))
    }
}
