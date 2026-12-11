//! Cell-based layout shared by the Orbmux screens and tmux popups.
use clap::builder::styling::Style;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

#[derive(Clone, Copy, Default)]
pub struct Theme {
    /// Effective current-window style of the viewing client.
    pub active_label: Style,
    /// Effective active-pane border style of the viewing client.
    pub prompt: Style,
    pub surface: Style,
}

impl Theme {
    pub fn on_surface(self, accent: Style) -> Style {
        accent
            .fg_color(accent.get_fg_color().or(self.surface.get_fg_color()))
            .bg_color(accent.get_bg_color().or(self.surface.get_bg_color()))
    }
}

pub(crate) const NUMBER_LABEL_WIDTH: usize = "[0] ".len();

/// Single-key shortcuts occupy a fixed column so longer lists stay aligned.
pub(crate) fn numbered_label(number: usize, label: &str) -> String {
    if number < 10 {
        format!("[{number}] {label}")
    } else {
        format!("    {label}")
    }
}

// Lay out plain text in terminal cells first. Only the renderer may add terminal controls.
pub(crate) fn inline(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

pub(crate) fn clip(text: &str, width: usize) -> String {
    let text = inline(text);
    if text.width() <= width {
        return text;
    }
    if width == 0 {
        return String::new();
    }
    let mut out = String::new();
    let mut remaining = width - 1;
    for cluster in text.graphemes(true) {
        if cluster.width() > remaining {
            break;
        }
        remaining -= cluster.width();
        out.push_str(cluster);
    }
    out.push('…');
    out
}

pub(crate) fn wrap(text: &str, width: usize) -> Vec<String> {
    wrap_lines(text, width, true)
}

pub(crate) fn wrap_lines(text: &str, width: usize, word_wrap: bool) -> Vec<String> {
    let mut lines = Vec::new();
    if width == 0 {
        return lines;
    }
    for paragraph in text.split('\n') {
        let clean = inline(&paragraph.replace('\t', "    "));
        if clean.width() <= width {
            lines.push(clean);
            continue;
        }
        let mut rest = clean.as_str();
        loop {
            let mut used = 0;
            let mut end = 0;
            let mut last_space = None;
            let mut has_word = false;
            for (i, cluster) in rest.grapheme_indices(true) {
                if word_wrap && cluster == " " && has_word {
                    last_space = Some(i);
                }
                if cluster.width() > width - used {
                    break;
                }
                used += cluster.width();
                has_word |= cluster != " ";
                end = i + cluster.len();
            }
            if end == rest.len() {
                lines.push(rest.to_owned());
                break;
            } else if end == 0 {
                // A double-cell glyph in a one-cell pane.
                lines.push("…".into());
                rest = &rest[rest.graphemes(true).next().unwrap().len()..];
            } else if let Some(space) = last_space {
                lines.push(rest[..space].trim_end_matches(' ').into());
                rest = rest[space..].trim_start_matches(' ');
            } else {
                lines.push(rest[..end].into());
                rest = &rest[end..];
            }
            if rest.is_empty() {
                break;
            }
        }
    }
    lines
}

/// Keep each field together when moving it to a continuation line.
pub(crate) fn fields(parts: impl IntoIterator<Item = String>, width: usize) -> Vec<String> {
    separated(parts, width, " | ")
}

pub(crate) fn shortcuts(parts: impl IntoIterator<Item = String>, width: usize) -> Vec<String> {
    separated(parts, width, "   ")
        .iter()
        .map(|s| muted(s))
        .collect()
}

fn separated(
    parts: impl IntoIterator<Item = String>,
    width: usize,
    separator: &str,
) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for part in parts {
        let part = inline(&part);
        if let Some(last) = lines.last_mut()
            && last.width() + separator.width() + part.width() <= width
        {
            last.push_str(separator);
            last.push_str(&part);
        } else if part.width() <= width {
            lines.push(part);
        } else {
            lines.extend(wrap(&part, width));
        }
    }
    lines
}

pub(crate) fn paint(text: &str, style: Style) -> String {
    format!("{style}{text}{style:#}")
}

pub(crate) fn muted(text: &str) -> String {
    paint(text, Style::new().dimmed())
}

/// These helpers take plain text. Padding and clipping always precede styling.
pub(crate) fn padded(text: &str, width: usize) -> String {
    let text = clip(text, width);
    let gap = width.saturating_sub(text.width());
    format!("{text}{}", " ".repeat(gap))
}

pub(crate) fn highlight(text: &str, width: usize) -> String {
    paint(&padded(text, width), Style::new().invert())
}

pub(crate) fn choice(label: &str, selected: bool, width: usize, surface: Style) -> String {
    if selected {
        paint(&padded(&format!("› {label}"), width), surface.bold())
    } else {
        clip(&format!("  {label}"), width)
    }
}

pub(crate) fn chooser(
    headings: &[String],
    choices: &[String],
    selected: usize,
    details: &[String],
    keys: &[&str],
    size: (usize, usize),
    theme: Theme,
) -> Vec<String> {
    let (width, height) = size;
    let mut lines = Vec::new();
    for (i, heading) in headings.iter().enumerate() {
        let style = if i == 0 {
            theme.active_label.bold()
        } else {
            Style::new().dimmed()
        };
        lines.push(paint(&clip(heading, width), style));
    }
    let mut footer: Vec<_> = details.iter().map(|s| muted(&clip(s, width))).collect();
    footer.extend(
        fields(keys.iter().map(|s| s.to_string()), width)
            .iter()
            .map(|s| muted(s)),
    );
    let gaps = height >= lines.len() + footer.len() + 3;
    if gaps {
        lines.push(String::new());
        footer.insert(0, String::new());
    }
    footer.truncate(height.saturating_sub(2));
    lines.truncate(height.saturating_sub(footer.len() + 1));
    let room = height.saturating_sub(lines.len() + footer.len());
    let skip = (selected + 1).saturating_sub(room);
    for (i, label) in choices.iter().enumerate().skip(skip).take(room) {
        lines.push(choice(label, i == selected, width, theme.surface));
    }
    lines.extend(footer);
    lines.resize(height, String::new());
    lines
}

pub(crate) fn gutter(width: usize) -> usize {
    match width {
        0..=31 => 0,
        32..=63 => 1,
        _ => 2,
    }
}

/// Given two labels, leave a gap between them and keep both ends inside the pane.
pub(crate) fn edges(left: &str, right: &str, width: usize) -> (String, String, String) {
    let right = clip(right, width / 2);
    let left = clip(
        left,
        width.saturating_sub(right.width() + usize::from(!right.is_empty())),
    );
    let gap = " ".repeat(width.saturating_sub(left.width() + right.width()));
    (left, gap, right)
}

pub(crate) fn inset(lines: &mut [String], margin: usize) {
    if margin > 0 {
        let spaces = " ".repeat(margin);
        for line in lines.iter_mut().filter(|l| !l.is_empty()) {
            line.insert_str(0, &spaces);
        }
    }
}

/// Wrap and scroll the editable text before painting its full-width background.
pub(crate) fn prompt_band(
    text: &str,
    editing: bool,
    width: usize,
    room: usize,
    theme: Theme,
) -> (Vec<String>, Option<(usize, usize)>) {
    if width == 0 || room == 0 {
        return (vec![], None);
    }
    let mut rows = wrap_lines(&format!("› {text}"), width, !editing);
    let mut col = rows.last().map_or(0, |s| s.width());
    if editing && col == width {
        rows.push(String::new());
        col = 0;
    }
    let ruled = room >= 3 && width >= 20;
    let available = room - 2 * usize::from(ruled);
    let skip = rows.len().saturating_sub(available);
    let mut lines = Vec::new();
    if ruled {
        lines.push(paint(&"─".repeat(width), theme.prompt));
    }
    for (i, line) in rows.into_iter().enumerate().skip(skip) {
        let row = padded(&line, width);
        if i == 0 {
            let accent = theme.on_surface(theme.prompt);
            lines.push(format!(
                "{}{}",
                paint("›", accent.bold()),
                paint(&row["›".len()..], theme.surface)
            ));
        } else {
            lines.push(paint(&row, theme.surface));
        }
    }
    let cursor = editing.then_some((lines.len() - 1, col));
    if ruled {
        lines.push(muted(&"─".repeat(width)));
    }
    (lines, cursor)
}

pub(crate) fn name_form(
    title: &str,
    label: &str,
    text: &str,
    hint: &str,
    width: usize,
    height: usize,
    theme: Theme,
) -> (Vec<String>, Option<(usize, usize)>) {
    if width == 0 || height == 0 {
        return (vec![], None);
    }
    let mut header = vec![
        choice(title, true, width, theme.surface),
        String::new(),
        clip(label, width),
    ];
    let mut keys = wrap(hint, width);
    keys.truncate(height.saturating_sub(2));
    header.truncate(height.saturating_sub(keys.len() + 1));
    let row = header.len();
    let (input, cursor) = prompt_band(text, true, width, 1, theme);
    header.extend(input);
    header.extend(keys.iter().map(|s| muted(s)));
    header.resize(height, String::new());
    (header, cursor.map(|(_, col)| (row, col)))
}

pub(crate) fn age(at: u64, now: u64) -> String {
    let seconds = now.saturating_sub(at);
    let (amount, unit) = match seconds {
        0..60 => (seconds, "s"),
        60..3600 => (seconds / 60, "m"),
        3600..86400 => (seconds / 3600, "h"),
        _ => (seconds / 86400, "d"),
    };
    format!("{amount}{unit} ago")
}
