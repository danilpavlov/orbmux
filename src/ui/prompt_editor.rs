use anyhow::{Context, Result, ensure};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::{env, fmt::Write, fs, os::unix::fs::PermissionsExt, path::Path, process::Command};

const DIVIDER: &str = "--- Write your prompt below this line ---";

pub(super) fn shortcut(key: KeyEvent) -> bool {
    key.code == KeyCode::Char('g') && key.modifiers == KeyModifiers::CONTROL
}

pub(super) struct Prompt<'a> {
    pub draft: &'a mut String,
    pub previous: Option<&'a str>,
    pub question: Option<&'a str>,
}

impl Prompt<'_> {
    pub fn edit(self) -> Result<()> {
        // Editors can replace the file on save and leave backups alongside it.
        let directory = tempfile::Builder::new()
            .prefix("orbmux-prompt-")
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir()
            .context("creating the prompt directory")?;
        let path = directory.path().join("prompt.md");
        let mut document = String::new();
        for (heading, text) in [
            ("Previous agent message", self.previous),
            ("Question", self.question),
        ] {
            if let Some(text) = text {
                writeln!(document, "{heading}")?;
                for line in text.lines() {
                    writeln!(document, "> {line}")?;
                }
                document.push('\n');
            }
        }
        if !document.is_empty() {
            writeln!(document, "{DIVIDER}")?;
        }
        let draft_line = document.lines().count() + 1;
        writeln!(document, "{}", self.draft)?;
        fs::write(&path, document).context("writing the prompt file")?;
        run_editor(&path, draft_line)?;

        let saved = fs::read_to_string(path).context("reading the edited prompt")?;
        let mut lines = saved.lines();
        if draft_line > 1 {
            ensure!(
                lines.any(|line| line == DIVIDER),
                "The prompt divider was removed. Your original draft was kept."
            );
        }
        // Editors may add a final line terminator. Keep intentional blank lines.
        *self.draft = lines.collect::<Vec<_>>().join("\n");
        Ok(())
    }
}

fn run_editor(path: &Path, draft_line: usize) -> Result<()> {
    let setting = ["EDITOR", "VISUAL"]
        .iter()
        .filter_map(|name| env::var(name).ok())
        .find(|value| !value.trim().is_empty())
        .unwrap_or_else(|| "vi".into());
    let words = shlex::split(&setting).context("invalid quoting in editor command")?;
    let (program, args) = words.split_first().context("empty editor command")?;
    let mut command = Command::new(program);
    command.args(args);
    let name = Path::new(program).file_name().and_then(|n| n.to_str());
    if draft_line > 1
        && matches!(
            name,
            Some("vi" | "vim" | "nvim" | "nano" | "emacs" | "emacsclient")
        )
    {
        command.arg(format!("+{draft_line}"));
    }
    let status = command
        .arg(path)
        .status()
        .with_context(|| format!("could not open editor {program}"))?;
    ensure!(
        status.success(),
        "Editor exited with {status}. Your original draft was kept."
    );
    Ok(())
}
