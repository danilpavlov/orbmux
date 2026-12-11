//! Discover commands with the selected adapter in the thread's working directory.
mod cache;
mod codex;
mod models;
use super::{codex::Connection, pi};
use crate::{
    model::{Provider, State, UserCommand},
    runtime::Runtime,
    worktrees::feature::saved_checkout,
};
use anyhow::{Context, Result, bail, ensure};
pub(crate) use cache::CommandCache;
pub(super) use codex::skills;
use serde::{Deserialize, Serialize};
use std::{path::PathBuf, time::Duration};

pub const PATH: &str = "/commands";
pub const TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Deserialize, Serialize)]
pub struct Menu {
    pub provider: Provider,
    pub commands: Vec<Command>,
    /// Remaining catalog lifetime on the execution host. Older orbs omit this field.
    #[serde(default)]
    pub cache_for_ms: u64,
    #[serde(skip)]
    fast_tier: Option<String>,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct Command {
    pub name: String,
    #[serde(default)]
    pub description: String,
    /// Settings offer a closed set of arguments. Other commands can accept free text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub choices: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Invocation {
    pub provider: Provider,
    pub name: String,
    pub arguments: String,
}

impl Invocation {
    fn text(&self) -> String {
        if self.arguments.is_empty() {
            format!("/{}", self.name)
        } else {
            format!("/{} {}", self.name, self.arguments)
        }
    }
}

pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && !name.contains('/')
        && !name.chars().any(|c| c.is_whitespace() || c.is_control())
}

#[derive(PartialEq)]
pub(crate) struct CommandContext {
    provider: Provider,
    directory: PathBuf,
    model: Option<String>,
    effort: Option<String>,
    plan_mode: Option<bool>,
    service_tier: Option<String>,
}

impl CommandContext {
    pub(crate) fn new(state: &State, default: Provider) -> Self {
        let provider = state.provider_settings.provider.unwrap_or(default);
        let same_provider = state.provider_adapter == Some(provider)
            || (state.provider_adapter.is_none()
                && state.provider.as_deref() == Some(provider.label()));
        let readings = same_provider.then_some(&state.readings);
        let model = state.provider_settings.model.clone().or_else(|| {
            readings
                .filter(|_| provider == Provider::Codex)
                .and_then(|r| r.model.clone())
        });
        let effort = state.codex_effort.clone().or_else(|| {
            readings
                .filter(|r| r.model == model)
                .and_then(|r| r.effort.clone())
        });
        Self {
            provider,
            directory: state.context.directory.clone(),
            model,
            effort,
            plan_mode: state.codex_plan_mode,
            service_tier: state.codex_service_tier.clone(),
        }
    }
}

impl Runtime {
    async fn command_context(&self, key: &str) -> Result<CommandContext> {
        let (context, root) = {
            let threads = self.lock();
            let catalog = &threads.store.data;
            (
                CommandContext::new(catalog.thread(key)?, self.config.provider),
                catalog.checkout_root(key).cloned(),
            )
        };
        if let Some(root) = root {
            let directory = context.directory.clone();
            tokio::task::spawn_blocking(move || saved_checkout(&directory, &root)).await??;
        }
        Ok(context)
    }

    async fn command_menu(&self, context: &CommandContext, refresh: bool) -> Result<Menu> {
        let argv = self.config.worker_for(context.provider)?;
        tokio::time::timeout(TIMEOUT, self.command_cache.menu(context, &argv, refresh))
            .await
            .with_context(|| format!("timed out loading {} commands", context.provider.label()))?
            .map_err(|error| {
                anyhow::anyhow!(
                    "{} commands unavailable · {error:#}",
                    context.provider.label()
                )
            })
    }

    pub async fn list_commands(&self, key: &str, refresh: bool) -> Result<Menu> {
        self.command_menu(&self.command_context(key).await?, refresh)
            .await
    }

    pub async fn invoke_command(&self, key: &str, invocation: Invocation) -> Result<String> {
        ensure!(valid_name(&invocation.name), "enter a command name");
        if invocation.provider == Provider::Pi {
            let text = invocation.text();
            // The supervised Pi process validates the name against its own live registry
            // immediately before invocation, including commands queued behind another turn.
            return self.lock().store.edit_thread(key, |state| {
                ensure!(
                    state
                        .provider_settings
                        .provider
                        .unwrap_or(self.config.provider)
                        == Provider::Pi,
                    "reopen /commands to use the thread’s new provider"
                );
                ensure!(
                    state.summary().pending_request.is_none(),
                    "answer the pending request before running a Pi command"
                );
                state.queue_user_input(text, Some(UserCommand::Pi))?;
                state.provider_settings.provider = Some(Provider::Pi);
                Ok(format!("Queued Pi command /{}", invocation.name))
            });
        }
        ensure!(
            invocation.provider == Provider::Codex,
            "this worker has no command menu"
        );
        let context = self.command_context(key).await?;
        ensure!(
            context.provider == invocation.provider,
            "reopen /commands to use the thread’s new provider"
        );
        if !matches!(invocation.name.as_str(), "effort" | "model" | "fast") {
            return self.invoke_codex_action(key, &context, &invocation).await;
        }
        let menu = self.command_menu(&context, false).await?;
        let command = menu
            .commands
            .iter()
            .find(|c| c.name == invocation.name)
            .with_context(|| {
                format!(
                    "Unknown {} command /{}",
                    menu.provider.label(),
                    invocation.name
                )
            })?;
        if let Some(choices) = &command.choices {
            ensure!(
                choices.contains(&invocation.arguments),
                "choose an available value for /{}",
                command.name
            );
        }
        self.lock().store.edit_thread(key, |state| {
            ensure!(
                CommandContext::new(state, self.config.provider) == context,
                "reopen /commands to use the updated thread settings"
            );
            match command.name.as_str() {
                "effort" => state.codex_effort = Some(invocation.arguments.clone()),
                "model" => {
                    if command.current.as_deref() != Some(&invocation.arguments) {
                        state.codex_effort = None;
                        if state.codex_service_tier.is_some() {
                            state.codex_service_tier = Some("default".into());
                        }
                    }
                    state.provider_settings.model = Some(invocation.arguments.clone());
                }
                "fast" => {
                    state.codex_service_tier = if invocation.arguments == "on" {
                        menu.fast_tier.clone()
                    } else {
                        Some("default".into())
                    }
                }
                _ => bail!("unknown Codex setting"),
            }
            state.provider_settings.provider = Some(Provider::Codex);
            Ok(format!(
                "Next Codex turn · {} {}",
                command.name, invocation.arguments
            ))
        })
    }
}
