use super::{Connection, CommandContext, Invocation};
use crate::{
    model::{CodexCommand, Control, Provider, ReviewTarget, UserCommand},
    runtime::Runtime,
    worktrees::git,
};
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::HashSet, path::Path};

pub(super) const COMMANDS: &[(&str, &str)] = &[
    ("status", "Show this thread’s settings and context usage"),
    (
        "plan",
        "Enable plan mode, add a planning prompt, or type off",
    ),
    (
        "review",
        "Review changes, a base branch, a commit, or custom instructions",
    ),
    ("compact", "Compact this conversation’s context"),
    (
        "diff",
        "View staged and unstaged changes and untracked files",
    ),
    (
        "skills",
        "Browse skills or use /skills NAME with an optional prompt",
    ),
    ("mcp", "List MCP servers, or add verbose to see their tools"),
    ("plugins", "List installed Codex plugins"),
    ("apps", "List installed Codex apps and their availability"),
    (
        "init",
        "Ask Codex to create or update this project’s AGENTS.md",
    ),
    ("rename", "Rename this Orbmux thread"),
    ("pwd", "Show the working directory on the execution host"),
    ("cwd", "Show the working directory (alias for /pwd)"),
    (
        "native",
        "Show how to open this session in Codex’s full terminal menu",
    ),
];

impl Runtime {
    pub(super) async fn invoke_codex_action(
        &self,
        key: &str,
        context: &CommandContext,
        invocation: &Invocation,
    ) -> Result<String> {
        let name = invocation.name.as_str();
        let args = invocation.arguments.trim();
        match name {
            "status" | "diff" | "pwd" | "cwd" | "init" | "compact" | "plugins" | "apps"
            | "native" => {
                ensure!(args.is_empty(), "/{name} takes no arguments");
            }
            "mcp" => ensure!(matches!(args, "" | "verbose"), "use /mcp or /mcp verbose"),
            _ => {}
        }
        match name {
            "pwd" | "cwd" => return Ok(context.directory.display().to_string()),
            "native" => {
                let threads = self.lock();
                let state = threads.store.data.thread(key)?;
                let id = state
                    .provider_thread_id
                    .as_deref()
                    .context("send a first turn to get a resumable Codex session")?;
                let cwd = context
                    .directory
                    .to_str()
                    .context("the working directory is not UTF-8")?;
                let line = shlex::try_join(["codex", "-C", cwd, "resume", id])?;
                return Ok(format!(
                    "On {} after the current turn finishes, run\n\n{line}\n\nType / in Codex to browse its full menu. Orbmux records turns started in its own reader.",
                    self.config.host()
                ));
            }
            "diff" => {
                let directory = context.directory.clone();
                return tokio::task::spawn_blocking(move || git::working_diff(&directory)).await?;
            }
            "status" => {
                let menu = self.command_menu(context, false).await?;
                let settings = menu.commands.iter().filter_map(|cmd| {
                    cmd.current
                        .as_ref()
                        .map(|value| format!("{}  {value}", cmd.name))
                });
                let threads = self.lock();
                let state = threads.store.data.thread(key)?;
                let mut lines = vec![
                    format!("Thread  {}", state.context.thread_name),
                    format!("Orbmux  {key}"),
                    format!(
                        "Codex session  {}",
                        state
                            .provider_thread_id
                            .as_deref()
                            .unwrap_or("awaiting first turn")
                    ),
                    format!("Directory  {}", state.context.directory.display()),
                    format!("Status  {}", state.summary().status.label()),
                ];
                lines.extend(settings);
                let reading = &state.readings;
                let usage = match (
                    reading.context_used,
                    reading.context_limit,
                    reading.context_percent,
                ) {
                    (Some(used), Some(limit), _) => format!("{used} / {limit} tokens"),
                    (Some(used), _, _) => format!("{used} tokens"),
                    (_, _, Some(percent)) => format!("{percent:.0}%"),
                    _ => "no token usage reported yet".into(),
                };
                lines.push(format!("Context  {usage}"));
                return Ok(lines.join("\n"));
            }
            "apps" | "plugins" | "mcp" | "skills" if name != "skills" || args.is_empty() => {
                let argv = self.config.worker_for(Provider::Codex)?;
                return tokio::time::timeout(
                    super::TIMEOUT,
                    inventory(&argv, &context.directory, name, args),
                )
                .await
                .with_context(|| format!("timed out loading Codex /{name}"))?;
            }
            _ => {}
        }

        self.lock().store.edit_thread(key, |state| {
            ensure!(
                CommandContext::new(state, self.config.provider) == *context,
                "reopen /commands to use the updated thread settings"
            );
            let command = match name {
                "rename" => {
                    ensure!(!args.is_empty(), "enter /rename followed by a thread name");
                    state.control(Control::RenameThread { name: args.into() })?;
                    return Ok(format!("Renamed thread to {args}"));
                }
                "plan" => {
                    let enabled = args != "off";
                    state.codex_plan_mode = Some(enabled);
                    state.provider_settings.provider = Some(Provider::Codex);
                    if matches!(args, "" | "on" | "off") {
                        return Ok(format!(
                            "Codex plan mode {}",
                            if enabled { "on" } else { "off" }
                        ));
                    }
                    CodexCommand::Plan {
                        prompt: args.into(),
                    }
                }
                "compact" => {
                    ensure!(
                        state.provider_thread_id.is_some(),
                        "send a first turn before compacting this conversation"
                    );
                    CodexCommand::Compact
                }
                "review" => CodexCommand::Review {
                    target: review_target(args)?,
                },
                "init" => CodexCommand::Init,
                "skills" => {
                    let (name, prompt) = args.split_once(char::is_whitespace).unwrap_or((args, ""));
                    CodexCommand::Skill {
                        name: name.into(),
                        prompt: prompt.trim_start().into(),
                    }
                }
                _ => bail!("Unknown Codex command /{name}"),
            };
            ensure!(
                state.summary().pending_request.is_none(),
                "answer the pending request before running a Codex command"
            );
            state.queue_user_input(invocation.text(), Some(UserCommand::Codex(command)))?;
            state.provider_settings.provider = Some(Provider::Codex);
            Ok(format!("Queued Codex command /{name}"))
        })
    }
}

fn review_target(args: &str) -> Result<ReviewTarget> {
    let (kind, value) = args.split_once(char::is_whitespace).unwrap_or((args, ""));
    let value = value.trim();
    Ok(match kind {
        "" => ReviewTarget::UncommittedChanges,
        "base" | "commit" => {
            ensure!(
                !value.is_empty() && value.split_whitespace().count() == 1,
                "use /review {kind} followed by a single Git revision"
            );
            if kind == "base" {
                ReviewTarget::BaseBranch {
                    branch: value.into(),
                }
            } else {
                ReviewTarget::Commit {
                    sha: value.into(),
                    title: None,
                }
            }
        }
        _ => ReviewTarget::Custom {
            instructions: args.into(),
        },
    })
}

#[derive(Deserialize)]
pub(in crate::provider) struct Skill {
    pub name: String,
    pub path: String,
    description: String,
    enabled: bool,
}

pub(in crate::provider) async fn skills(peer: &mut Connection, cwd: &Path) -> Result<Vec<Skill>> {
    #[derive(Deserialize)]
    struct Entry {
        skills: Vec<Skill>,
    }
    let response = peer.call("skills/list", json!({"cwds":[cwd]})).await?;
    let entries: Vec<Entry> =
        serde_json::from_value(response["data"].clone()).context("invalid Codex skill list")?;
    Ok(entries
        .into_iter()
        .flat_map(|e| e.skills)
        .filter(|s| s.enabled)
        .collect())
}

async fn inventory(argv: &[String], cwd: &Path, name: &str, args: &str) -> Result<String> {
    let mut peer = Connection::spawn(argv, cwd)?;
    peer.initialize().await?;
    let mut lines = Vec::new();
    let title = match name {
        "skills" => {
            lines.extend(
                skills(&mut peer, cwd)
                    .await?
                    .into_iter()
                    .map(|s| format!("{}  {}", s.name, s.description)),
            );
            "Available skills · /skills NAME [prompt]"
        }
        "plugins" => {
            let reply = peer.call("plugin/installed", json!({"cwds":[cwd]})).await?;
            for market in reply["marketplaces"]
                .as_array()
                .context("missing Codex marketplace list")?
            {
                for plugin in market["plugins"]
                    .as_array()
                    .context("missing Codex plugin list")?
                {
                    if plugin["installed"] == true {
                        let label = plugin["name"]
                            .as_str()
                            .context("missing Codex plugin name")?;
                        let state = if plugin["enabled"] == false {
                            "disabled"
                        } else {
                            "enabled"
                        };
                        lines.push(format!("{label}  {state}"));
                    }
                }
            }
            "Installed plugins"
        }
        "apps" => {
            let result = peer.call("app/installed", json!({})).await?;
            for app in result["apps"]
                .as_array()
                .context("missing installed Codex apps")?
            {
                let label = app["runtimeName"]
                    .as_str()
                    .or_else(|| app["id"].as_str())
                    .context("missing Codex app ID")?;
                let state = if app["enabled"] == false {
                    "disabled"
                } else if app["callable"] == true {
                    "available"
                } else {
                    "no available tools"
                };
                lines.push(format!("{label}  {state}"));
            }
            "Installed apps"
        }
        "mcp" => {
            let mut cursor = Value::Null;
            let mut seen = HashSet::new();
            loop {
                let result = peer
                    .call(
                        "mcpServerStatus/list",
                        json!({"cursor":cursor,"detail":"toolsAndAuthOnly"}),
                    )
                    .await?;
                for row in result["data"]
                    .as_array()
                    .context("missing Codex catalog data")?
                {
                    let label = row["name"].as_str().context("missing Codex catalog name")?;
                    let tools = row["tools"].as_object().context("missing MCP tool list")?;
                    let mut names: Vec<_> = tools.keys().map(String::as_str).collect();
                    names.sort();
                    let detail = if !row["toolsError"].is_null() {
                        "tool discovery failed".into()
                    } else if args == "verbose" && !names.is_empty() {
                        names.join(", ")
                    } else {
                        format!("{} tools", names.len())
                    };
                    lines.push(format!("{label}  {detail}"));
                }
                let Some(next) = result["nextCursor"].as_str() else {
                    break;
                };
                ensure!(
                    seen.insert(next.to_owned()),
                    "Codex returned a repeated /{name} cursor"
                );
                cursor = json!(next);
            }
            "MCP servers"
        }
        _ => unreachable!(),
    };
    lines.sort();
    lines.dedup();
    if lines.is_empty() {
        lines.push("None available".into());
    }
    Ok(format!("{title}\n{}", lines.join("\n")))
}
