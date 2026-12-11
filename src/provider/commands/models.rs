use super::{Command, CommandContext, Connection, Menu, Provider, codex};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::json;
use std::{collections::HashSet, path::Path};
use tokio::sync::OnceCell;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Model {
    model: String,
    id: String,
    is_default: bool,
    #[serde(default)]
    hidden: bool,
    supported_reasoning_efforts: Vec<Effort>,
    default_reasoning_effort: Option<String>,
    #[serde(default)]
    service_tiers: Vec<Tier>,
    #[serde(default)]
    additional_speed_tiers: Vec<String>,
    default_service_tier: Option<String>,
}

#[derive(Deserialize)]
struct Tier {
    id: String,
    name: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Effort {
    reasoning_effort: String,
}

/// Shared by threads in the same working directory. Operator choices live on each thread.
#[derive(Default)]
pub(super) struct Models {
    models: Vec<Model>,
    defaults: OnceCell<Defaults>,
}

#[derive(Default)]
struct Defaults {
    model: Option<String>,
    new_thread_effort: Option<String>,
    effort: Option<String>,
    tier: Option<String>,
}

impl Defaults {
    async fn read(peer: &mut Connection, cwd: &Path) -> Result<Self> {
        let result = peer.call("config/read", json!({"cwd":cwd})).await?;
        let config = &result["config"];
        let new_thread = &config["models"]["new_thread"];
        Ok(Self {
            model: new_thread["model"]
                .as_str()
                .or_else(|| config["model"].as_str())
                .map(str::to_owned),
            new_thread_effort: new_thread["model_reasoning_effort"]
                .as_str()
                .map(str::to_owned),
            effort: config["model_reasoning_effort"].as_str().map(str::to_owned),
            tier: config["service_tier"].as_str().map(str::to_owned),
        })
    }
}

impl CommandContext {
    pub(super) fn needs_codex_defaults(&self) -> bool {
        self.model.is_none() || self.effort.is_none() || self.service_tier.is_none()
    }

    pub(crate) fn codex_builtins(&self) -> Option<Menu> {
        (self.provider == Provider::Codex).then(|| Models::default().menu(self))
    }
}

impl Models {
    pub async fn load(argv: &[String], cwd: &Path, needs_defaults: bool) -> Result<Self> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Page {
            data: Vec<Model>,
            next_cursor: Option<String>,
        }

        let mut peer = Connection::spawn(argv, cwd)?;
        peer.initialize().await?;
        let mut models = Vec::new();
        let mut cursor = None;
        let mut seen = HashSet::new();
        loop {
            let result = peer
                .call("model/list", json!({"cursor":cursor, "includeHidden":true}))
                .await?;
            let page: Page = serde_json::from_value(result).context("invalid Codex model list")?;
            models.extend(page.data);
            let Some(next) = page.next_cursor else { break };
            ensure!(
                seen.insert(next.clone()),
                "Codex returned a repeated model-list cursor"
            );
            cursor = Some(next);
        }
        let defaults = if needs_defaults {
            Some(Defaults::read(&mut peer, cwd).await?)
        } else {
            None
        };
        Ok(Self {
            models,
            defaults: OnceCell::new_with(defaults),
        })
    }

    pub async fn load_defaults(&self, context: &CommandContext, argv: &[String]) -> Result<()> {
        if context.needs_codex_defaults() {
            self.defaults
                .get_or_try_init(|| async {
                    let mut peer = Connection::spawn(argv, &context.directory)?;
                    peer.initialize().await?;
                    Defaults::read(&mut peer, &context.directory).await
                })
                .await?;
        }
        Ok(())
    }

    pub fn has_defaults_for(&self, context: &CommandContext) -> bool {
        !context.needs_codex_defaults() || self.defaults.get().is_some()
    }

    pub fn menu(&self, context: &CommandContext) -> Menu {
        let empty = Defaults::default();
        let defaults = self.defaults.get().unwrap_or(&empty);
        let settings_known = self.has_defaults_for(context);
        let model = context.model.as_ref().or(defaults.model.as_ref());
        let current = match model {
            Some(id) => self.models.iter().find(|m| m.model == *id || m.id == *id),
            None if settings_known => self.models.iter().find(|m| m.is_default),
            None => None,
        };
        let model = current.map(|m| &m.model).or(model).cloned();
        let efforts: Vec<_> = current
            .iter()
            .flat_map(|m| &m.supported_reasoning_efforts)
            .map(|e| e.reasoning_effort.clone())
            .collect();
        let default_effort = if context.model.is_none() {
            defaults
                .new_thread_effort
                .as_ref()
                .or(defaults.effort.as_ref())
        } else {
            defaults.effort.as_ref()
        };
        let effort = context
            .effort
            .as_ref()
            .or(default_effort)
            .filter(|value| efforts.contains(value))
            .or_else(|| {
                current
                    .filter(|_| settings_known)
                    .and_then(|m| m.default_reasoning_effort.as_ref())
            })
            .cloned();
        let fast_tier = current
            .and_then(|m| {
                m.service_tiers
                    .iter()
                    .find(|t| {
                        t.name.eq_ignore_ascii_case("fast") || t.id == "priority" || t.id == "fast"
                    })
                    .map(|t| &t.id)
                    .or_else(|| {
                        m.additional_speed_tiers
                            .iter()
                            .find(|t| t.as_str() == "fast")
                    })
            })
            .cloned();
        let service_tier = context
            .service_tier
            .as_deref()
            .or(defaults.tier.as_deref())
            .or_else(|| current.and_then(|m| m.default_service_tier.as_deref()));
        let choices = self
            .models
            .iter()
            .filter(|m| !m.hidden || model.as_ref() == Some(&m.model))
            .map(|m| m.model.clone())
            .collect();
        let mut commands = vec![
            Command {
                name: "effort".into(),
                description: "Set reasoning effort for this thread".into(),
                choices: Some(efforts),
                current: effort,
            },
            Command {
                name: "model".into(),
                description: "Choose this thread’s Codex model".into(),
                choices: Some(choices),
                current: model,
            },
        ];
        if let Some(tier) = &fast_tier {
            let enabled = service_tier == Some(tier.as_str()) || service_tier == Some("fast");
            commands.push(Command {
                name: "fast".into(),
                description: "Use the model’s Fast service tier".into(),
                choices: Some(vec!["on".into(), "off".into()]),
                current: (settings_known || context.service_tier.is_some())
                    .then(|| if enabled { "on" } else { "off" }.into()),
            });
        }
        commands.extend(codex::COMMANDS.iter().map(|&(name, description)| Command {
            name: name.into(),
            description: description.into(),
            choices: None,
            current: (name == "plan").then(|| {
                if context.plan_mode == Some(true) {
                    "on"
                } else {
                    "off"
                }
                .into()
            }),
        }));
        Menu {
            provider: Provider::Codex,
            commands,
            cache_for_ms: 0,
            fast_tier,
        }
    }
}
