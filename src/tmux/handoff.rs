//! tmux's detach-client -E replaces the invoking terminal client. On the way
//! back, tmux reads and draws on its tty, leaving stdout available to pass the
//! next origin to the waiting Orbmux UI. This preserves even an unsent draft.
use super::{Viewer, display, path_str, tmux};
use crate::{api::Api, config::Config, ui::client};
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use std::{
    env,
    io::{IsTerminal, Write},
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

const RESUME: &str = "ORBMUX_RESUME_CLIENT";
const HEADER: &str = "orbmux-resume ";

#[derive(Clone, Serialize, Deserialize)]
pub struct Settings {
    pub prefix: String,
    pub prefix2: String,
    pub toggle: String,
    pub new_window: String,
    pub workspace: String,
    pub sessions: String,
    pub reply: char,
    pub active_style: String,
    pub prompt_style: String,
    #[serde(default)]
    pub window_style: String,
    #[serde(default)]
    pub base_index: usize,
}

impl Settings {
    pub fn read(target: &str) -> Result<Self> {
        let raw = display(
            target,
            concat!(
                "#{prefix}\n#{prefix2}\n#{@orbmux-bound-dashboard}\n#{@orbmux-bound-picker}\n",
                "#{@orbmux-bound-workspace}\n#{@orbmux-bound-sessions}\n#{@orbmux-reply-key}\n",
                "#{window-status-current-style}\n#{pane-active-border-style}\n",
                "#{window-style},#{window-active-style}\n#{base-index}"
            ),
        )?;
        Ok(Self::from_options(&raw))
    }

    fn from_options(raw: &str) -> Self {
        let mut values = raw.split('\n');
        let mut field = |default: &str| {
            values
                .next()
                .filter(|s| !s.is_empty())
                .unwrap_or(default)
                .to_owned()
        };
        Self {
            prefix: field("C-b"),
            prefix2: field("None"),
            toggle: field("a"),
            new_window: field("c"),
            workspace: field("w"),
            sessions: field("s"),
            reply: field("i").chars().next().unwrap_or('i'),
            active_style: field(""),
            prompt_style: field(""),
            window_style: field(""),
            base_index: field("0").parse().unwrap_or_default(),
        }
    }

    pub fn sequence(&self, key: &str) -> String {
        let prefix = if self.prefix == "None" {
            &self.prefix2
        } else {
            &self.prefix
        };
        format!("{prefix} {key}")
            .replace("C-", "Ctrl+")
            .replace("M-", "Alt+")
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self::from_options("")
    }
}

#[derive(Serialize, Deserialize)]
pub struct Origin {
    socket: PathBuf,
    server_pid: String,
    session: String,
    window: String,
    pane: String,
    flags: String,
    pub directory: PathBuf,
    pub settings: Settings,
    console: Option<PathBuf>,
}

fn quoted(path: &Path) -> Result<String> {
    Ok(format!("'{}'", path_str(path)?.replace('\'', "'\\''")))
}

pub fn switch(viewer: &Viewer, config: &Path) -> Result<()> {
    let target = viewer.target()?;
    let lifecycle = display(
        &target,
        "#{destroy-unattached} #{session_attached} #{session_group_size} #{exit-unattached}",
    )?;
    let mut fields = lifecycle.split(' ');
    let destroy = fields.next().unwrap_or_default();
    let last_in_session = fields.next() == Some("1");
    let group_size: usize = fields.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let exit_unattached = matches!(fields.next(), Some("1" | "on"));
    let closes_session = match destroy {
        "on" | "1" => true,
        "keep-last" => group_size > 1,
        "keep-group" => group_size != 1,
        _ => false,
    };
    ensure!(
        !(last_in_session && closes_session),
        "destroy-unattached would close the current tmux session"
    );
    if exit_unattached {
        ensure!(
            tmux(&["list-clients", "-F", "#{client_name}"])?
                .lines()
                .count()
                > 1,
            "exit-unattached would stop the tmux server"
        );
    }
    let flags = tmux(&[
        "display-message",
        "-p",
        "-c",
        &viewer.client,
        "#{client_flags}",
    ])?;
    let origin = Origin::capture(&target, &flags)?;
    let data = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&origin)?);
    let command = format!(
        "exec {} -c {} tmux attach {data}",
        quoted(&env::current_exe()?)?,
        quoted(config)?
    );
    tmux(&["detach-client", "-t", &viewer.client, "-E", &command])?;
    Ok(())
}

impl Origin {
    pub fn current() -> Result<Self> {
        Self::capture("", "").context("no running tmux session to switch to")
    }

    fn capture(target: &str, flags: &str) -> Result<Self> {
        let ids = display(target, "#{pid} #{session_id} #{window_id} #{pane_id}")?;
        let mut ids = ids.split_whitespace();
        let server_pid = ids.next().context("the tmux server has exited")?;
        let session = ids.next().context("the tmux session has closed")?;
        let window = ids.next().context("the tmux window has closed")?;
        let pane = ids.next().context("the tmux pane has closed")?;
        let target = &format!("{session}:{window}.{pane}");
        Ok(Self {
            socket: display(target, "#{socket_path}")?.into(),
            server_pid: server_pid.into(),
            session: session.into(),
            window: window.into(),
            pane: pane.into(),
            flags: flags
                .split(',')
                .filter(|f| {
                    matches!(
                        *f,
                        "read-only" | "ignore-size" | "active-pane" | "no-detach-on-destroy"
                    )
                })
                .collect::<Vec<_>>()
                .join(","),
            directory: display(target, "#{pane_current_path}")?.into(),
            settings: Settings::read(target)?,
            console: if display(target, "#{@orbmux-view}")? == "shell" {
                Some(
                    PathBuf::from(display(target, "#{@orbmux-script}")?)
                        .with_file_name("console.bash"),
                )
            } else {
                None
            },
        })
    }

    fn decode(data: &str) -> Result<Self> {
        Ok(serde_json::from_slice(&URL_SAFE_NO_PAD.decode(data)?)?)
    }

    fn tmux(&self) -> Command {
        let mut cmd = Command::new("tmux");
        cmd.args(["-N", "-S"])
            .arg(&self.socket)
            .env_remove("TMUX")
            .env_remove("TMUX_PANE");
        cmd
    }

    fn attach(&self) -> Result<Command> {
        let listing = self
            .tmux()
            .args([
                "list-panes",
                "-a",
                "-F",
                "#{pid} #{session_id} #{window_id} #{pane_id}",
            ])
            .output()?;
        let listing = String::from_utf8(listing.stdout)?;
        let mut cmd = self.tmux();
        cmd.arg("attach-session");
        if !self.flags.is_empty() {
            cmd.arg("-f").arg(&self.flags);
        }
        // Pane, window and session IDs can be reused by a replacement server.
        // Prefer the surviving part of the original target on this server.
        let mut same_server = false;
        let mut target = None;
        for line in listing.lines() {
            let fields: Vec<_> = line.split_whitespace().collect();
            let [pid, session, window, pane] = fields.as_slice() else {
                continue;
            };
            if *pid != self.server_pid {
                continue;
            }
            same_server = true;
            if *session != self.session {
                continue;
            }
            target.get_or_insert_with(|| self.session.clone());
            if *pane == self.pane {
                target = Some(format!("{session}:{window}.{pane}"));
                break;
            }
            if *window == self.window {
                target = Some(format!("{session}:{window}"));
            }
        }
        ensure!(same_server, "the original tmux server has closed");
        if let Some(target) = target {
            cmd.arg("-t").arg(target);
        }
        Ok(cmd)
    }

    /// None means the user detached from tmux normally and is back at the shell.
    pub fn visit_tmux(&self) -> Result<Option<Self>> {
        let output = self
            .attach()?
            .env(RESUME, "1")
            .stdin(Stdio::inherit())
            .stderr(Stdio::inherit())
            .output()?;
        if let Some(data) = std::str::from_utf8(&output.stdout)
            .ok()
            .and_then(|s| s.trim_end().strip_prefix(HEADER))
        {
            return Ok(Some(Self::decode(data)?));
        }
        std::io::stdout().write_all(&output.stdout)?;
        ensure!(output.status.success(), "could not reattach to tmux");
        Ok(None)
    }
}

pub async fn enter(api: &Api<'_>, config: &Config, path: &Path, data: &str) -> Result<()> {
    if env::var_os(RESUME).is_some() && !std::io::stdout().is_terminal() {
        println!("{HEADER}{data}");
        return Ok(());
    }
    let mut origin = Origin::decode(data)?;
    let result = if let Some(rc) = &origin.console {
        Command::new("bash")
            .arg("--noprofile")
            .arg("--rcfile")
            .arg(rc)
            .arg("-i")
            .env("ORBMUX_BIN", env::current_exe()?)
            .env("ORBMUX_CONFIG", path)
            .env("ORBMUX_PREFIX", &origin.settings.prefix)
            .env("ORBMUX_PREFIX2", &origin.settings.prefix2)
            .env("ORBMUX_KEY", &origin.settings.toggle)
            .current_dir(&origin.directory)
            .status()
            .context("opening the Orbmux shell")
            .map(|_| client::Exit::Close)
    } else {
        client::run_view(
            api,
            config,
            None,
            Some(origin.directory.clone()),
            None,
            Some(&mut origin),
        )
        .await
    };
    match result {
        Ok(client::Exit::Detached) => return Ok(()),
        Err(err) => eprintln!("Orbmux: {err:#}"),
        Ok(client::Exit::Close) => {}
    }
    Err(origin.attach()?.exec().into())
}
