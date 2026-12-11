use super::layout::{self, Theme};
use crate::{
    api,
    provider::commands::{Command, Invocation, Menu, valid_name},
};
use anyhow::{Context, Result, bail};
use crossterm::event::KeyCode;
use reqwest::RequestBuilder;
use std::time::{Duration, Instant};
use tokio::task::JoinHandle;

pub(super) fn command_text(text: &str) -> bool {
    let Some(tail) = text.strip_prefix('/') else {
        return false;
    };
    tail.is_empty()
        || tail.split_whitespace().next().is_some_and(valid_name)
            && !tail.starts_with(char::is_whitespace)
}

enum Lookup {
    Idle,
    Loading(JoinHandle<Result<Menu>>),
    Failed(String),
}

pub(super) struct Picker {
    menu: Option<Menu>,
    lookup: Lookup,
    selected: usize,
    requested_at: Instant,
}

pub(super) enum Choice {
    Edit(String),
    Run(Invocation),
}

pub(super) struct Output {
    title: String,
    text: String,
    width: Option<usize>,
    lines: Vec<String>,
    offset: usize,
    page: usize,
}

impl Output {
    pub fn new(command: &str, text: String) -> Self {
        Self {
            title: format!("/{command}"),
            text,
            width: None,
            lines: vec![],
            offset: 0,
            page: 1,
        }
    }

    pub fn frame(&mut self, w: usize, h: usize, theme: Theme) -> super::client::Frame {
        if self.width != Some(w) {
            self.lines = layout::wrap_lines(&self.text, w, false);
            self.width = Some(w);
        }
        self.page = h.saturating_sub(2);
        self.offset = self.offset.min(self.lines.len().saturating_sub(self.page));
        let mut rows = vec![layout::paint(
            &layout::clip(&self.title, w),
            theme.active_label.bold(),
        )];
        rows.extend(self.lines.iter().skip(self.offset).take(self.page).cloned());
        rows.resize(h.saturating_sub(1), String::new());
        if h > 0 {
            rows.push(layout::muted(&layout::clip(
                "↑/↓ scroll   PgUp/PgDn page   Esc close",
                w,
            )));
        }
        (rows, None)
    }

    pub fn key(&mut self, key: KeyCode) -> bool {
        match key {
            KeyCode::Esc | KeyCode::Char('q') => return true,
            KeyCode::Up | KeyCode::Char('k') => self.offset = self.offset.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => self.offset = self.offset.saturating_add(1),
            KeyCode::PageUp => self.offset = self.offset.saturating_sub(self.page),
            KeyCode::PageDown => self.offset = self.offset.saturating_add(self.page),
            KeyCode::Home => self.offset = 0,
            KeyCode::End => self.offset = self.lines.len().saturating_sub(self.page),
            _ => {}
        }
        false
    }
}

impl Drop for Picker {
    fn drop(&mut self) {
        if let Lookup::Loading(job) = &self.lookup {
            job.abort();
        }
    }
}

impl Picker {
    pub fn new(menu: Option<Menu>, requested_at: Instant) -> Self {
        Self {
            menu,
            lookup: Lookup::Idle,
            selected: 0,
            requested_at,
        }
    }

    pub fn refresh(&mut self, request: RequestBuilder) {
        if let Lookup::Loading(job) = &self.lookup {
            job.abort();
        }
        if self
            .menu
            .as_ref()
            .is_some_and(|m| m.provider != crate::model::Provider::Codex)
        {
            self.menu = None;
        }
        self.requested_at = Instant::now();
        self.lookup = Lookup::Loading(tokio::spawn(api::json(request)));
    }

    pub fn reusable(&self) -> bool {
        match &self.lookup {
            Lookup::Loading(_) => true,
            Lookup::Idle => self.menu.as_ref().is_some_and(|menu| {
                self.requested_at.elapsed() < Duration::from_millis(menu.cache_for_ms)
            }),
            Lookup::Failed(_) => false,
        }
    }

    pub fn loading(&self) -> bool {
        matches!(self.lookup, Lookup::Loading(_))
    }

    pub async fn update(&mut self, text: &str, wait: bool) {
        if let Lookup::Loading(job) = &mut self.lookup
            && (wait || job.is_finished())
        {
            self.lookup = match job.await {
                Ok(Ok(menu)) => {
                    // A refresh may add /fast above the highlighted command or change
                    // the model choices. Keep the selection on the same visible item.
                    let selected = self
                        .entries(text)
                        .get(self.selected)
                        .map(|(cmd, arg)| (cmd.name.clone(), arg.map(str::to_owned)));
                    self.menu = Some(menu);
                    let entries = self.entries(text);
                    self.selected = selected
                        .and_then(|(name, value)| {
                            entries
                                .iter()
                                .position(|(cmd, arg)| cmd.name == name && *arg == value.as_deref())
                        })
                        .or_else(|| {
                            entries.iter().position(|(cmd, arg)| {
                                arg.is_some() && *arg == cmd.current.as_deref()
                            })
                        })
                        .unwrap_or(0);
                    Lookup::Idle
                }
                Ok(Err(err)) => Lookup::Failed(format!("{err:#}")),
                Err(err) => Lookup::Failed(err.to_string()),
            };
        }
    }

    fn entries<'a>(&'a self, text: &'a str) -> Vec<(&'a Command, Option<&'a str>)> {
        let Some(menu) = &self.menu else {
            return vec![];
        };
        let tail = text.trim_start_matches('/');
        if let Some((name, args)) = tail.split_once(char::is_whitespace) {
            let Some(cmd) = menu.commands.iter().find(|c| c.name == name) else {
                return vec![];
            };
            if let Some(options) = &cmd.choices {
                return options
                    .iter()
                    .filter(|v| v.starts_with(args.trim()))
                    .map(|v| (cmd, Some(v.as_str())))
                    .collect();
            }
            return vec![(cmd, Some(args))];
        }
        menu.commands
            .iter()
            .filter(|c| c.name.starts_with(tail) || tail == "commands")
            .map(|cmd| (cmd, None))
            .collect()
    }

    pub fn move_by(&mut self, text: &str, delta: isize) {
        self.selected = self
            .selected
            .saturating_add_signed(delta)
            .min(self.entries(text).len().saturating_sub(1));
    }

    pub fn reset(&mut self) {
        self.selected = 0;
    }

    pub fn rows(&self, text: &str, width: usize, room: usize, theme: Theme) -> Vec<String> {
        if room == 0 {
            return vec![];
        }
        let entries = self.entries(text);
        if entries.is_empty() {
            let hint = match (&self.lookup, &self.menu) {
                (Lookup::Loading(_), Some(menu))
                    if menu.provider == crate::model::Provider::Codex =>
                {
                    match text.split_whitespace().next() {
                        Some("/effort") => "Loading effort levels…",
                        Some("/model") => "Loading Codex models…",
                        _ => "Loading agent commands…",
                    }
                }
                (Lookup::Loading(_), _) => "Loading agent commands…",
                (Lookup::Failed(err), _) => err,
                (_, Some(menu)) if menu.commands.is_empty() => "This provider has no chat commands",
                (_, Some(menu))
                    if menu.provider == crate::model::Provider::Codex
                        && !text.contains(char::is_whitespace) =>
                {
                    "No matching command · /native shows how to open the full Codex menu"
                }
                _ => "No matching commands or values",
            };
            return vec![layout::muted(&layout::clip(hint, width))];
        }
        let error = match &self.lookup {
            Lookup::Failed(err) if room > 1 => Some(err),
            _ => None,
        };
        let room = room - usize::from(error.is_some());
        let selected = self.selected.min(entries.len() - 1);
        let total = entries.len();
        let show_range = total > room && room > 1;
        let room = room - usize::from(show_range);
        let offset = (selected + 1).saturating_sub(room);
        let mut rows: Vec<_> = entries
            .into_iter()
            .enumerate()
            .skip(offset)
            .take(room)
            .map(|(i, (cmd, arg))| {
                let mut label = format!("/{}", cmd.name);
                if let Some(value) = arg {
                    label.push_str(&format!(" {value}"));
                    if cmd.current.as_deref() == Some(value) {
                        label.push_str(" · current");
                    }
                } else {
                    label.push_str(&format!("  {}", cmd.description));
                    if let Some(value) = &cmd.current {
                        label.push_str(&format!(" · {value}"));
                    }
                }
                layout::choice(&label, i == selected, width, theme.surface)
            })
            .collect();
        if show_range {
            let range = format!(
                "{}–{} of {total} · ↑/↓ to browse",
                offset + 1,
                (offset + room).min(total)
            );
            rows.push(layout::muted(&layout::clip(&range, width)));
        }
        if let Some(err) = error {
            rows.push(layout::muted(&layout::clip(err, width)));
        }
        rows
    }

    pub async fn choose(&mut self, text: &str, complete: bool) -> Result<Choice> {
        if text.trim_end() == "/commands" {
            self.reset();
            return Ok(Choice::Edit("/".into()));
        }
        if self.entries(text).is_empty() {
            self.update(text, true).await;
        }
        let entries = self.entries(text);
        if entries.is_empty()
            && let Lookup::Failed(err) = &self.lookup
        {
            bail!("{err}");
        }
        let menu = self.menu.as_ref().context("Loading agent commands")?;
        let (cmd, arg) = entries
            .get(self.selected.min(entries.len().saturating_sub(1)))
            .copied()
            .context(if menu.provider == crate::model::Provider::Codex && !text.contains(char::is_whitespace) {
                "No matching command. Type /commands to browse, or /native for the full Codex menu."
            } else {
                "No matching command or value. Type /commands to see the menu."
            })?;
        if (arg.is_none()
            && (cmd.choices.is_some()
                || (menu.provider == crate::model::Provider::Codex && cmd.name == "rename")))
            || complete
        {
            let next = format!("/{} {}", cmd.name, arg.unwrap_or_default());
            self.selected = if arg.is_none() {
                cmd.choices
                    .as_ref()
                    .and_then(|values| values.iter().position(|v| Some(v) == cmd.current.as_ref()))
                    .unwrap_or(0)
            } else {
                0
            };
            return Ok(Choice::Edit(next));
        }
        Ok(Choice::Run(Invocation {
            provider: menu.provider,
            name: cmd.name.clone(),
            arguments: arg.unwrap_or_default().into(),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn enter_uses_the_model_the_reader_last_showed() {
        let menu = |choices: &[&str]| {
            serde_json::from_value(json!({
                "provider": "codex",
                "commands": [{"name": "model", "choices": choices}]
            }))
            .unwrap()
        };
        let mut picker = Picker::new(Some(menu(&["one", "two"])), Instant::now());
        picker.move_by("/model ", 1);
        let refresh = tokio::spawn(async move { Ok(menu(&["one"])) });
        while !refresh.is_finished() {
            tokio::task::yield_now().await;
        }
        picker.lookup = Lookup::Loading(refresh);
        let Choice::Run(invocation) = picker.choose("/model ", false).await.unwrap() else {
            panic!("expected the selected model");
        };
        assert_eq!(invocation.arguments, "two");
    }
}
