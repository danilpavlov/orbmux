use super::layout::{clip, fields, wrap};
use crate::{
    a2a::pairs::Change,
    api::{self, Api},
    model::ThreadSummary,
};
use anyhow::{Context, Result};

pub(super) struct Picker {
    pub source: String,
    selected: String,
    choices: Vec<(String, String)>,
    members: Vec<String>,
}

impl Picker {
    pub async fn open(api: &Api<'_>, source: String) -> Result<Self> {
        let mut picker = Self {
            source,
            selected: String::new(),
            choices: vec![],
            members: vec![],
        };
        picker.refresh(api).await?;
        Ok(picker)
    }

    pub async fn refresh(&mut self, api: &Api<'_>) -> Result<()> {
        let rows: Vec<ThreadSummary> = api::json(api.get("/threads")).await?;
        self.members =
            api::json(api.get("/pairs/members").query(&[("thread", &self.source)])).await?;
        self.choices = rows
            .into_iter()
            .map(|r| {
                (
                    format!("{}/{}", r.execution_host, r.thread_id),
                    r.thread_name,
                )
            })
            .filter(|(key, _)| *key != self.source)
            .collect();
        self.choices.sort();
        if self.index().is_none() {
            self.selected = self
                .choices
                .first()
                .map(|c| c.0.clone())
                .unwrap_or_default();
        }
        Ok(())
    }

    fn index(&self) -> Option<usize> {
        self.choices
            .iter()
            .position(|(key, _)| key == &self.selected)
    }

    pub fn move_selection(&mut self, up: bool) {
        if let Some(i) = self.index() {
            let next = if up {
                i.saturating_sub(1)
            } else {
                (i + 1).min(self.choices.len() - 1)
            };
            self.selected.clone_from(&self.choices[next].0);
        }
    }

    pub async fn change(&self, api: &Api<'_>, paired: bool) -> Result<()> {
        self.index().context("Select another thread to pair")?;
        api::body(api.post("/pairs").json(&Change {
            first: self.source.clone(),
            second: self.selected.clone(),
            paired,
        }))
        .await?;
        Ok(())
    }

    pub fn frame(&self, w: usize, h: usize) -> Vec<String> {
        let mut lines = wrap(&format!("Pairs for {}", self.source), w);
        let paired = self.members.contains(&self.selected);
        let action = if paired { "u unpair" } else { "Enter pair" };
        let footer = fields(["↑/↓ select", action, "Esc cancel"].map(str::to_owned), w);
        let room = h.saturating_sub(lines.len() + footer.len());
        let selected = self.index().unwrap_or(0);
        if self.choices.is_empty() {
            lines.push(clip("No other threads in this dashboard", w));
        } else {
            for (key, name) in self
                .choices
                .iter()
                .skip((selected + 1).saturating_sub(room))
                .take(room)
            {
                let mark = if key == &self.selected { "›" } else { " " };
                let paired = if self.members.contains(key) {
                    " · paired"
                } else {
                    ""
                };
                lines.push(clip(&format!("{mark} {key} · {name}{paired}"), w));
            }
        }
        lines.resize(h.saturating_sub(footer.len()), String::new());
        lines.extend(footer);
        lines.truncate(h);
        lines
    }
}
