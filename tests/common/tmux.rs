use super::common::Orb;
use std::{
    path::PathBuf,
    process::Command,
    thread::sleep,
    time::{Duration, Instant},
};

pub struct Tmux(pub PathBuf);

pub fn table_text(frame: &str) -> String {
    frame
        .lines()
        .map(|row| row.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect::<Vec<_>>()
        .join("\n")
}

impl Tmux {
    pub fn run(&self, args: &[&str]) -> String {
        let output = Command::new("tmux")
            .arg("-S")
            .arg(&self.0)
            .env_remove("TMUX")
            .env_remove("TMUX_PANE")
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "tmux {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout)
            .unwrap()
            .trim_end()
            .to_owned()
    }

    pub fn dashboard(&self, orb: &Orb, extra: &[&str]) -> String {
        let mut args = vec![
            "new-window",
            "-P",
            "-F",
            "#{pane_id}",
            env!("CARGO_BIN_EXE_orbmux"),
            "-c",
            orb.config.to_str().unwrap(),
        ];
        args.extend_from_slice(extra);
        args.push("dashboard");
        self.run(&args)
    }

    pub fn keys(&self, pane: &str, keys: &[&str]) {
        let mut cmd = vec!["send-keys", "-t", pane];
        cmd.extend_from_slice(keys);
        self.run(&cmd);
    }

    pub fn shows(&self, pane: &str, expected: &str) {
        self.wait_for_text(pane, expected, false);
    }

    #[allow(
        dead_code,
        reason = "Only the session-table fixtures need column matching."
    )]
    pub fn shows_row(&self, pane: &str, expected: &str) {
        self.wait_for_text(pane, expected, true);
    }

    fn wait_for_text(&self, pane: &str, expected: &str, table: bool) {
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            let frame = self.run(&["capture-pane", "-p", "-t", pane]);
            let matches = if table {
                table_text(&frame).contains(expected)
            } else {
                frame.contains(expected)
            };
            if matches {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "missing {expected:?} in\n{frame}"
            );
            sleep(Duration::from_millis(30));
        }
    }
}

impl Drop for Tmux {
    fn drop(&mut self) {
        let _ = Command::new("tmux")
            .arg("-S")
            .arg(&self.0)
            .arg("kill-server")
            .output();
    }
}
