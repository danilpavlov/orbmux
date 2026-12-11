//! Session and execution-host panels.
use super::layout::{
    NUMBER_LABEL_WIDTH, Theme, age, clip, fields, highlight, muted, numbered_label, padded, paint,
    shortcuts, wrap,
};
use crate::model::{ThreadSummary, lifecycle::RequestKind};
use std::ops::Range;
use unicode_width::UnicodeWidthStr;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Panel<'a> {
    Session { host: &'a str, id: &'a str },
    Host(&'a str),
}

impl Panel<'_> {
    pub fn threads(self, summaries: &[ThreadSummary]) -> impl Iterator<Item = &ThreadSummary> {
        summaries.iter().filter(move |s| match self {
            Self::Session { host, id } => s.session_host == host && s.session_id == id,
            Self::Host(host) => s.execution_host == host,
        })
    }
}

/// Selection is an execution host and thread ID, independent of row order and display names.
pub fn panel_rows<'a>(
    rows: impl Iterator<Item = (&'a ThreadSummary, usize)>,
    panel: Panel<'_>,
    selected: Option<(&str, &str)>,
    width: usize,
    now: u64,
    theme: Theme,
    offline: impl Fn(&str) -> Option<String>,
) -> (Vec<String>, Option<Range<usize>>) {
    if width == 0 {
        return (Vec::new(), None);
    }
    let mut rows = rows.peekable();
    let heading = match panel {
        Panel::Session { host, id } => {
            let name = rows.peek().map_or(id, |(s, _)| &s.session_name);
            format!("{host} / {name}")
        }
        Panel::Host(host) => format!("Host {host}"),
    };
    let mut lines = vec![paint(&clip(&heading, width), theme.active_label.dimmed())];
    if let Panel::Host(host) = panel
        && let Some(contact) = offline(host)
    {
        lines.extend(wrap(&contact, width));
    }
    if rows.peek().is_none() {
        lines.push(muted(&clip("  No threads", width)));
        return (lines, None);
    }

    // Use the same tab stops in every panel, even when the names in one are short.
    let indent = if width >= 40 { 2 } else { 0 };
    let row_width = width - indent;
    let provider_col = if row_width >= 43 {
        (row_width / 8).clamp(5, 10)
    } else {
        0
    };
    let status_width = "* Waiting for you".width();
    let gap = if row_width < 50 { " " } else { "  " };
    let space = row_width.saturating_sub(status_width + gap.len());
    let name_col = if provider_col > 0 {
        (NUMBER_LABEL_WIDTH + (row_width / 3).clamp(20, 29)).min(space - provider_col - gap.len())
    } else {
        space
    };
    let mut highlight_range = None;
    for (s, number) in rows {
        let status = s.status.label();
        let provider = s.provider.as_deref().unwrap_or("—");
        let mut parts = Vec::new();
        let name = numbered_label(number, &s.thread_name);
        let mut primary = if name_col >= NUMBER_LABEL_WIDTH + 5 {
            let name = padded(&name, name_col);
            if provider_col > 0 {
                let provider = padded(provider, provider_col);
                format!("{name}{gap}{provider}{gap}{status}")
            } else {
                parts.push(provider.to_owned());
                format!("{name}{gap}{status}")
            }
        } else {
            parts.extend([status.into(), provider.to_owned()]);
            clip(&name, row_width)
        };
        match panel {
            Panel::Session { host, .. } if host != s.execution_host => {
                parts.push(s.execution_host.clone());
            }
            Panel::Host(_) => parts.push(format!("{} / {}", s.session_host, s.session_name)),
            _ => {}
        }
        if let Panel::Session { .. } = panel
            && let Some(contact) = offline(&s.execution_host)
        {
            parts.push(contact);
        }
        if let Some(request) = &s.pending_request {
            let kind = match request.kind {
                RequestKind::Question => "Question",
                RequestKind::Approval => "Approval",
            };
            parts.push(clip(&format!("{kind} · {}", request.text), row_width));
        }
        if let Some(activity) = &s.activity
            && !s
                .pending_request
                .as_ref()
                .is_some_and(|r| &r.text == activity)
        {
            // Keep a repair's stop reason, failed check and output visible on narrow panes.
            parts.extend(activity.lines().take(3).map(|line| clip(line, row_width)));
        }
        if let Some(at) = s.activity_at {
            parts.push(age(at, now));
        }
        let details = fields(parts, row_width);
        let mut rows = Vec::new();
        if let [detail] = details.as_slice()
            && primary.width() + 3 + detail.width() <= row_width
        {
            primary.push_str("   ");
            primary.push_str(detail);
            rows.push(primary);
        } else {
            rows.push(primary);
            rows.extend(details);
        }
        let selected_row = selected == Some((&s.execution_host, &s.thread_id));
        let start = lines.len();
        for (index, row) in rows.into_iter().enumerate() {
            let line = format!("{}{row}", " ".repeat(indent));
            lines.push(if selected_row {
                highlight(&line, width)
            } else if index > 0 {
                muted(&line)
            } else {
                line
            });
        }
        if selected_row {
            highlight_range = Some(start..lines.len());
        }
    }
    (lines, highlight_range)
}

/// Plain-text snapshot for the fixture harness.
#[allow(
    dead_code,
    reason = "The live dashboard also needs the selected row range."
)]
pub fn render(
    threads: &[ThreadSummary],
    panel: Panel<'_>,
    selected: Option<(&str, &str)>,
    width: usize,
    now: u64,
    theme: Theme,
) -> String {
    let (mut lines, _) = panel_rows(
        panel.threads(threads).zip(0..),
        panel,
        selected,
        width,
        now,
        theme,
        |_| None,
    );
    if width != 0 && panel.threads(threads).next().is_some() {
        lines.extend(shortcuts(["Enter open".into(), "s sessions".into()], width));
    }
    lines.join("\n")
}
