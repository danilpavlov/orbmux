mod a2a;
mod api;
mod catalog;
mod config;
mod daemon;
mod hosts;
mod model;
mod plugins {
    pub mod review;
}
mod provider;
mod runtime;
mod server;
mod sessions {
    pub mod archive;
    pub mod delete;
}
mod store;
mod tmux;
mod ui;
mod worker;
mod workspaces;
mod worktrees {
    pub mod feature;
    pub mod git;
}

use anyhow::{Result, ensure};
use clap::{Parser, Subcommand};
use config::Config;
use model::{Control, lifecycle::RequestId};
use provider::{Decision, RequestReply};
use std::path::PathBuf;
use uuid::Uuid;

#[derive(Parser)]
#[command(about = "Manage agent threads on their execution orb", version)]
struct Cli {
    #[arg(short, long, value_name = "FILE")]
    config: Option<PathBuf>,
    /// Select a thread by its stable execution address (defaults to the configured thread).
    #[arg(long, global = true, value_name = "ORB/ID")]
    thread: Option<String>,
    #[command(subcommand)]
    command: Option<Action>,
}

#[derive(clap::Args)]
struct RequestTarget {
    /// Orbmux turn ID from status.
    turn_id: String,
    /// Original request ID. Use JSON quotes for a numeric-looking string.
    #[arg(allow_hyphen_values = true)]
    id: RequestId,
}

impl RequestTarget {
    fn reply(self, decision: Decision) -> RequestReply {
        RequestReply {
            turn_id: self.turn_id,
            id: self.id,
            decision,
        }
    }
}

#[derive(Subcommand)]
enum Action {
    #[command(hide = true)]
    Tmux {
        #[command(subcommand)]
        action: tmux::Action,
    },
    /// Run the owning orb on this machine.
    Serve,
    /// Start the local orb in the background, or reuse its running daemon.
    Start,
    /// Browse live threads, park a draft, reply, and review results in the terminal.
    #[command(visible_alias = "attach")]
    Dashboard {
        /// Starting pane directory on the execution host for new feature threads.
        #[arg(long)]
        directory: Option<PathBuf>,
    },
    /// Show the live thread, peer deliveries, Autopilot and turn history as JSON.
    Status,
    /// List thread summaries on this orb and its descendants.
    List,
    /// List reachable execution hosts in picker order.
    Hosts {
        /// Include offline hosts, their last contact and cached summaries.
        #[arg(long)]
        all: bool,
    },
    /// List active feature sessions known to this execution orb.
    ListSessions {
        /// Include archived sessions.
        #[arg(long)]
        all: bool,
    },
    /// Look up a feature session by its stable host/id.
    Session { session: String },
    /// Create a feature session under a stable host/id.
    CreateSession(catalog::SessionName),
    /// Save a new unsent idea and print its stable thread identity.
    Park {
        #[command(flatten)]
        draft: catalog::ParkDraft,
        /// Choose the execution orb. Defaults to this orb.
        #[arg(long)]
        host: Option<String>,
        /// Reuse this ID to retry a placement after a lost reply.
        #[arg(long)]
        request_id: Option<Uuid>,
    },
    #[command(flatten)]
    Checkout(worktrees::feature::CheckoutCommand),
    /// Send this thread's saved draft to the worker.
    Send,
    /// Choose the provider and optional model for a thread before its first turn.
    ConfigureProvider(model::ProviderSettings),
    /// Hide the selected thread without stopping its work.
    ArchiveThread,
    /// Return the selected thread to its active list.
    RestoreThread,
    /// Change the selected thread's display name.
    RenameThread { name: String },
    /// Change the display name of a feature session by its stable host/id.
    RenameSession(catalog::SessionName),
    /// Move a feature session on its owning orb to Archived.
    ArchiveSession { session: String },
    /// Return an archived feature session to Active.
    RestoreSession { session: String },
    /// Preview session deletion, or act on a specific confirmation.
    DeleteSession {
        session: String,
        #[arg(long, conflicts_with = "cancel")]
        confirm: Option<Uuid>,
        #[arg(long)]
        cancel: Option<Uuid>,
    },
    /// Send a human message. This can answer a pending human stop.
    Say { text: String },
    /// Accept the submitted result with this UUID from status.
    Accept { result_id: Uuid },
    /// Answer a provider question. For grouped Codex questions pass a JSON object keyed by question ID.
    Answer {
        #[command(flatten)]
        target: RequestTarget,
        text: String,
    },
    /// Approve the specified provider request once.
    Approve(RequestTarget),
    /// Decline the specified provider request.
    Decline(RequestTarget),
    /// Start a bounded Autopilot goal for the thread.
    Autopilot {
        goal: String,
        #[arg(long, default_value_t = 30)]
        every: u64,
        #[arg(long, default_value_t = 8)]
        turns: u32,
        #[arg(long, default_value = "")]
        directive: String,
    },
    /// Stop this active turn, using its ID from status.
    Stop { turn_id: String },
    /// Take manual control. Peer messages stay queued and the current turn can finish.
    Pause,
    /// Allow automatic turns again. A pending human question still needs a reply.
    Resume,
}

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    let command = cli.command.unwrap_or(Action::Dashboard { directory: None });
    let path = match cli.config {
        Some(path) => path,
        None => config::default_path()?,
    };
    if cli.thread.is_some() {
        ensure!(
            !matches!(
                command,
                Action::Serve
                    | Action::Start
                    | Action::Tmux { .. }
                    | Action::List
                    | Action::Hosts { .. }
                    | Action::Park { .. }
                    | Action::ListSessions { .. }
                    | Action::Session { .. }
                    | Action::CreateSession(_)
                    | Action::RenameSession(_)
                    | Action::ArchiveSession { .. }
                    | Action::RestoreSession { .. }
                    | Action::DeleteSession { .. }
            ),
            "--thread applies to actions on an existing thread"
        );
    }
    let config = Config::load(&path)?;
    if matches!(command, Action::Serve) {
        return server::serve(config).await;
    }
    let api = api::Api::new(&config)?;
    let request = match command {
        Action::Tmux { action } => return tmux::run(action, &api, &config, &path).await,
        Action::Start => return daemon::start(&path, &config, &api).await,
        Action::Dashboard { directory } => {
            daemon::start(&path, &config, &api).await?;
            return ui::client::run(&api, &config, cli.thread, directory).await;
        }
        Action::Status => api.get("/status"),
        Action::List => api.get("/threads"),
        Action::Hosts { all } => api.get("/hosts").query(&[("online_only", !all)]),
        Action::Park {
            draft,
            host,
            request_id,
        } => api
            .post("/threads")
            .query(&hosts::Placement {
                host,
                request_id,
                empty_thread_id: None,
            })
            .json(&draft),
        Action::Checkout(command) => api
            .post("/checkout")
            .json(&command)
            .timeout(std::time::Duration::from_secs(300)),
        Action::ListSessions { all } => {
            let mut sessions: Vec<catalog::Session> = api::json(api.get("/sessions")).await?;
            if !all {
                sessions.retain(|s| !s.archived);
            }
            println!("{}", serde_json::to_string_pretty(&sessions)?);
            return Ok(());
        }
        Action::Session { session } => api.get("/sessions/lookup").query(&[("session", session)]),
        Action::CreateSession(session) => api.post("/sessions").json(&session),
        Action::RenameSession(session) => api.post("/sessions/rename").json(&session),
        Action::ArchiveSession { session } => api.set_archived(session, true),
        Action::RestoreSession { session } => api.set_archived(session, false),
        Action::DeleteSession {
            session,
            confirm,
            cancel,
        } => {
            use sessions::delete::Decision;
            let decision = match (confirm, cancel) {
                (Some(confirmation), _) => Decision::Confirm { confirmation },
                (_, Some(confirmation)) => Decision::Cancel { confirmation },
                _ => Decision::Preview,
            };
            api.delete_session(session, decision)
        }
        Action::Answer { target, text } => api.respond(target.reply(Decision::Answer { text })),
        Action::Approve(target) => api.respond(target.reply(Decision::Approve)),
        Action::Decline(target) => api.respond(target.reply(Decision::Decline)),
        Action::Say { text } => api.control(Control::Say { text }),
        Action::Accept { result_id } => api.control(Control::Accept { result_id }),
        Action::Send => api.control(Control::Send),
        Action::ConfigureProvider(settings) => api.control(Control::ConfigureProvider { settings }),
        Action::ArchiveThread => api.control(Control::ArchiveThread { archived: true }),
        Action::RestoreThread => api.control(Control::ArchiveThread { archived: false }),
        Action::RenameThread { name } => api.control(Control::RenameThread { name }),
        Action::Autopilot {
            goal,
            every,
            turns,
            directive,
        } => api.control(Control::Autopilot {
            goal,
            directive,
            every_seconds: every,
            turns,
        }),
        Action::Stop { turn_id } => api.control(Control::Stop { turn_id }),
        Action::Pause => api.control(Control::Pause),
        Action::Resume => api.control(Control::Resume),
        Action::Serve => unreachable!(),
    };
    let request = match cli.thread {
        Some(thread) => request.query(&[("thread", thread)]),
        None => request,
    };
    let body = api::body(request).await?;
    if !body.is_empty() {
        let json: serde_json::Value = serde_json::from_str(&body)?;
        println!("{}", serde_json::to_string_pretty(&json)?);
    }
    Ok(())
}
