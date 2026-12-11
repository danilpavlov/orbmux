use super::{common::Orb, tmux::Tmux};
use serde_json::Value;
use std::{
    thread::sleep,
    time::{Duration, Instant},
};

// A tmux pane supplies a real terminal for each attached client. Sending the
// prefix to that terminal exercises the plugin, command prompts and popups.
pub struct Rig {
    pub server: Tmux,
    pub terminals: Tmux,
}

impl Rig {
    pub fn start(orb: &Orb) -> Self {
        let start = |name: &str| {
            let tm = Tmux(orb.dir.join(name));
            tm.run(&[
                "-f",
                "/dev/null",
                "new-session",
                "-d",
                "-s",
                "plain",
                "-x",
                "115",
                "-y",
                "34",
                "/bin/sh",
            ]);
            tm.run(&["set-option", "-g", "default-shell", "/bin/sh"]);
            tm.run(&["set-option", "-s", "escape-time", "15"]);
            tm
        };
        let rig = Self {
            server: start("orb.sock"),
            terminals: start("term.sock"),
        };
        rig.server.run(&["set", "-gw", "remain-on-exit", "failed"]);
        rig.server.run(&[
            "set-option",
            "-g",
            "@orbmux-config",
            orb.config.to_str().unwrap(),
        ]);
        rig.server.run(&[
            "set-option",
            "-g",
            "@orbmux-bin",
            env!("CARGO_BIN_EXE_orbmux"),
        ]);
        rig
    }

    #[allow(dead_code)]
    pub fn install_thread_tabs(&self) {
        self.server.run(&["set", "-g", "@orbmux-thread-key", "T"]);
        self.install();
    }

    pub fn install(&self) {
        self.server.run(&[
            "run-shell",
            concat!(env!("CARGO_MANIFEST_DIR"), "/orbmux.tmux"),
        ]);
    }

    pub fn attach(&self, session: &str) -> Client<'_> {
        let pane = self.terminals.run(&[
            "new-window",
            "-P",
            "-F",
            "#{pane_id}",
            "env",
            "-u",
            "TMUX",
            "-u",
            "TMUX_PANE",
            "TERM=xterm-256color",
            "tmux",
            "-S",
            self.server.0.to_str().unwrap(),
            "attach-session",
            "-t",
            session,
        ]);
        let tty = self
            .terminals
            .run(&["display", "-p", "-t", &pane, "#{pane_tty}"]);
        let client = Client {
            rig: self,
            pane,
            tty,
        };
        until(|| client.where_am_i(), |s| !s.is_empty());
        client
    }

    pub fn split_editor(&self, target: &str, directory: &std::path::Path) -> String {
        self.server.run(&[
            "split-window",
            "-P",
            "-F",
            "#{pane_id}",
            "-t",
            target,
            "-c",
            directory.to_str().unwrap(),
            "sh",
            "-c",
            "if command -v nvim >/dev/null; then exec nvim -u NONE -i NONE -n; else exec cat; fi",
        ])
    }

    pub fn windows(&self, session: &str) -> usize {
        self.server
            .run(&["list-windows", "-t", session, "-F", "#{window_id}"])
            .lines()
            .count()
    }
}

pub struct Client<'a> {
    rig: &'a Rig,
    pub pane: String,
    pub tty: String,
}

impl Client<'_> {
    #[allow(dead_code)]
    pub fn orbmux_frame(&self) -> String {
        until(
            || {
                self.rig
                    .terminals
                    .run(&["capture-pane", "-p", "-t", &self.pane])
            },
            |frame| frame.contains("switch view") && self.where_am_i().is_empty(),
        )
    }

    pub fn keys(&self, keys: &[&str]) {
        self.rig.terminals.keys(&self.pane, keys);
    }
    pub fn text(&self, s: &str) {
        self.rig
            .terminals
            .run(&["send-keys", "-t", &self.pane, "-l", s]);
    }
    pub fn shows(&self, text: &str) {
        let deadline = Instant::now() + Duration::from_secs(6);
        loop {
            let frame = self
                .rig
                .terminals
                .run(&["capture-pane", "-p", "-t", &self.pane]);
            if frame.contains(text) {
                return;
            }
            if Instant::now() >= deadline {
                let ids = self
                    .rig
                    .server
                    .run(&["list-panes", "-a", "-F", "#{pane_id}"]);
                let panes: Vec<_> = ids
                    .lines()
                    .map(|id| {
                        (
                            self.rig.server.run(&[
                                "display",
                                "-p",
                                "-t",
                                id,
                                "#{pane_start_command}",
                            ]),
                            self.rig
                                .server
                                .run(&["capture-pane", "-p", "-S", "-", "-t", id]),
                        )
                    })
                    .collect();
                panic!("missing {text:?} in attached client\n{frame}\nNative panes: {panes:?}");
            }
            sleep(Duration::from_millis(25));
        }
    }
    pub fn where_am_i(&self) -> String {
        let lines = self
            .rig
            .server
            .run(&["list-clients", "-F", "#{client_name} #{pane_id}"]);
        lines
            .lines()
            .find_map(|l| l.split_once(' ').filter(|(name, _)| *name == self.tty))
            .map(|(_, p)| p.to_owned())
            .unwrap_or_default()
    }
    #[track_caller]
    pub fn at(&self, pane: &str) {
        until(|| self.where_am_i(), |p| p == pane);
    }
    pub fn highlight_row(&self, orb: &Orb, name: &str) {
        self.shows("Enter open");
        let rows = orb.run(&["list"]);
        let mut rows: Vec<_> = rows.as_array().unwrap().iter().collect();
        rows.sort_by_key(|r| {
            ["session_host", "session_id", "thread_name", "thread_id"]
                .map(|k| r[k].as_str().unwrap())
        });
        let index = rows.iter().position(|r| r["thread_name"] == name).unwrap();
        self.keys(&vec!["Up"; rows.len()]);
        if index > 0 {
            self.keys(&vec!["Down"; index]);
        }
    }
    pub fn select_row(&self, orb: &Orb, name: &str) {
        self.highlight_row(orb, name);
        self.keys(&["Enter"]);
    }
    pub fn thread_picker(&self, orb: &Orb, prefix: &str, key: &str, session: &str) {
        let (owner, id) = session.split_once('/').unwrap();
        self.keys(&[prefix, key]);
        self.shows("Orbmux session for this thread");
        let rows = orb.run(&["list-sessions"]);
        let mut rows: Vec<_> = rows
            .as_array()
            .unwrap()
            .iter()
            .filter(|s| {
                s["session_host"] == owner
                    && s["archived"] == false
                    && s["deletion_pending"].is_null()
            })
            .collect();
        rows.sort_by_key(|s| ["session_name", "session_id"].map(|k| s[k].as_str().unwrap()));
        let index = rows.iter().position(|s| s["session_id"] == id).unwrap();
        if index > 0 {
            self.keys(&vec!["Down"; index]);
        }
        self.keys(&["Enter"]);
        self.shows("Run this thread on");
    }
    pub fn prompt(&self, prefix: &str, key: &str, value: &str) {
        self.keys(&[prefix, key]);
        self.keys(&["C-u"]);
        self.text(value);
        self.keys(&["Enter"]);
    }
}

#[track_caller]
pub fn until<T: std::fmt::Debug>(mut read: impl FnMut() -> T, matches: impl Fn(&T) -> bool) -> T {
    let deadline = Instant::now() + Duration::from_secs(6);
    loop {
        let value = read();
        if matches(&value) {
            return value;
        }
        assert!(Instant::now() < deadline, "timed out, last value {value:?}");
        sleep(Duration::from_millis(25));
    }
}

pub fn session_named(orb: &Orb, name: &str) -> Value {
    until(
        || {
            orb.run(&["list-sessions"])
                .as_array()
                .unwrap()
                .iter()
                .find(|s| s["session_name"] == name)
                .cloned()
        },
        Option::is_some,
    )
    .unwrap()
}
