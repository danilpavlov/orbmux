use super::layout::Theme;
use crate::tmux::handoff::Settings;
use anyhow::{Result, ensure};
use clap::builder::styling::{Ansi256Color, Color, RgbColor, Style};
use crossterm::{
    cursor::{Hide, MoveTo, Show},
    event::{DisableBracketedPaste, EnableBracketedPaste, KeyCode, KeyEvent, KeyModifiers},
    execute, queue,
    style::Print,
    terminal::{self, Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen},
};
use std::io::{self, BufWriter, IsTerminal, Stdout, Write};

pub struct Terminal {
    out: BufWriter<Stdout>,
    previous: Vec<String>,
}

impl Terminal {
    pub fn open() -> Result<Self> {
        ensure!(
            io::stdin().is_terminal() && io::stdout().is_terminal(),
            "the dashboard needs an interactive terminal"
        );
        terminal::enable_raw_mode()?;
        let mut term = Self {
            out: BufWriter::new(io::stdout()),
            previous: vec![],
        };
        execute!(
            term.out,
            EnterAlternateScreen,
            EnableBracketedPaste,
            Hide,
            Clear(ClearType::All)
        )?;
        Ok(term)
    }

    pub fn draw(&mut self, lines: Vec<String>, cursor: Option<(usize, usize)>) -> Result<()> {
        for (row, line) in lines.iter().enumerate() {
            if self.previous.get(row) != Some(line) {
                queue!(
                    self.out,
                    MoveTo(0, row as u16),
                    Clear(ClearType::CurrentLine),
                    Print(line)
                )?;
            }
        }
        for row in lines.len()..self.previous.len() {
            queue!(
                self.out,
                MoveTo(0, row as u16),
                Clear(ClearType::CurrentLine)
            )?;
        }
        match cursor {
            Some((row, col)) => queue!(self.out, MoveTo(col as u16, row as u16), Show)?,
            None => queue!(self.out, Hide)?,
        }
        self.out.flush()?;
        self.previous = lines;
        Ok(())
    }

    pub fn resized(&mut self) {
        self.previous.clear();
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        let _ = execute!(self.out, DisableBracketedPaste, Show, LeaveAlternateScreen);
        let _ = terminal::disable_raw_mode();
    }
}

pub fn theme(settings: &Settings) -> Theme {
    if std::env::var_os("NO_COLOR").is_some() {
        return Theme::default();
    }
    let window = tmux_style(&settings.window_style);
    // Keep the user's pane colors for normal text. Give messages and the input
    // a small lift from the pane background when tmux supplies an RGB theme.
    let surface = match window.get_bg_color() {
        Some(Color::Rgb(RgbColor(r, g, b))) => {
            let light = u32::from(r) * 299 + u32::from(g) * 587 + u32::from(b) * 114 > 128000;
            let lift = |c: u8| {
                if light {
                    c.saturating_sub(16)
                } else {
                    c.saturating_add(16)
                }
            };
            window.bg_color(Some(RgbColor(lift(r), lift(g), lift(b)).into()))
        }
        Some(_) => window,
        None => RgbColor(224, 224, 224).on(RgbColor(26, 26, 26)),
    };
    Theme {
        active_label: tmux_style(&settings.active_style),
        prompt: tmux_style(&settings.prompt_style),
        surface,
    }
}

fn tmux_style(value: &str) -> Style {
    let mut style = Style::new();
    for item in value.split(',') {
        style = match item {
            "bold" => style.bold(),
            "italics" => style.italic(),
            "underscore" => style.underline(),
            "reverse" => style.invert(),
            _ if item.starts_with("fg=") => style.fg_color(color(&item[3..])),
            _ if item.starts_with("bg=") => style.bg_color(color(&item[3..])),
            _ => style,
        };
    }
    style
}

fn color(value: &str) -> Option<Color> {
    if let Some(hex) = value.strip_prefix('#').filter(|h| h.len() == 6) {
        let rgb = u32::from_str_radix(hex, 16).ok()?;
        return Some(RgbColor((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8).into());
    }
    let index = if let Some(n) = value
        .strip_prefix("colour")
        .or_else(|| value.strip_prefix("color"))
    {
        n.parse().ok()?
    } else {
        let name = value.strip_prefix("bright").unwrap_or(value);
        let basic = [
            "black", "red", "green", "yellow", "blue", "magenta", "cyan", "white",
        ]
        .iter()
        .position(|c| *c == name)?;
        basic as u8 + if name != value { 8 } else { 0 }
    };
    Some(Ansi256Color(index).into())
}

pub enum Shortcut {
    Prefix,
    Unbound,
    Toggle,
    NewThread,
    RenameThread,
    Workspaces,
    Sessions,
    SelectIndex(usize),
}

pub(crate) fn list_index(key: KeyEvent, base_index: usize) -> Option<usize> {
    match key.code {
        KeyCode::Char(digit @ '0'..='9') if key.modifiers.is_empty() => {
            usize::from(digit as u8 - b'0').checked_sub(base_index)
        }
        _ => None,
    }
}

#[derive(Default)]
pub struct Shortcuts {
    armed: bool,
}

impl Shortcuts {
    pub fn press(&mut self, settings: &Settings, event: KeyEvent) -> Option<Shortcut> {
        let mut mods = event.modifiers;
        if matches!(event.code, KeyCode::Char(c) if c.is_uppercase()) {
            mods.remove(KeyModifiers::SHIFT);
        }
        let matches = |key: &str| tmux_key(key) == Some((event.code, mods));
        let prefix = matches(&settings.prefix) || matches(&settings.prefix2);
        if std::mem::take(&mut self.armed) {
            return Some(if matches(&settings.toggle) {
                Shortcut::Toggle
            } else if matches(&settings.new_window) {
                Shortcut::NewThread
            } else if matches(&settings.workspace) {
                Shortcut::Workspaces
            } else if matches(&settings.sessions) {
                Shortcut::Sessions
            } else if matches(",") {
                Shortcut::RenameThread
            } else if let Some(index) = list_index(event, settings.base_index) {
                Shortcut::SelectIndex(index)
            } else if prefix {
                self.armed = true;
                Shortcut::Prefix
            } else {
                Shortcut::Unbound
            });
        }
        if prefix {
            self.armed = true;
            return Some(Shortcut::Prefix);
        }
        None
    }
}

fn tmux_key(mut key: &str) -> Option<(KeyCode, KeyModifiers)> {
    let mut mods = KeyModifiers::NONE;
    while key.len() > 1 {
        let Some((modifier, rest)) = key.split_once('-') else {
            break;
        };
        mods |= match modifier {
            "C" => KeyModifiers::CONTROL,
            "M" => KeyModifiers::ALT,
            "S" => KeyModifiers::SHIFT,
            _ => return None,
        };
        key = rest;
    }
    let code = match key {
        "Space" => KeyCode::Char(' '),
        "Tab" => KeyCode::Tab,
        "BTab" => {
            mods |= KeyModifiers::SHIFT;
            KeyCode::BackTab
        }
        "Enter" => KeyCode::Enter,
        "Escape" => KeyCode::Esc,
        "BSpace" => KeyCode::Backspace,
        "DC" => KeyCode::Delete,
        "IC" => KeyCode::Insert,
        "Home" => KeyCode::Home,
        "End" => KeyCode::End,
        "PPage" => KeyCode::PageUp,
        "NPage" => KeyCode::PageDown,
        "Up" => KeyCode::Up,
        "Down" => KeyCode::Down,
        "Left" => KeyCode::Left,
        "Right" => KeyCode::Right,
        _ if key.chars().count() == 1 => {
            let mut c = key.chars().next()?;
            if mods.contains(KeyModifiers::SHIFT) && c.is_ascii_alphabetic() {
                c.make_ascii_uppercase();
                mods.remove(KeyModifiers::SHIFT);
            }
            if mods.contains(KeyModifiers::CONTROL) {
                c.make_ascii_lowercase();
            }
            KeyCode::Char(c)
        }
        _ => KeyCode::F(key.strip_prefix('F')?.parse().ok()?),
    };
    Some((code, mods))
}
