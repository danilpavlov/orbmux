//! Terminal handoff and optional thread readers in the invoking tmux client.
pub mod handoff;

use crate::{
    api::{self, Api},
    catalog::{ParkDraft, Session},
    config::{Config, address_parts},
    hosts::{HostInfo, Placement},
    model::{Control, ThreadSummary},
    ui::{
        client,
        layout::{Theme, chooser, gutter, inset, numbered_label},
        terminal::{self, Terminal},
    },
};
use anyhow::{Context, Result, ensure};
use clap::{Args, Subcommand};
use crossterm::{
    event::{self, Event, KeyCode, KeyEventKind},
    terminal::size,
};
use std::{
    env,
    path::{Path, PathBuf},
    process::Command,
};
use uuid::Uuid;

#[derive(Subcommand)]
pub enum Action {
    SyncWindow {
        window: String,
    },
    Toggle(Viewer),
    Choose(Viewer),
    Picker(Viewer),
    Attach {
        context: String,
    },
    Read {
        address: String,
        #[arg(long)]
        compose: bool,
    },
}

/// Captured by tmux at the keypress, before another client can change focus.
#[derive(Args, Clone)]
pub struct Viewer {
    pub(crate) client: String,
    pub(crate) session: String,
    pub(crate) pane: String,
}

pub(crate) fn tmux(args: &[&str]) -> Result<String> {
    let mut command = Command::new("tmux");
    for arg in args {
        // tmux splits even argv (without a shell) at a trailing semicolon.
        if let Some(start) = arg.strip_suffix(';') {
            command.arg(format!("{start}\\;"));
        } else {
            command.arg(arg);
        }
    }
    let out = command.output().context("running tmux")?;
    ensure!(
        out.status.success(),
        "tmux {}: {}",
        args[0],
        String::from_utf8_lossy(&out.stderr).trim_end()
    );
    let mut text = String::from_utf8(out.stdout)?;
    if text.ends_with('\n') {
        text.pop();
    }
    Ok(text)
}

pub(crate) fn display(target: &str, format: &str) -> Result<String> {
    tmux(&["display-message", "-p", "-t", target, format])
}

fn path_str(path: &Path) -> Result<&str> {
    path.to_str()
        .context("tmux configuration path must be UTF-8")
}

async fn sync_window(config: &Config, window: &str) -> Result<()> {
    let _lock = config.lock_navigation()?;
    let key = display(window, "#{@orbmux-thread}")?;
    if key.is_empty() {
        return Ok(());
    }
    let owner = Config::load(Path::new(&display(window, "#{@orbmux-owner}")?))?;
    let name = display(window, "#{window_name}")?;
    api::body(
        Api::new(&owner)?
            .control(Control::RenameThread { name })
            .query(&[("thread", key)]),
    )
    .await?;
    Ok(())
}

impl Viewer {
    fn target(&self) -> Result<String> {
        let window = display(&self.pane, "#{window_id}")?;
        ensure!(!window.is_empty(), "the invoking pane has closed");
        Ok(format!("{}:{window}.{}", self.session, self.pane))
    }

    fn popup(&self, path: &Path) -> Result<()> {
        let exe = env::current_exe()?;
        let args = [
            "display-popup",
            "-E",
            "-c",
            &self.client,
            "-t",
            &self.pane,
            "-T",
            "Orbmux",
            "-w",
            "70%",
            "-h",
            "55%",
            path_str(&exe)?,
            "-c",
            path_str(path)?,
            "tmux",
            "picker",
            &self.client,
            &self.session,
            &self.pane,
        ];
        tmux(&args)?;
        Ok(())
    }

    fn open_thread(&self, config: &Config, owner: &Path, row: &ThreadSummary) -> Result<()> {
        let _lock = config.lock_navigation()?;
        let key = format!("{}/{}", row.execution_host, row.thread_id);
        let panes = tmux(&[
            "list-panes",
            "-s",
            "-t",
            &self.session,
            "-F",
            "#{pane_id} #{@orbmux-reader}",
        ])?;
        let open = panes
            .lines()
            .filter_map(|l| l.split_once(' '))
            .find(|(_, id)| *id == key);
        let pane = if let Some((pane, _)) = open {
            tmux(&[
                "set-option",
                "-p",
                "-t",
                pane,
                "@orbmux-opened",
                &Uuid::new_v4().to_string(),
            ])?;
            pane.to_owned()
        } else {
            let exe = env::current_exe()?;
            let target = format!("{}:", self.session);
            let name = row.thread_name.replace('#', "##"); // new-window -n takes a tmux format.
            let args = [
                "new-window",
                "-dP",
                "-F",
                "#{pane_id}",
                "-t",
                &target,
                "-n",
                &name,
                path_str(&exe)?,
                "-c",
                path_str(owner)?,
                "tmux",
                "read",
                &key,
                "--compose",
            ];
            let pane = tmux(&args)?;
            for (scope, option, value) in [
                ("-p", "remain-on-exit", "off"),
                ("-w", "@orbmux-owner", path_str(owner)?),
                ("-p", "@orbmux-reader", key.as_str()),
                ("-w", "@orbmux-thread", key.as_str()),
            ] {
                if let Err(e) = tmux(&["set-option", scope, "-t", &pane, option, value]) {
                    let _ = tmux(&["kill-pane", "-t", &pane]);
                    return Err(e);
                }
            }
            pane
        };
        let window = display(&pane, "#{window_id}")?;
        tmux(&["select-pane", "-t", &pane])?;
        tmux(&["select-window", "-t", &format!("{}:{window}", self.session)])?;
        Ok(())
    }
}

fn choose(
    terminal: &mut Terminal,
    theme: Theme,
    headings: &[String],
    labels: &[String],
    selected: &mut usize,
    details: &[String],
    base_index: Option<usize>,
) -> Result<bool> {
    let keys: &[&str] = if labels.is_empty() {
        &["Esc cancel"]
    } else if base_index.is_some() {
        &["↑/↓ select", "digit / Enter confirm", "Esc cancel"]
    } else {
        &["↑/↓ select", "Enter confirm", "Esc cancel"]
    };
    loop {
        let (w, h) = size()?;
        let (w, h) = (usize::from(w), usize::from(h));
        let margin = gutter(w);
        let mut lines = chooser(
            headings,
            labels,
            *selected,
            details,
            keys,
            (w - 2 * margin, h),
            theme,
        );
        inset(&mut lines, margin);
        terminal.draw(lines, None)?;
        match event::read()? {
            Event::Resize(..) => terminal.resized(),
            Event::Key(key) if key.kind != KeyEventKind::Release => match key.code {
                KeyCode::Esc | KeyCode::Char('q') => return Ok(false),
                KeyCode::Up | KeyCode::Char('k') => *selected = selected.saturating_sub(1),
                KeyCode::Down | KeyCode::Char('j') => {
                    *selected = (*selected + 1).min(labels.len().saturating_sub(1))
                }
                KeyCode::Enter if !labels.is_empty() => return Ok(true),
                _ => {
                    if let Some(index) = base_index.and_then(|base| terminal::list_index(key, base))
                        && index < labels.len()
                    {
                        *selected = index;
                        return Ok(true);
                    }
                }
            },
            _ => {}
        }
    }
}

async fn picker(api: &Api<'_>, config: &Config, local: &Path, viewer: &Viewer) -> Result<()> {
    let me = config.host();
    let mut sessions: Vec<Session> = api::json(api.get("/sessions")).await?;
    sessions.retain(|s| s.session_host == me && !s.archived && s.deletion_pending.is_none());
    sessions
        .sort_by(|a, b| (&a.session_name, &a.session_id).cmp(&(&b.session_name, &b.session_id)));
    let settings = handoff::Settings::read(&viewer.target()?).unwrap_or_default();
    let labels: Vec<_> = sessions
        .iter()
        .zip(settings.base_index..)
        .map(|(s, number)| numbered_label(number, &format!("{} · {}", s.session_name, s.key())))
        .collect();
    let mut selected = 0;
    let theme = terminal::theme(&settings);
    let mut terminal = Terminal::open()?;
    let details = if sessions.is_empty() {
        vec!["Create a session in the Orbmux dashboard.".into()]
    } else {
        vec![]
    };
    if !choose(
        &mut terminal,
        theme,
        &["Orbmux session for this thread".into()],
        &labels,
        &mut selected,
        &details,
        Some(settings.base_index),
    )? {
        return Ok(());
    }
    let session = &sessions[selected];
    let key = session.key();
    let directory = PathBuf::from(display(&viewer.pane, "#{pane_current_path}")?);
    let id = Uuid::new_v4();
    let mut hosts = vec![me.to_owned()];
    let listed: Result<Vec<HostInfo>> =
        api::json(api.get("/hosts").query(&[("online_only", true)])).await;
    let mut details = Vec::new();
    match listed {
        Ok(list) => hosts.extend(list.into_iter().map(|h| h.host).filter(|name| name != me)),
        Err(e) => details.push(format!("{me} unavailable · {e}")),
    }
    let labels: Vec<_> = hosts
        .iter()
        .map(|h| {
            if h == me {
                format!("{me} (this machine)")
            } else {
                h.clone()
            }
        })
        .collect();
    let headings = [
        "Run this thread on".into(),
        format!("Session {} on {me}", session.session_name),
    ];
    let mut host_index = 0;
    while choose(
        &mut terminal,
        theme,
        &headings,
        &labels,
        &mut host_index,
        &details,
        None,
    )? {
        let host = &hosts[host_index];
        viewer.target()?;
        let record: Session =
            api::json(api.get("/sessions/lookup").query(&[("session", &key)])).await?;
        ensure!(
            !record.archived && record.deletion_pending.is_none(),
            "Orbmux session is no longer active"
        );
        let draft = ParkDraft {
            session: key.clone(),
            session_name: Some(record.session_name),
            name: "New thread".into(),
            text: String::new(),
            provider_settings: Default::default(),
            private_checkout: None,
            directory: (host == me).then(|| directory.clone()),
        };
        let row: Result<ThreadSummary> = api::json(
            api.post("/threads")
                .query(&Placement {
                    host: Some(host.clone()),
                    empty_thread_id: Some(id),
                    request_id: None,
                })
                .json(&draft),
        )
        .await;
        let opened = row.and_then(|row| {
            ensure!(
                row.execution_host == *host && row.thread_id == id.to_string(),
                "unexpected placement"
            );
            viewer.open_thread(config, local, &row)
        });
        match opened {
            Ok(()) => return Ok(()),
            Err(e) => details = vec![format!("{host} unavailable · {e}")],
        }
    }
    Ok(())
}

pub async fn run(action: Action, api: &Api<'_>, config: &Config, local: &Path) -> Result<()> {
    let local = local.canonicalize()?;
    match action {
        Action::SyncWindow { window } => sync_window(config, &window).await,
        Action::Toggle(viewer) => {
            crate::daemon::start(&local, config, api).await?;
            handoff::switch(&viewer, &local)
        }
        Action::Attach { context } => handoff::enter(api, config, &local, &context).await,
        Action::Choose(viewer) => {
            crate::daemon::start(&local, config, api).await?;
            viewer.popup(&local)
        }
        Action::Picker(viewer) => picker(api, config, &local, &viewer).await,
        Action::Read { address, compose } => {
            address_parts(&address)?;
            client::run_view(api, config, Some(address), None, Some(compose), None)
                .await
                .map(|_| ())
        }
    }
}
