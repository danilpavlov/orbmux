use crate::{api::Api, config::Config};
use anyhow::{Context, Result, bail, ensure};
use std::{
    fs::{File, OpenOptions},
    os::unix::{fs::OpenOptionsExt, process::CommandExt},
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

async fn running(api: &Api<'_>) -> Result<bool> {
    match api.get("/sessions").send().await {
        Ok(response) => {
            response
                .error_for_status()?
                .json::<Vec<crate::catalog::Session>>()
                .await
                .context("checking the local orb")?;
            Ok(true)
        }
        Err(err) if err.is_connect() => Ok(false),
        Err(err) => Err(err.into()),
    }
}

/// Serialize cold starts from simultaneous terminals. The server itself owns
/// the listening socket and state lock for the rest of its lifetime.
pub async fn start(path: &Path, config: &Config, api: &Api<'_>) -> Result<()> {
    if running(api).await? {
        return Ok(());
    }
    let lock = File::open(&config.directory)?;
    lock.lock()?;
    if running(api).await? {
        return Ok(());
    }
    let log = config.directory.join("orb.log");
    let stderr = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(&log)?;
    let mut command = Command::new(std::env::current_exe()?);
    command
        .arg("-c")
        .arg(path.canonicalize()?)
        .arg("serve")
        .env_remove("TMUX")
        .env_remove("TMUX_PANE")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(stderr);
    // setsid is async-signal-safe. The daemon must outlive the foreground
    // terminal, its process group, and the tmux server that launched it.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = command.spawn().context("starting the orb daemon")?;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if running(api).await? {
            std::thread::spawn(move || child.wait());
            return Ok(());
        }
        if let Some(status) = child.try_wait()? {
            bail!("orb daemon exited with {status}, see {}", log.display());
        }
        ensure!(
            Instant::now() < deadline,
            "orb daemon is still starting, see {}",
            log.display()
        );
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
}
