//! A turn owns a private process group, including commands started by its provider.
use anyhow::{Context, Result};
use std::{
    future::Future,
    io,
    process::{ExitStatus, Stdio},
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::AsyncReadExt,
    process::{Child, ChildStderr, Command},
    sync::watch,
};

pub const EXIT_GRACE: Duration = Duration::from_secs(3);

// A subprocess outside the provider's process group can retain any stdio fd.
// Bound I/O after exit, excluding time spent persisting events.
pub struct PipeDrain(Duration);

impl Default for PipeDrain {
    fn default() -> Self {
        Self(EXIT_GRACE)
    }
}

impl PipeDrain {
    pub async fn io<T>(
        &mut self,
        process: &ProviderProcess,
        io: impl Future<Output = T>,
    ) -> Option<T> {
        tokio::pin!(io);
        tokio::select! {
            biased;
            _ = process.wait() => {}
            result = &mut io => return Some(result),
        }
        let start = tokio::time::Instant::now();
        if self.0.is_zero() {
            return None;
        }
        let result = tokio::time::timeout(self.0, io).await.ok();
        self.0 = self.0.saturating_sub(start.elapsed());
        result
    }
}

/// Drain diagnostics alongside stdout so a verbose agent can keep writing.
pub(super) async fn stderr_tail(
    process: &ProviderProcess,
    mut stderr: ChildStderr,
) -> io::Result<String> {
    let mut tail = Vec::new();
    let mut chunk = [0; 4096];
    let mut drain = PipeDrain::default();
    while let Some(n) = drain
        .io(process, stderr.read(&mut chunk))
        .await
        .transpose()?
    {
        if n == 0 {
            break;
        }
        tail.extend_from_slice(&chunk[..n]);
        let excess = tail.len().saturating_sub(8192);
        tail.drain(..excess);
    }
    Ok(String::from_utf8_lossy(&tail).trim().to_owned())
}

struct ProcessGroup {
    watchdog: Child,
}

impl ProcessGroup {
    fn start() -> Result<Self> {
        // Only the orb owns the write end. EOF works even if the orb is SIGKILLed,
        // on both Linux and macOS. The shell receives no user-supplied command.
        let watchdog = Command::new("/bin/sh")
            .args(["-c", "read -r unused; kill -s KILL 0"])
            .process_group(0)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .context("starting provider lifetime watchdog")?;
        Ok(Self { watchdog })
    }

    fn id(&self) -> libc::pid_t {
        // We own the group leader and never reap it before the last signal.
        self.watchdog.id().expect("watchdog has not been reaped") as libc::pid_t
    }

    fn terminate(&self) {
        // SAFETY: the positive ID belongs to our unreaped child. killpg does
        // not access memory and signals only members of that child's group.
        unsafe { libc::killpg(self.id(), libc::SIGKILL) };
    }
}

pub struct ProviderProcess {
    group: Arc<ProcessGroup>,
    exit: watch::Receiver<Option<io::Result<ExitStatus>>>,
}

impl ProviderProcess {
    /// Transfer the stdio handles to the adapter before reaping the provider.
    pub fn spawn<T>(
        command: &mut Command,
        pipes: impl FnOnce(&mut Child) -> T,
    ) -> Result<(Self, T)> {
        let group = Arc::new(ProcessGroup::start()?);
        let mut child = command
            .process_group(group.id())
            .kill_on_drop(true)
            .spawn()?;
        let streams = pipes(&mut child);
        let child_group = group.clone();
        let (exited, exit) = watch::channel(None);
        tokio::spawn(async move {
            let status = child.wait().await;
            // Descendants can keep stdout/stderr open after a provider crash.
            // Release those writers so the adapter can drain the last frames.
            child_group.terminate();
            let _ = exited.send(Some(status));
        });
        Ok((Self { group, exit }, streams))
    }

    pub fn wait(&self) -> impl Future<Output = Result<ExitStatus>> + use<> {
        let mut exit = self.exit.clone();
        async move {
            let done = exit.wait_for(Option::is_some).await?;
            match done.as_ref().expect("waited for the exit status") {
                Ok(status) => Ok(*status),
                Err(error) => anyhow::bail!("waiting for provider exit: {error}"),
            }
        }
    }

    pub fn status(&self) -> Option<ExitStatus> {
        self.exit.borrow().as_ref()?.as_ref().ok().copied()
    }

    pub fn terminate(&self) {
        self.group.terminate();
    }
}

impl Drop for ProviderProcess {
    fn drop(&mut self) {
        // Signal synchronously before another turn can claim this thread. The
        // waiter keeps ownership of the provider until the OS reaps it.
        self.terminate();
    }
}
