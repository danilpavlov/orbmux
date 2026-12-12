//! A viewing client's thread reader and inline composer.
use super::layout::{
    Theme, clip, edges, fields, gutter, inline, inset, muted, padded, paint, prompt_band, wrap,
};
use crate::model::{
    Readings, ThreadSummary,
    lifecycle::{PendingRequest, RequestKind, Status},
    review::Finding,
};
use std::collections::HashSet;
use unicode_width::UnicodeWidthStr;
use uuid::Uuid;

/// Entries are in display order. A streaming provider can extend the last agent entry.
pub enum Entry {
    User(String),
    Draft(String),
    Labeled(String, String),
    Notice(String),
    Agent(String),
    Tool {
        summary: String,
        output: String,
    },
    Request(PendingRequest),
    Result {
        id: Uuid,
        text: String,
        findings: Vec<Finding>,
    },
    Failed(String),
    Interrupted(String),
}

pub enum Anchor {
    Latest,
    Offscreen,
    Request(PendingRequest),
    Review(Uuid),
}

pub struct ThreadFrame {
    pub lines: Vec<String>,
    /// Zero-based terminal row and column, when composing.
    pub cursor: Option<(usize, usize)>,
    /// The action shown in this viewport, including its original request or result ID.
    pub anchor: Anchor,
    top: usize,
    max_top: usize,
    pub page_rows: usize,
    blocks: Vec<Block>,
}

impl ThreadFrame {
    /// Prefer the activity group at the top of the reader, then the next group.
    pub fn nearest_tools(&self, entries: &[Entry]) -> Option<usize> {
        let first = self
            .blocks
            .partition_point(|b| b.row <= self.top)
            .saturating_sub(1);
        self.blocks[first..]
            .iter()
            .chain(self.blocks[..first].iter().rev())
            .find(|b| matches!(entries.get(b.entry), Some(Entry::Tool { .. })))
            .map(|b| b.entry)
    }
}

/// First physical row of a transcript entry at the current pane width.
struct Block {
    entry: usize,
    row: usize,
}

#[derive(Default)]
enum Position {
    #[default]
    Open,
    At {
        entry: usize,
        line: usize,
    },
    Bottom,
}

/// Keep one view per thread and viewing client. New snapshots can reuse its draft and scroll.
#[derive(Default)]
pub struct ThreadView {
    pub draft: Option<String>,
    pub reply_parked: bool,
    pub selecting_command: bool,
    pub first_prompt: bool,
    pub reply_key: Option<char>,
    position: Position,
    expanded: HashSet<usize>,
}

impl ThreadView {
    /// Toggle the run of consecutive tools starting at this transcript entry.
    pub fn toggle_tools(&mut self, first_entry: usize) {
        if !self.expanded.insert(first_entry) {
            self.expanded.remove(&first_entry);
        }
    }

    pub fn focus_attention(&mut self) {
        self.position = Position::Open;
    }

    pub fn scroll_by(&mut self, frame: &ThreadFrame, delta: isize) {
        let top = frame.top.saturating_add_signed(delta);
        if top >= frame.max_top {
            self.position = Position::Bottom;
        } else if let Some(b) =
            frame.blocks[..frame.blocks.partition_point(|b| b.row <= top)].last()
        {
            self.position = Position::At {
                entry: b.entry,
                line: top - b.row,
            };
        }
    }

    pub fn render(
        &self,
        summary: &ThreadSummary,
        entries: &[Entry],
        width: usize,
        height: usize,
        theme: Theme,
        keys: &[String],
    ) -> ThreadFrame {
        let mut frame = ThreadFrame {
            lines: Vec::new(),
            cursor: None,
            anchor: Anchor::Latest,
            top: 0,
            max_top: 0,
            page_rows: 0,
            blocks: Vec::new(),
        };
        if width == 0 || height == 0 {
            return frame;
        }
        let margin = gutter(width);
        let inner = width - 2 * margin;
        let mut name = inline(&summary.thread_name);
        if summary.archived {
            name.insert_str(0, "[Archived] ");
        }
        let scope = format!(" / {}", inline(&summary.session_name));
        let scoped = width >= 64
            && name.width() + scope.width() + summary.execution_host.width() + 2 <= inner;
        let title = if scoped {
            format!("{name}{scope}")
        } else {
            name.clone()
        };
        let (left, gap, host) = edges(&title, &summary.execution_host, inner);
        let label = if scoped {
            format!(
                "{}{}",
                paint(&name, theme.active_label.bold()),
                muted(&scope)
            )
        } else {
            paint(&left, theme.active_label.bold())
        };
        let mut header = vec![format!(
            "{}{label}{gap}{}",
            " ".repeat(margin),
            muted(&host)
        )];
        if height >= 17 {
            header.push(muted(&"─".repeat(width)));
        }
        let transcript = self.transcript(summary, entries, inner, theme);
        let (footer, cursor) = self.footer(
            summary,
            &transcript,
            inner,
            height.saturating_sub(header.len()).max(1),
            theme,
            keys,
        );
        header.truncate(height - footer.len());
        let remaining = height - header.len() - footer.len();
        let show_status = remaining >= 2 && !matches!(transcript.anchor, Anchor::Review(_));
        let mut available = remaining - usize::from(show_status);
        if height >= 22 && transcript.lines.len() < available {
            header.insert(0, String::new());
            available -= 1;
        }
        frame.page_rows = available;
        frame.max_top = transcript.lines.len().saturating_sub(available);
        frame.top = match self.position {
            Position::Open => transcript.anchor_row.unwrap_or(frame.max_top),
            Position::At { entry, line } => transcript.row_of(entry, line),
            Position::Bottom => frame.max_top,
        }
        .min(frame.max_top);
        frame.anchor = if transcript.anchor_visible(frame.top, available) {
            transcript.anchor
        } else {
            Anchor::Offscreen
        };
        frame.blocks = transcript.blocks;
        let header_rows = header.len();
        frame.lines = header;
        frame
            .lines
            .extend(transcript.lines.into_iter().skip(frame.top).take(available));
        let footer_row = height - footer.len();
        let outcome_visible = transcript
            .outcome_row
            .is_some_and(|row| (frame.top..frame.top + available).contains(&row));
        if show_status && !outcome_visible {
            if frame.lines.len() + 1 < footer_row {
                frame.lines.push(String::new());
            }
            let status = clip(summary.status.label(), inner);
            frame.lines.push(paint(&status, theme.prompt));
        }
        frame.lines.resize(footer_row, String::new());
        frame.lines.extend(footer);
        inset(&mut frame.lines[header_rows..], margin);
        frame.cursor = cursor.map(|(row, col)| (footer_row + row, col + margin));
        frame
    }

    fn transcript(
        &self,
        s: &ThreadSummary,
        entries: &[Entry],
        width: usize,
        theme: Theme,
    ) -> Transcript {
        let mut body = Transcript {
            lines: Vec::new(),
            blocks: Vec::new(),
            anchor: Anchor::Latest,
            anchor_row: None,
            outcome_row: None,
            has_tools: false,
            parked_draft: false,
        };
        let speaker = s
            .provider
            .as_deref()
            .map(inline)
            .unwrap_or_else(|| "Agent".into());
        let mut i = 0;
        while i < entries.len() {
            body.begin_entry(i);
            match &entries[i] {
                Entry::Draft(text) => {
                    body.parked_draft = true;
                    body.lines.extend(wrap("Parked draft", width));
                    body.lines.extend(wrap(text, width));
                }
                Entry::User(text) => {
                    if width < 4 {
                        body.lines.extend(wrap("You", width));
                        body.lines.extend(wrap(text, width));
                        i += 1;
                        continue;
                    }
                    let bar = paint("│", theme.prompt);
                    let content_width = width - 2;
                    let fill =
                        |line: &str, style| paint(&padded(&format!(" {line}"), width - 1), style);
                    body.lines
                        .push(format!("{bar}{}", fill("You", theme.surface.bold())));
                    for line in wrap(text, content_width) {
                        body.lines
                            .push(format!("{bar}{}", fill(&line, theme.surface)));
                    }
                }
                Entry::Labeled(label, text) => {
                    body.lines
                        .extend(wrap(label, width).iter().map(|l| muted(l)));
                    body.lines.extend(wrap(text, width));
                }
                Entry::Notice(text) => {
                    body.lines
                        .extend(wrap(text, width).iter().map(|l| muted(l)));
                }
                Entry::Agent(text) => {
                    body.lines
                        .push(paint(&clip(&speaker, width), theme.prompt.bold()));
                    body.lines.extend(wrap(text, width.min(82)));
                }
                Entry::Tool { .. } => {
                    let count = entries[i..]
                        .iter()
                        .take_while(|e| matches!(e, Entry::Tool { .. }))
                        .count();
                    body.has_tools = true;
                    let rows = tools(
                        &entries[i..i + count],
                        self.expanded.contains(&i),
                        width.saturating_sub(2).max(1),
                    );
                    body.lines.extend(
                        rows.iter()
                            .map(|line| muted(&clip(&format!("│ {line}"), width))),
                    );
                    i += count;
                    continue;
                }
                Entry::Request(request) => {
                    let current = s.pending_request.as_ref().filter(|r| {
                        r.turn_id == request.turn_id && r.id == request.id && r.kind == request.kind
                    });
                    if let Some(r) = current {
                        body.focus(Anchor::Request(r.clone()));
                    }
                    body.lines.extend(request_lines(
                        current.unwrap_or(request),
                        current.is_some(),
                        &s.execution_host,
                        width,
                    ));
                }
                Entry::Result { id, text, findings } => {
                    let review = s.pending_request.is_none()
                        && s.status == Status::ReadyForReview
                        && s.result_id == Some(*id);
                    if review {
                        body.focus(Anchor::Review(*id));
                    }
                    body.lines
                        .push(paint(&clip("Result", width), theme.active_label.bold()));
                    body.lines.extend(wrap(text, width));
                    for finding in findings {
                        let report = &finding.report;
                        body.lines.push(String::new());
                        body.lines.extend(wrap(
                            &format!(
                                "{} · {} · {}",
                                report.outcome.label(),
                                report.name,
                                finding.reviewer
                            ),
                            width,
                        ));
                        body.lines.extend(wrap(&report.text, width));
                    }
                    if review {
                        body.lines
                            .extend(wrap(&format!("{}  [Accept]", s.status.label()), width));
                    }
                }
                Entry::Failed(reason) | Entry::Interrupted(reason) => {
                    let status = if matches!(entries[i], Entry::Failed(_)) {
                        Status::Failed
                    } else {
                        Status::Interrupted
                    };
                    if status == s.status {
                        body.outcome_row = Some(body.lines.len());
                    }
                    body.lines
                        .push(paint(&clip(status.label(), width), theme.prompt.bold()));
                    if !reason.is_empty() {
                        body.lines.extend(wrap(reason, width));
                    }
                }
            }
            i += 1;
        }
        if let Some(pending) = &s.pending_request
            && body.anchor_row.is_none()
        {
            body.begin_entry(entries.len());
            body.focus(Anchor::Request(pending.clone()));
            body.lines
                .extend(request_lines(pending, true, &s.execution_host, width));
        } else if ((entries.is_empty() && s.status != Status::Working)
            || (s.status == Status::Failed && !matches!(entries.last(), Some(Entry::Failed(_))))
            || (s.status == Status::Interrupted
                && !matches!(entries.last(), Some(Entry::Interrupted(_)))))
            && let Some(activity) = &s.activity
        {
            body.begin_entry(entries.len());
            body.lines.extend(wrap(activity, width));
        }
        body
    }

    fn footer(
        &self,
        s: &ThreadSummary,
        body: &Transcript,
        width: usize,
        height: usize,
        theme: Theme,
        keys: &[String],
    ) -> (Vec<String>, Option<(usize, usize)>) {
        let writing = self.draft.is_some() && !self.reply_parked;
        let (prompt, hint) = match (&self.draft, &body.anchor) {
            (Some(text), _) if self.selecting_command => (
                text.clone(),
                "↑/↓ choose | Tab complete | Enter select | Ctrl+R refresh | Esc cancel",
            ),
            (Some(text), _) if self.reply_parked => {
                (text.clone(), "i edit | Local draft | Enter send")
            }
            (Some(text), _) => (text.clone(), "Enter send | F5 draft | Esc cancel"),
            (_, Anchor::Request(r)) if r.kind == RequestKind::Approval => {
                let hint = match (r.approval_choices.allow, r.approval_choices.decline) {
                    (true, true) => "1 allow once | 2 decline",
                    (true, false) => "1 allow once",
                    (false, true) => "2 decline",
                    (false, false) => "No supported choices",
                };
                ("Answer the request above".into(), hint)
            }
            (_, Anchor::Request(_)) => ("Answer the question…".into(), "i answer"),
            _ if body.parked_draft => ("Saved draft".into(), "Enter send draft"),
            _ if s.status == Status::Parked => ("Write a prompt…".into(), "i compose"),
            _ => {
                let activity = s
                    .activity
                    .as_deref()
                    .filter(|_| s.status == Status::Working);
                let prompt = activity.map(activity_label).unwrap_or_else(|| {
                    format!(
                        "Reply to {}…",
                        inline(s.provider.as_deref().unwrap_or("agent"))
                    )
                });
                (prompt, "i reply")
            }
        };
        let hint = match (self.reply_key, hint.strip_prefix("i ")) {
            (Some(key), Some(action)) => format!("{key} {action}"),
            _ => hint.into(),
        };
        let mut hints = vec![hint];
        if writing {
            hints.push("Ctrl+G editor".into());
        }
        if matches!(body.anchor, Anchor::Review(_)) && self.draft.is_none() && !body.parked_draft {
            hints.push("Enter accept".into());
        }
        if body.has_tools && !writing {
            hints.push("o activity".into());
        }
        hints.extend_from_slice(keys);
        let mut tail = if s.status == Status::Parked && s.readings == Readings::default() {
            Vec::new()
        } else {
            readings(&s.readings, width, theme)
        };
        tail.extend(fields(hints, width).iter().map(|line| muted(line)));
        // Give short panes to the exchange first. Long drafts scroll inside
        // their band, leaving space for the last reply and the turn status.
        let room = height.saturating_sub(tail.len() + 4).max(1);
        let (mut footer, cursor) = prompt_band(&prompt, writing, width, room, theme);
        footer.extend(tail);
        footer.truncate(height);
        (footer, cursor)
    }
}

struct Transcript {
    lines: Vec<String>,
    blocks: Vec<Block>,
    anchor: Anchor,
    anchor_row: Option<usize>,
    outcome_row: Option<usize>,
    has_tools: bool,
    parked_draft: bool,
}

impl Transcript {
    fn begin_entry(&mut self, entry: usize) {
        self.blocks.push(Block {
            entry,
            row: self.lines.len(),
        });
        if !self.lines.is_empty() {
            self.lines.push(String::new());
        }
    }

    fn row_of(&self, entry: usize, line: usize) -> usize {
        let next = self.blocks.partition_point(|b| b.entry <= entry);
        let Some(block) = self.blocks[..next].last() else {
            return 0;
        };
        let end = self.blocks.get(next).map_or(self.lines.len(), |b| b.row);
        (block.row + line).min(end.saturating_sub(1))
    }

    fn anchor_visible(&self, top: usize, available: usize) -> bool {
        let Some(start) = self.anchor_row else {
            return true;
        };
        let next = self.blocks.partition_point(|b| b.row <= start);
        let end = self.blocks.get(next).map_or(self.lines.len(), |b| b.row);
        available > 0 && start < top + available && top < end
    }

    fn focus(&mut self, anchor: Anchor) {
        self.anchor_row = Some(self.lines.len());
        self.anchor = anchor;
    }
}

fn request_lines(request: &PendingRequest, current: bool, host: &str, width: usize) -> Vec<String> {
    let label = match request.kind {
        RequestKind::Question => "Question",
        RequestKind::Approval => "Permission requested",
    };
    let mut lines: Vec<_> = wrap(&format!("{label} on {}", inline(host)), width)
        .iter()
        .map(|line| paint(line, clap::builder::styling::Style::new().bold()))
        .collect();
    let text = command_prompt(request).unwrap_or_else(|| request.text.clone());
    lines.extend(wrap(&text, width));
    if current && request.kind == RequestKind::Approval {
        let choices = request.approval_choices;
        let labels = [
            choices.allow.then(|| "1 Allow once".into()),
            choices.decline.then(|| "2 Decline".into()),
        ];
        lines.extend(fields(labels.into_iter().flatten(), width));
    }
    lines
}

/// Render the simple Codex command envelope as the question, reason, command
/// and directory. Richer permission requests retain their complete payload.
fn command_prompt(request: &PendingRequest) -> Option<String> {
    if request.kind != RequestKind::Approval {
        return None;
    }
    let json = request.text.strip_prefix("Allow this command?\n")?;
    let mut params: serde_json::Map<String, serde_json::Value> = serde_json::from_str(json).ok()?;
    let command = params.remove("command")?;
    let mut lines = vec!["Allow this command?"];
    let reason = params.remove("reason").unwrap_or_default();
    if !reason.is_null() {
        lines.push(reason.as_str()?);
    }
    lines.push(command.as_str()?);
    let cwd = params.remove("cwd").unwrap_or_default();
    let mut text = lines.join("\n");
    if !cwd.is_null() {
        text.push_str(&format!("\nDirectory: {}", cwd.as_str()?));
    }
    params.remove("itemId");
    params.is_empty().then_some(text)
}

// Older daemons recorded the whole shell invocation as the activity label.
// Keep it available in expanded details without filling the reply prompt.
fn activity_label(text: &str) -> String {
    if let Some((program, args)) = text.split_once(' ')
        && matches!(
            program.rsplit('/').next(),
            Some("zsh" | "bash" | "sh" | "fish")
        )
        && (args.starts_with("-lc ") || args.starts_with("-c "))
        && let Some((_, status)) = args.rsplit_once(" (")
        && matches!(status, "started)" | "completed)" | "failed)" | "declined)")
    {
        return format!("Shell command ({status}");
    }
    inline(text)
}

fn tools(group: &[Entry], expanded: bool, width: usize) -> Vec<String> {
    let count = group.len();
    let arrow = if expanded { '▾' } else { '▸' };
    let noun = if count == 1 { "action" } else { "actions" };
    let Some(Entry::Tool { summary, .. }) = group.last() else {
        unreachable!()
    };
    let summary = activity_label(summary);
    let mut lines = vec![clip(&format!("{arrow} {count} {noun} | {summary}"), width)];
    if expanded {
        let indent = if width >= 6 { 2 } else { 0 };
        for entry in group {
            if let Entry::Tool { summary, output } = entry {
                let mut details = wrap(summary, width - indent);
                if !output.is_empty() {
                    details.extend(wrap(output, width - indent));
                }
                inset(&mut details, indent);
                lines.extend(details);
            }
        }
    }
    lines
}

fn tokens(n: u64) -> String {
    if n >= 1_000 && n.is_multiple_of(1_000) {
        format!("{}k", n / 1_000)
    } else {
        n.to_string()
    }
}

fn readings(r: &Readings, width: usize, theme: Theme) -> Vec<String> {
    let model = inline(r.model.as_deref().unwrap_or("model —"));
    let effort = r
        .effort
        .as_ref()
        .map_or_else(|| "effort —".into(), |e| format!("{e} effort"));
    let mut identity = fields([model.clone(), effort], width);
    let used = r.context_used.map(tokens);
    let limit = r.context_limit.map(tokens);
    let mut context = match (&used, &limit) {
        (Some(used), Some(limit)) => format!("context {used} / {limit}"),
        (Some(used), None) => format!("context {used} tokens used / limit —"),
        (None, Some(limit)) => format!("context used — / {limit} token limit"),
        (None, None) => "context —".into(),
    };
    let percent = r
        .context_percent
        .or_else(|| {
            let limit = r.context_limit.filter(|&l| l > 0)?;
            Some(r.context_used? as f64 * 100.0 / limit as f64)
        })
        .filter(|p| p.is_finite());

    let mut metrics = Vec::new();
    if context.width() > width || (width < 26 && used.is_some() && limit.is_some()) {
        metrics.push("context".into());
        metrics.push(used.map_or_else(|| "used —".into(), |n| format!("{n} tokens used")));
        context = limit.map_or_else(|| "limit —".into(), |n| format!("{n} token limit"));
    }
    let mut meter = String::new();
    if let Some(percent) = percent {
        let reading = format!("({}% used)", (percent * 10.0).round() / 10.0);
        if context.width() + 1 + reading.width() <= width {
            context.push(' ');
            context.push_str(&reading);
            let cells = width.saturating_sub(context.width() + 1).min(6);
            if cells >= 3 {
                let filled = (percent.clamp(0.0, 100.0) * cells as f64 / 100.0).round() as usize;
                meter = format!("{}{}", "━".repeat(filled), "─".repeat(cells - filled));
                context = format!("{meter} {context}");
            }
        } else {
            metrics.push(context);
            context = reading;
        }
    }
    metrics.push(context);
    let mut metrics = fields(metrics, width);
    // Measure the plain fields before coloring the model and the meter.
    let same_line = width >= 60
        && identity.len() == 1
        && metrics.len() == 1
        && identity[0].width() + 3 + metrics[0].width() <= width;
    if let Some(first) = identity.first_mut()
        && first.starts_with(&model)
    {
        first.replace_range(..model.len(), &paint(&model, theme.prompt.bold()));
    }
    if !meter.is_empty() {
        for line in &mut metrics {
            if let Some(start) = line.find(&meter) {
                let filled = meter.trim_end_matches('─');
                let track = &meter[filled.len()..];
                let accent = if percent.is_some_and(|p| p >= 90.0) {
                    theme.prompt.bold()
                } else {
                    theme.prompt
                };
                line.replace_range(
                    start..start + meter.len(),
                    &format!("{}{}", paint(filled, accent), muted(track)),
                );
                break;
            }
        }
    }
    if same_line {
        identity[0].push_str(" | ");
        identity[0].push_str(&metrics[0]);
    } else {
        identity.extend(metrics);
    }
    identity
}
