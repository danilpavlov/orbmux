use super::layout::{
    NUMBER_LABEL_WIDTH, Theme, choice, clip, fields, highlight, muted, numbered_label, padded,
    paint, shortcuts, wrap,
};
use crate::{
    api::{self, Api},
    catalog::Session,
    model::ThreadSummary,
    sessions::delete::{Decision, Progress},
};
use anyhow::Result;
use crossterm::event::KeyCode;
use std::collections::{BTreeMap, BTreeSet};
use unicode_width::UnicodeWidthStr;

#[derive(Default)]
pub(super) struct Sessions {
    pub records: BTreeMap<String, Session>,
    pub selected: String,
    pub visible: Option<BTreeSet<String>>,
    pub archived: bool,
    pub feedback: Option<String>,
}

fn columns(name: &str, host: &str, count: &str, width: usize) -> String {
    if width < 30 {
        return clip(&format!("{name}  {host}  {count}"), width);
    }
    let name = padded(name, NUMBER_LABEL_WIDTH + (width / 4).min(22));
    let host = padded(host, (width / 6).min(16));
    clip(&format!("  {name}  {host}  {count:>7}"), width)
}

fn session_rows(
    number: usize,
    session: &Session,
    threads: &[&ThreadSummary],
    width: usize,
    offline: &impl Fn(&str) -> Option<String>,
) -> Vec<String> {
    let row = columns(
        &numbered_label(number, &session.session_name),
        &session.session_host,
        &threads.len().to_string(),
        width,
    );
    let mut parts = Vec::new();
    if let Some(pending) = &session.deletion_pending {
        parts.push("Deletion pending · d review".into());
        parts.extend(pending.iter().map(|host| format!("{host} threads pending")));
    }
    let mut hosts = BTreeSet::from([&session.session_host]);
    let mut counts = BTreeMap::new();
    for thread in threads {
        hosts.insert(&thread.execution_host);
        let label = if thread.archived {
            "archived"
        } else {
            thread.status.label()
        };
        *counts.entry(label).or_insert(0usize) += 1;
    }
    parts.extend(
        counts
            .into_iter()
            .map(|(label, count)| format!("{count} {label}")),
    );
    for host in hosts {
        if let Some(contact) = offline(host) {
            parts.push(format!("{host} {contact}"));
        }
    }
    let details = fields(parts, width);
    if let [detail] = details.as_slice()
        && row.width() + 3 + detail.width() <= width
    {
        return vec![format!("{row}   {detail}")];
    }
    let mut rows = vec![row];
    rows.extend(details);
    rows
}

impl Sessions {
    fn choices(&self) -> impl DoubleEndedIterator<Item = (&String, &Session)> {
        self.records
            .iter()
            .filter(|(key, s)| s.archived == self.archived && self.includes(key))
    }

    pub fn includes(&self, key: &str) -> bool {
        self.visible.as_ref().is_none_or(|keys| keys.contains(key))
    }

    pub fn key_at(&self, index: usize) -> Option<String> {
        self.choices().nth(index).map(|(key, _)| key.clone())
    }

    pub fn current(&self) -> Option<&Session> {
        self.records
            .get(&self.selected)
            .filter(|s| s.archived == self.archived && self.includes(&self.selected))
    }

    pub fn reconcile(&mut self) {
        if self.current().is_none() {
            let first = self.choices().next().map(|(key, _)| key.clone());
            self.selected = first.unwrap_or_default();
        }
    }

    pub fn move_selection(&mut self, up: bool) {
        let next = if up {
            self.choices().rfind(|(key, _)| *key < &self.selected)
        } else {
            self.choices().find(|(key, _)| *key > &self.selected)
        }
        .map(|(key, _)| key.clone());
        if let Some(key) = next {
            self.selected = key;
        }
    }

    pub fn frame(
        &self,
        host: &str,
        threads: &[ThreadSummary],
        base_index: usize,
        size: (usize, usize),
        theme: Theme,
        offline: impl Fn(&str) -> Option<String>,
    ) -> Vec<String> {
        let (w, h) = size;
        let group = if self.archived { "Archived" } else { "Active" };
        let mut lines = vec![
            paint(
                &clip(&format!("{group} sessions"), w),
                theme.active_label.bold(),
            ),
            muted(&clip(&format!("{host} and children"), w)),
            String::new(),
        ];
        let mut actions = Vec::new();
        if self.current().is_some() {
            actions.extend([
                if self.archived {
                    "r restore"
                } else {
                    "a archive"
                },
                "d delete",
                "digit / Enter threads",
            ]);
            lines.push(muted(&columns("    SESSION", "HOST", "THREADS", w)));
        }
        actions.extend([
            if self.archived {
                "Tab active"
            } else {
                "Tab archived"
            },
            "n new session",
            "Esc dashboard",
        ]);
        let mut footer = shortcuts(actions.into_iter().map(str::to_owned), w);
        footer.truncate(h.saturating_sub(2));
        let mut feedback = self
            .feedback
            .as_deref()
            .map_or_else(Vec::new, |s| wrap(s, w));
        if !feedback.is_empty() && h >= lines.len() + footer.len() + feedback.len() + 2 {
            feedback.insert(0, String::new());
        }
        feedback.truncate(h.saturating_sub(footer.len() + 2));
        lines.truncate(h.saturating_sub(footer.len() + feedback.len() + 1));
        let room = h.saturating_sub(footer.len() + feedback.len() + lines.len());
        let mut members = BTreeMap::new();
        for thread in threads {
            members
                .entry((&thread.session_host, &thread.session_id))
                .or_insert_with(Vec::new)
                .push(thread);
        }
        let mut body = Vec::new();
        let mut skip = 0;
        for ((key, session), number) in self.choices().zip(base_index..) {
            let threads = members
                .get(&(&session.session_host, &session.session_id))
                .map_or(&[][..], Vec::as_slice);
            let rows = session_rows(number, session, threads, w, &offline);
            if key == &self.selected {
                skip = (body.len() + rows.len())
                    .saturating_sub(room)
                    .min(body.len());
                body.extend(rows.iter().map(|row| highlight(row, w)));
            } else {
                body.extend(rows);
            }
        }
        lines.extend(body.into_iter().skip(skip).take(room));
        if self.current().is_none() && room > 0 {
            lines.push(clip(
                if self.archived {
                    "No archived sessions"
                } else {
                    "No active sessions"
                },
                w,
            ));
        }
        lines.extend(feedback.iter().map(|line| muted(line)));
        lines.resize(h.saturating_sub(footer.len()), String::new());
        lines.extend(footer);
        lines.truncate(h);
        lines
    }
}

pub(super) struct Deletion {
    plan: Progress,
    confirm_selected: bool,
    scroll: usize,
}

impl Deletion {
    pub fn completion_notice(&self) -> Option<String> {
        let p = &self.plan;
        if !p.complete {
            return None;
        }
        let (host, _) = p.session.split_once('/')?;
        let count = p.members.values().map(Vec::len).sum::<usize>();
        let details = match count {
            0 => String::new(),
            1 => " Removed 1 thread and its history.".into(),
            _ => format!(" Removed {count} threads and their history."),
        };
        Some(format!("Deleted {host} / {}.{details}", p.name))
    }

    pub async fn preview(api: &Api<'_>, session: String) -> Result<Self> {
        Ok(Self {
            plan: api::json(api.delete_session(session, Decision::Preview)).await?,
            confirm_selected: false,
            scroll: 0,
        })
    }

    pub fn frame(&mut self, w: usize, h: usize) -> Vec<String> {
        let p = &self.plan;
        let count: usize = p.members.values().map(Vec::len).sum();
        let host = p
            .session
            .split_once('/')
            .map_or(p.session.as_str(), |(host, _)| host);
        let mut lines: Vec<_> = wrap(&format!("Delete session {} on {host}?", p.name), w)
            .iter()
            .map(|s| paint(s, clap::builder::styling::Style::new().bold()))
            .collect();
        lines.push(muted(&clip(&p.session, w)));
        lines.push(String::new());
        lines.extend(wrap(
            &format!(
                "Permanently delete {count} thread{} and their history.",
                if count == 1 { "" } else { "s" }
            ),
            w,
        ));
        lines.extend(wrap("Stop all agents managed by this session.", w));
        lines.extend(wrap(&p.impact, w));
        lines.push(String::new());
        for (host, ids) in &p.members {
            let state = if p.acknowledged.contains(host) {
                "complete"
            } else {
                "pending"
            };
            let work = match ids.len() {
                0 => "empty membership check".to_owned(),
                1 => "1 thread".to_owned(),
                count => format!("{count} threads"),
            };
            lines.extend(wrap(&format!("{host} · {work} · {state}"), w));
        }
        if let Some(error) = &p.error {
            lines.extend(wrap(error, w));
        }
        let mut choices = Vec::new();
        let hint = if p.confirmation.is_none() {
            "r review retry | Esc return"
        } else {
            lines.push(String::new());
            for (label, selected) in [
                ("Cancel", !self.confirm_selected),
                ("Delete session and threads", self.confirm_selected),
            ] {
                if h >= 2 || selected {
                    choices.push(choice(
                        label,
                        selected,
                        w,
                        clap::builder::styling::Style::new(),
                    ));
                }
            }
            if self.confirm_selected {
                "↑/↓ select | Enter delete session | Esc cancel"
            } else {
                "↑/↓ select | Enter or Esc cancel"
            }
        };
        let mut footer = wrap(hint, w);
        if lines.len() + choices.len() + footer.len() > h {
            footer.extend(wrap("PgUp/PgDn details", w));
        }
        footer.truncate(h.saturating_sub(choices.len() + 1));
        let room = h.saturating_sub(choices.len() + footer.len());
        self.scroll = self.scroll.min(lines.len().saturating_sub(room));
        let mut lines: Vec<_> = lines.into_iter().skip(self.scroll).take(room).collect();
        lines.extend(choices);
        lines.resize(h - footer.len(), String::new());
        lines.extend(footer.iter().map(|s| muted(s)));
        lines
    }

    pub async fn key(&mut self, api: &Api<'_>, key: KeyCode, height: usize) -> Result<bool> {
        match key {
            KeyCode::PageUp => self.scroll = self.scroll.saturating_sub((height / 2).max(1)),
            KeyCode::PageDown => self.scroll = self.scroll.saturating_add((height / 2).max(1)),
            _ => {}
        }
        let session = self.plan.session.clone();
        let Some(confirmation) = self.plan.confirmation else {
            if key == KeyCode::Char('r') {
                *self = Self::preview(api, session).await?;
            }
            return Ok(self.plan.complete || matches!(key, KeyCode::Esc | KeyCode::Char('q')));
        };
        match key {
            KeyCode::Right | KeyCode::Down => self.confirm_selected = true,
            KeyCode::Left | KeyCode::Up => self.confirm_selected = false,
            KeyCode::Tab => self.confirm_selected = !self.confirm_selected,
            KeyCode::Enter | KeyCode::Esc | KeyCode::Char('q') => {
                let confirm = key == KeyCode::Enter && self.confirm_selected;
                let decision = if confirm {
                    Decision::Confirm { confirmation }
                } else {
                    Decision::Cancel { confirmation }
                };
                self.confirm_selected = false;
                self.plan.confirmation = None;
                match api::json(api.delete_session(session, decision)).await {
                    Ok(progress) => self.plan = progress,
                    Err(err) => {
                        self.plan.error = Some(format!("{err:#}"));
                        return Ok(!confirm);
                    }
                }
                return Ok(!confirm || self.plan.complete);
            }
            _ => {}
        }
        Ok(false)
    }
}
