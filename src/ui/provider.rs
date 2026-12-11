use super::{
    client::{Frame, edit_text},
    layout::{self, Theme},
};
use crate::model::{Provider, ProviderSettings};
use anyhow::Result;
use clap::ValueEnum;
use crossterm::event::{KeyCode as Key, KeyEvent};

pub(super) fn description(settings: &ProviderSettings, default: Option<Provider>) -> String {
    let provider = settings.provider.or(default);
    let name = provider.map_or("execution host default", Provider::label);
    if provider == Some(Provider::Command) {
        return name.into();
    }
    format!(
        "{name} · {}",
        settings.model.as_deref().unwrap_or("default model")
    )
}

pub(super) enum Action {
    Stay,
    Cancel,
    Save(ProviderSettings),
}

pub(super) struct Form {
    choices: Vec<Option<Provider>>,
    default: Option<Provider>,
    selected: usize,
    editing_model: bool,
    model: String,
}

impl Form {
    pub fn new(settings: &ProviderSettings, default: Option<Provider>) -> Self {
        let mut choices: Vec<_> = Provider::value_variants()
            .iter()
            .copied()
            .filter(|&p| p != Provider::Command)
            .map(Some)
            .collect();
        if default.is_none() || default == Some(Provider::Command) {
            choices.insert(0, default);
        }
        let selected = choices
            .iter()
            .position(|p| *p == settings.provider.or(default))
            .unwrap_or(0);
        Self {
            choices,
            default,
            selected,
            editing_model: false,
            model: settings.model.clone().unwrap_or_default(),
        }
    }

    fn has_model(&self) -> bool {
        self.choices[self.selected].is_some_and(|p| p != Provider::Command)
    }

    pub fn input(&mut self) -> Option<&mut String> {
        self.editing_model.then_some(&mut self.model)
    }

    pub fn key(&mut self, key: KeyEvent) -> Result<Action> {
        match key.code {
            Key::Esc => return Ok(Action::Cancel),
            Key::Enter => {
                let provider = self.choices[self.selected];
                let model = self.model.trim();
                let settings = ProviderSettings {
                    provider,
                    model: (!model.is_empty()).then(|| model.to_owned()),
                };
                return Ok(Action::Save(match provider {
                    Some(p) => settings.for_host(p)?,
                    None => settings,
                }));
            }
            Key::Tab | Key::BackTab if self.has_model() => self.editing_model = !self.editing_model,
            _ if self.editing_model => edit_text(&mut self.model, key),
            Key::Up | Key::Down | Key::Char('k' | 'j') => {
                let next = if matches!(key.code, Key::Up | Key::Char('k')) {
                    self.selected.saturating_sub(1)
                } else {
                    (self.selected + 1).min(self.choices.len() - 1)
                };
                if self.selected != next {
                    self.selected = next;
                    self.model.clear();
                }
            }
            _ => {}
        }
        Ok(Action::Stay)
    }

    pub fn frame(&self, w: usize, h: usize, theme: Theme) -> Frame {
        if self.editing_model {
            let provider = self.choices[self.selected].expect("model field belongs to an agent");
            let label = match provider {
                Provider::Pi => "Model ID or provider/model (blank uses Pi’s default)",
                Provider::ZCode => "Model ID for app-server (leave blank for standalone ZCode)",
                _ => "Model ID (blank uses the provider’s default)",
            };
            return layout::name_form(
                &format!("{} model", provider.label()),
                label,
                &self.model,
                "Enter save | Tab provider | Esc cancel",
                w,
                h,
                theme,
            );
        }
        let labels = self
            .choices
            .iter()
            .map(|&provider| match provider {
                Some(p) if provider == self.default => format!("{} (orb default)", p.label()),
                Some(p) => p.label().into(),
                None => "Execution host default".into(),
            })
            .collect::<Vec<_>>();
        let mut keys = vec!["↑/↓ select"];
        let mut details = Vec::new();
        if self.has_model() {
            keys.push("Tab edit model");
            details.push(format!(
                "Model · {}",
                if self.model.is_empty() {
                    "provider default"
                } else {
                    &self.model
                }
            ));
        }
        keys.extend(["Enter save", "Esc cancel"]);
        (
            layout::chooser(
                &["Choose provider".into()],
                &labels,
                self.selected,
                &details,
                &keys,
                (w, h),
                theme,
            ),
            None,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_agent_choices_are_visible_and_selectable_in_a_short_pane() {
        let mut form = Form::new(&ProviderSettings::default(), Some(Provider::Codex));
        for &provider in Provider::value_variants()
            .iter()
            .filter(|&&p| p != Provider::Command)
        {
            let (lines, _) = form.frame(48, 7, Theme::default());
            assert!(
                lines
                    .iter()
                    .any(|line| line.contains(&format!("› {}", provider.label())))
            );
            let Action::Save(settings) = form.key(Key::Enter.into()).unwrap() else {
                panic!("Enter did not save the selected provider");
            };
            assert_eq!(settings.provider, Some(provider));
            form.key(Key::Down.into()).unwrap();
        }
    }
}
