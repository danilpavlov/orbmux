// Exercise the same projection as /threads in this binary-only crate.
#[path = "../src"]
mod orb {
    #[allow(dead_code, unused_imports)]
    pub mod model;
}
use orb::model;

#[path = "../src/ui/dashboard.rs"]
mod dashboard;
#[path = "../src/ui/layout.rs"]
mod layout;
#[path = "../src/ui/thread.rs"]
mod thread;

use clap::builder::styling::AnsiColor;
use dashboard::Panel;
use layout::Theme;
use model::lifecycle::{PendingRequest, Readings, RequestId, RequestKind, Status, ThreadSummary};
use thread::{Anchor, Entry, ThreadView};
use unicode_width::UnicodeWidthStr;
use uuid::Uuid;

fn callback(status: Status) -> ThreadSummary {
    ThreadSummary {
        archived: false,
        session_host: "buildbox".into(),
        session_id: "s1".into(),
        session_name: "oauth".into(),
        execution_host: "devbox".into(),
        thread_id: "t1".into(),
        thread_name: "OAuth callback".into(),
        provider: Some("Codex".into()),
        status,
        activity: Some("Callback test failed".into()),
        activity_at: Some(42),
        pending_request: None,
        result_id: None,
        readings: Readings {
            model: Some("gpt-5.4".into()),
            effort: Some("high".into()),
            context_used: Some(32_000),
            context_limit: Some(128_000),
            context_percent: None,
        },
    }
}

const SESSION: Panel<'_> = Panel::Session {
    host: "buildbox",
    id: "s1",
};
const HOST: Panel<'_> = Panel::Host("devbox");
const STATUSES: [(Status, &str); 8] = [
    (Status::Parked, "Parked"),
    (Status::Working, "working..."),
    (Status::WaitingForYou, "* Waiting for you"),
    (Status::TurnFinished, "Turn finished"),
    (Status::Failed, "Failed"),
    (Status::Interrupted, "Interrupted"),
    (Status::ReadyForReview, "Ready for review"),
    (Status::Done, "Done"),
];

#[test]
fn session_and_host_rows_keep_task_and_literal_status_together() {
    for width in [36, 112] {
        for panel in [SESSION, HOST] {
            for (status, expected) in STATUSES {
                let rows = dashboard::render(
                    &[callback(status)],
                    panel,
                    None,
                    width,
                    54,
                    Theme::default(),
                );
                assert!(
                    rows.lines()
                        .any(|l| l.contains("OAuth callback") && l.contains(expected)),
                    "{rows}"
                );
                assert!(rows.contains("Codex") && rows.contains("devbox"), "{rows}");
                assert!(
                    rows.contains("Callback test failed") && rows.contains("12s ago"),
                    "{rows}"
                );
            }
        }
    }
}

fn approval(turn: &str, id: RequestId) -> PendingRequest {
    PendingRequest {
        kind: RequestKind::Approval,
        turn_id: turn.into(),
        id,
        text: "Start the test database?".into(),
        approval_choices: Default::default(),
    }
}

fn color_theme() -> Theme {
    Theme {
        active_label: AnsiColor::Yellow.on_default(),
        prompt: AnsiColor::Cyan.on_default(),
        ..Theme::default()
    }
}

// A terminal may receive SGR styling and line breaks, but no other control sequences.
fn plain(frame: &str) -> String {
    let mut out = String::new();
    let mut chars = frame.chars();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            assert_eq!(chars.next(), Some('['));
            loop {
                match chars.next() {
                    Some('m') => break,
                    Some('0'..='9' | ';') => (),
                    other => panic!("unexpected terminal command: {other:?}"),
                }
            }
        } else {
            assert!(c == '\n' || !c.is_control(), "unexpected control: {c:?}");
            out.push(c);
        }
    }
    out
}

#[test]
fn panels_filter_and_select_by_both_parts_of_the_key_after_a_rename() {
    let remote = callback(Status::Working);
    let mut local = callback(Status::Parked);
    local.execution_host = "buildbox".into();
    let mut foreign = callback(Status::Done);
    foreign.session_host = "other".into(); // Same session ID, different owner.
    foreign.thread_id = "t2".into();
    foreign.session_name = "release".into();
    let mut rows = [remote, local, foreign];
    let selected = Some(("devbox", "t1"));
    for title in ["OAuth callback", "Renamed task"] {
        rows[0].thread_name = title.into();
        for (panel, included, excluded) in [(SESSION, "Parked", "Done"), (HOST, "Done", "Parked")] {
            let view = dashboard::render(&rows, panel, selected, 112, 54, color_theme());
            let line = view.lines().find(|l| l.contains("working...")).unwrap();
            assert!(
                line.contains(title) && line.starts_with("\x1b[7m"),
                "{line}"
            );
            let other = view.lines().find(|l| l.contains(included)).unwrap();
            assert!(!other.contains("\x1b[7m"), "{other}");
            assert!(!view.contains(excluded), "{view}");
            assert_eq!(plain(line).find("working..."), plain(other).find(included));
        }
    }
    let empty = dashboard::render(&rows, Panel::Host("absent"), None, 50, 54, Theme::default());
    assert!(empty.contains("No threads") && !empty.contains("Callback"));
}

#[test]
fn waiting_rows_keep_the_decision_visible_after_other_activity() {
    let mut summary = callback(Status::WaitingForYou);
    summary.pending_request = Some(approval("turn2", RequestId::Number(7.into())));
    for (kind, label) in [
        (RequestKind::Question, "Question"),
        (RequestKind::Approval, "Approval"),
    ] {
        summary.pending_request.as_mut().unwrap().kind = kind;
        for panel in [SESSION, HOST] {
            for (now, age) in [
                (41, "0s ago"),
                (54, "12s ago"),
                (162, "2m ago"),
                (3_642, "1h ago"),
            ] {
                let view = dashboard::render(
                    std::slice::from_ref(&summary),
                    panel,
                    None,
                    40,
                    now,
                    Theme::default(),
                );
                for detail in [
                    label,
                    "Start the test database?",
                    "Callback test failed",
                    age,
                ] {
                    assert!(view.contains(detail), "missing {detail:?} in {view}");
                }
            }
        }
    }
    summary.activity_at = None;
    assert!(!dashboard::render(&[summary], HOST, None, 42, 54, Theme::default()).contains("ago"));
}

#[test]
fn stopped_repairs_keep_the_reason_check_and_failure_on_both_dashboard_rows() {
    let mut summary = callback(Status::WaitingForYou);
    summary.activity =
        Some("Turn allowance exhausted\nFailed · expired callback\nHTTP 403 instead of 200".into());
    for panel in [SESSION, HOST] {
        for width in [32, 80] {
            let frame = dashboard::render(
                std::slice::from_ref(&summary),
                panel,
                None,
                width,
                54,
                Theme::default(),
            );
            for detail in [
                "Turn allowance exhausted",
                "Failed · expired callback",
                "HTTP 403 instead of 200",
            ] {
                assert!(frame.contains(detail), "{frame}");
            }
        }
    }
}

#[test]
fn rows_fit_terminal_cells_and_provider_text_cannot_emit_terminal_commands() {
    let mut thread = callback(Status::WaitingForYou);
    thread.thread_name = "修復 e\u{301} 👩‍💻 callback retries for all sessions".into();
    thread.activity = Some("First\nsecond\tbell\x07\x1b[2J".into());
    for width in 0..=120 {
        let frame = dashboard::render(
            std::slice::from_ref(&thread),
            SESSION,
            Some(("devbox", "t1")),
            width,
            54,
            color_theme(),
        );
        for line in plain(&frame).lines() {
            assert!(line.width() <= width, "{width} cells: {line:?}");
        }
        if width >= 24 {
            assert!(
                frame.contains("修復") && frame.contains("* Waiting for you"),
                "{frame}"
            );
        }
    }
}

fn agent(text: &str) -> Entry {
    Entry::Agent(text.into())
}

#[test]
fn saved_and_queued_inputs_keep_their_labels_and_the_right_send_hint() {
    let summary = callback(Status::Parked);
    let entries = [
        Entry::Labeled("Queued".into(), "A follow-up from the user".into()),
        Entry::Draft("Inspect the callback".into()),
    ];
    let view = ThreadView::default().render(&summary, &entries, 50, 20, Theme::default(), &[]);
    let text = plain(&view.lines.join("\n"));
    let lines: Vec<_> = text.lines().map(str::trim).collect();
    assert!(
        lines
            .windows(2)
            .any(|w| w == ["Queued", "A follow-up from the user"])
    );
    assert!(
        lines
            .windows(2)
            .any(|w| w == ["Parked draft", "Inspect the callback"])
    );
    assert!(text.contains("Enter send draft"));
}

fn tool(summary: &str, output: &str) -> Entry {
    Entry::Tool {
        summary: summary.into(),
        output: output.into(),
    }
}

fn filler(n: usize) -> Vec<Entry> {
    (0..n)
        .map(|i| agent(&format!("Background line {i:02}")))
        .collect()
}

#[test]
fn reader_uses_the_same_status_and_viewing_client_theme_in_both_widths() {
    let entries = [
        Entry::User("Handle expired links.".into()),
        agent("I’ll trace the callback."),
    ];
    let view = ThreadView::default();
    for width in [36, 112] {
        for (status, expected) in STATUSES {
            let summary = callback(status);
            let mono = view.render(&summary, &entries, width, 22, Theme::default(), &[]);
            let color = view.render(&summary, &entries, width, 22, color_theme(), &[]);
            let text = plain(&mono.lines.join("\n"));
            assert_eq!(plain(&color.lines.join("\n")), text);
            let heading = text.lines().find(|line| !line.trim().is_empty()).unwrap();
            assert!(heading.trim_end().ends_with("devbox"));
            assert_eq!(heading.contains("/ oauth"), width >= 64);
            for label in [
                "OAuth callback",
                "devbox",
                expected,
                "You",
                "Codex",
                "Handle expired links.",
                "I’ll trace the callback.",
                "›",
            ] {
                assert!(text.contains(label), "{text}");
            }
            assert!(color.lines.iter().any(|l| l.contains(&format!(
                "{}OAuth callback",
                color_theme().active_label.bold()
            ))));
            assert!(
                color
                    .lines
                    .iter()
                    .any(|l| l.contains(&format!("{}›", color_theme().prompt.bold())))
            );
            assert!(
                color
                    .lines
                    .iter()
                    .any(|l| l.trim_start() == "I’ll trace the callback.")
            );
            assert_eq!(mono.cursor, None);
        }
    }
}

#[test]
fn opening_matches_the_original_request_before_a_result_or_later_updates() {
    let mut summary = callback(Status::WaitingForYou);
    let id = Uuid::from_u128(9);
    summary.result_id = Some(id);
    let open = approval("turn2", RequestId::Number(7.into()));
    let mut old_turn = approval("turn1", RequestId::Number(7.into()));
    old_turn.text = "Stale turn".into();
    let mut string_id = approval("turn2", RequestId::Text("7".into()));
    string_id.text = "Different JSON ID".into();
    let mut entries = vec![Entry::Result {
        id,
        text: "Previous submission".into(),
        findings: vec![],
    }];
    entries.extend(filler(20));
    entries.push(Entry::Request(open.clone()));
    entries.push(agent("Waiting on the current numeric request."));
    entries.extend(filler(5));
    entries.push(Entry::Request(old_turn));
    entries.push(Entry::Request(string_id));
    entries.extend(filler(25));
    summary.pending_request = Some(open);
    let mut view = ThreadView::default();
    let frame = view.render(&summary, &entries, 44, 15, Theme::default(), &[]);
    let text = frame.lines.join("\n");
    for item in [
        "Permission requested on devbox",
        "Start the test database?",
        "1 Allow once",
        "2 Decline",
    ] {
        assert!(text.contains(item), "{text}");
    }
    assert!(
        text.contains("Waiting on the current numeric request."),
        "{text}"
    );
    assert!(!text.contains("[Accept]") && !text.contains("line 24"));
    assert!(
        matches!(&frame.anchor, Anchor::Request(r) if r.turn_id == "turn2" && r.id == RequestId::Number(7.into()))
    );
    assert_eq!(frame.cursor, None);
    view.scroll_by(&frame, isize::MAX);
    let scrolled = view.render(&summary, &entries, 44, 15, Theme::default(), &[]);
    assert!(matches!(scrolled.anchor, Anchor::Offscreen));
    view.focus_attention();
    assert_eq!(
        view.render(&summary, &entries, 44, 15, Theme::default(), &[])
            .lines,
        frame.lines
    );
}

#[test]
fn review_opens_the_current_version_and_an_accepted_or_intermediate_turn_follows_the_tail() {
    let id = Uuid::from_u128(9);
    let mut summary = callback(Status::ReadyForReview);
    summary.result_id = Some(id);
    let mut entries = vec![Entry::Result {
        id: Uuid::from_u128(8),
        text: "Obsolete result".into(),
        findings: vec![],
    }];
    entries.extend(filler(30));
    entries.push(Entry::Result {
        id,
        text: "All 4 callback tests passed.".into(),
        findings: vec![],
    });
    entries.extend(filler(20));
    let view = ThreadView::default();
    let frame = view.render(&summary, &entries, 40, 14, Theme::default(), &[]);
    let text = frame.lines.join("\n");
    assert!(
        text.contains("All 4 callback tests passed.") && text.contains("[Accept]"),
        "{text}"
    );
    assert!(!text.contains("Obsolete result") && !text.contains("line 19"));
    assert!(matches!(frame.anchor, Anchor::Review(version) if version == id));
    for status in [Status::Done, Status::TurnFinished] {
        summary.status = status;
        let frame = view.render(&summary, &entries, 40, 14, Theme::default(), &[]);
        assert!(matches!(frame.anchor, Anchor::Latest));
        assert!(frame.lines.join("\n").contains("Background line 19"));
        assert!(!frame.lines.join("\n").contains("[Accept]"));
    }
}

#[test]
fn edits_an_inline_answer_without_losing_the_transcript_or_request_id() {
    let mut summary = callback(Status::WaitingForYou);
    summary.pending_request = Some(PendingRequest {
        kind: RequestKind::Question,
        turn_id: "turn3".into(),
        id: RequestId::Text("7".into()),
        text: "Which suite?".into(),
        approval_choices: Default::default(),
    });
    // The summary can arrive before the transcript entry for the request.
    let entries = [agent("I can run either suite.")];
    let mut view = ThreadView::default();
    view.draft = Some("callback ✓".into());
    let frame = view.render(&summary, &entries, 38, 17, color_theme(), &[]);
    let text = plain(&frame.lines.join("\n"));
    assert!(
        text.contains("Which suite?")
            && text.contains("I can run either suite.")
            && text.contains("Enter send"),
        "{text}"
    );
    assert!(
        matches!(frame.anchor, Anchor::Request(r) if r.turn_id == "turn3" && r.id == RequestId::Text("7".into()))
    );
    let (row, col) = frame.cursor.unwrap();
    assert_eq!(plain(&frame.lines[row]).trim_end(), " › callback ✓");
    assert_eq!(col, " › callback ✓".width());
    assert!(!text.contains("Allow once"));
}

#[test]
fn a_resolved_permission_shows_the_decision_before_the_next_reply() {
    let summary = callback(Status::TurnFinished);
    let request = approval("turn", RequestId::Text("run".into()));
    let entries = [
        Entry::Request(request),
        Entry::Notice("You declined this request.".into()),
        agent("I skipped the test run."),
    ];
    for width in [40, 90] {
        let frame =
            ThreadView::default().render(&summary, &entries, width, 24, Theme::default(), &[]);
        let text = plain(&frame.lines.join("\n"));
        let (before, after) = text.split_once("You declined this request.").unwrap();
        assert!(before.contains("Start the test database?"));
        assert!(after.contains("I skipped the test run."));
        assert!(!text.contains("1 Allow once"));
        assert!(matches!(frame.anchor, Anchor::Latest));
    }
}

#[test]
fn failure_and_interruption_keep_the_partial_reply_and_outcome_in_order() {
    for (status, outcome) in [
        (Status::Failed, Entry::Failed("Provider exited".into())),
        (
            Status::Interrupted,
            Entry::Interrupted("Stopped by user".into()),
        ),
    ] {
        let summary = callback(status);
        let entries = [
            Entry::User("Trace this".into()),
            agent("Partial reply…"),
            outcome,
        ];
        let frame = ThreadView::default().render(&summary, &entries, 40, 18, Theme::default(), &[]);
        let text = frame.lines.join("\n");
        let reason = if status == Status::Failed {
            "Provider exited"
        } else {
            "Stopped by user"
        };
        let plain = plain(&text);
        assert_eq!(
            plain.lines().filter(|l| l.trim() == status.label()).count(),
            1
        );
        let outcome = format!("{}\n", status.label());
        assert!(
            plain
                .split_once(&outcome)
                .unwrap()
                .1
                .trim_start()
                .starts_with(reason)
        );
        assert!(text.find("Trace this").unwrap() < text.find("Partial reply…").unwrap());
        assert!(
            text.find("Partial reply…").unwrap() < text.find(reason).unwrap(),
            "{text}"
        );
    }
}

#[test]
fn legacy_shell_activity_stays_in_expanded_details() {
    let mut summary = callback(Status::Working);
    let command = "/usr/bin/zsh -lc 'echo marker\nmore' (completed)";
    summary.activity = Some(command.into());
    let entries = [tool(command, ""), agent("The answer.")];
    let mut view = ThreadView::default();
    let render = |v: &ThreadView| {
        v.render(&summary, &entries, 80, 25, Theme::default(), &[])
            .lines
            .join("\n")
    };
    let collapsed = render(&view);
    assert!(collapsed.contains("Shell command (completed)"));
    assert!(collapsed.contains("The answer."));
    assert!(!collapsed.contains("marker"));
    view.toggle_tools(0);
    assert_eq!(render(&view).matches("marker").count(), 1);
}

#[test]
fn only_consecutive_tools_collapse_and_each_group_expands_independently() {
    let summary = callback(Status::Working);
    let entries = [
        tool("Edited handler", "diff for handler"),
        tool("Ran callback tests", "4 passed"),
        agent("Now the full suite."),
        tool("Ran sign-in suite", "12 passed"),
    ];
    let mut view = ThreadView::default();
    let render = |v: &ThreadView| {
        v.render(&summary, &entries, 46, 25, Theme::default(), &[])
            .lines
            .join("\n")
    };
    let collapsed = render(&view);
    assert!(
        collapsed.contains("▸ 2 actions")
            && collapsed.contains("▸ 1 action")
            && collapsed.contains("Ran callback tests"),
        "{collapsed}"
    );
    assert!(!collapsed.contains("4 passed") && !collapsed.contains("12 passed"));
    let first = view
        .render(&summary, &entries, 46, 25, Theme::default(), &[])
        .nearest_tools(&entries);
    assert_eq!(first, Some(0));
    view.toggle_tools(first.unwrap());
    let opened = render(&view);
    assert!(
        opened.contains("│   Edited handler")
            && opened.contains("diff for handler")
            && opened.contains("4 passed")
            && !opened.contains("12 passed")
    );
    view.toggle_tools(3);
    assert!(render(&view).contains("12 passed"));
    view.toggle_tools(0);
    assert!(!render(&view).contains("diff for handler"));
}

#[test]
fn scrolled_transcript_stays_put_while_a_stream_grows_then_resumes_following() {
    let summary = callback(Status::Working);
    let mut entries = filler(40);
    let mut view = ThreadView::default();
    let render =
        |v: &ThreadView, log: &[Entry]| v.render(&summary, log, 40, 12, Theme::default(), &[]);
    let live = render(&view, &entries);
    assert!(live.lines.join("\n").contains("line 39"));
    view.scroll_by(&live, -12);
    let earlier = render(&view, &entries).lines;
    assert!(!earlier.join("\n").contains("line 39"));
    if let Some(Entry::Agent(text)) = entries.last_mut() {
        text.push_str("\nStreamed continuation");
    }
    entries.push(agent("A later turn"));
    let frozen = render(&view, &entries);
    assert_eq!(frozen.lines, earlier);
    view.scroll_by(&frozen, isize::MAX);
    let tail = render(&view, &entries).lines.join("\n");
    assert!(
        tail.contains("Streamed continuation") && tail.contains("A later turn"),
        "{tail}"
    );
}

#[test]
fn readings_belong_to_the_displayed_thread_in_reader_and_composer() {
    let mut first = callback(Status::Working);
    let mut second = callback(Status::Working);
    second.thread_id = "t2".into();
    second.readings = Readings {
        model: Some("local-chat".into()),
        ..Default::default()
    };
    let entries = [agent("Checking the callback.")];
    for width in [36, 112] {
        let mut view = ThreadView::default();
        for draft in [None, Some("Run again".into())] {
            view.draft = draft;
            first.readings.context_used = Some(32_000);
            let render = |s: &ThreadSummary| {
                view.render(s, &entries, width, 17, Theme::default(), &[])
                    .lines
                    .join("\n")
            };
            let one = render(&first);
            for field in ["gpt-5.4", "high effort", "32k / 128k", "25% used"] {
                assert!(one.contains(field), "{one}");
            }
            let two = render(&second);
            assert!(
                two.contains("local-chat") && two.contains("effort —") && two.contains("context —"),
                "{two}"
            );
            assert!(!two.contains("25%") && !two.contains("gpt-5.4"));
            first.readings.context_used = Some(16_000);
            assert!(render(&first).contains("12.5% used"));
        }
    }
}

#[test]
fn partial_readings_preserve_zero_units_and_an_explicit_provider_percentage() {
    let mut s = callback(Status::Working);
    for (used, limit, pct, expected, expected_pct) in [
        (Some(0), Some(128_000), None, "0 / 128k", Some("0% used")),
        (Some(14_000), None, None, "14k tokens used", None),
        (None, Some(128_000), None, "128k token limit", None),
        (Some(3), Some(0), None, "3 / 0", None),
        (None, None, Some(0.0), "context —", Some("0% used")),
        (
            Some(32_000),
            Some(128_000),
            Some(91.5),
            "32k / 128k",
            Some("91.5% used"),
        ),
    ] {
        s.readings.context_used = used;
        s.readings.context_limit = limit;
        s.readings.context_percent = pct;
        let text = ThreadView::default()
            .render(&s, &[], 80, 12, Theme::default(), &[])
            .lines
            .join("\n");
        assert!(text.contains(expected), "{text}");
        if let Some(pct) = expected_pct {
            assert!(text.contains(pct), "{text}");
        } else {
            assert!(!text.contains('%'), "{text}");
        }
    }
}

#[test]
fn tiny_and_resized_panes_keep_every_grapheme_and_cursor_within_the_frame() {
    let mut s = callback(Status::Working);
    s.thread_name = "لالا · 修復 e\u{301} 👩‍💻".into();
    s.session_name = "oauth\x1b[2J".into();
    s.provider = Some("Codex\x07".into());
    let entries = [
        Entry::User("Read\n\n  two\tpaths".into()),
        tool("read ✓", "一二\n\x1b[2J"),
        agent("I’ll keep 👩‍💻 and e\u{301} together."),
    ];
    let mut view = ThreadView::default();
    view.toggle_tools(1);
    view.draft = Some("  résumé\n承認 👩‍💻 e\u{301}\n".into());
    for width in 0..=96 {
        for height in [0, 1, 2, 4, 8, 17, 24] {
            let frame = view.render(&s, &entries, width, height, color_theme(), &[]);
            assert_eq!(frame.lines.len(), if width == 0 { 0 } else { height });
            for line in &frame.lines {
                let line = plain(line);
                assert!(line.width() <= width, "{width}×{height}: {line:?}");
            }
            if width > 0 && height > 0 {
                let (row, col) = frame.cursor.unwrap();
                assert!(
                    row < height && col < width,
                    "{width}×{height}: ({row},{col})"
                );
            } else {
                assert_eq!(frame.cursor, None);
            }
        }
    }
}

#[test]
fn wrapping_a_draft_keeps_typed_spaces_and_the_insertion_cursor() {
    let s = callback(Status::TurnFinished);
    let mut view = ThreadView::default();
    for (draft, last_line, col) in [
        ("aaaaaaa   ", "  ", 2),
        ("界界界界", "", 0),
        ("👩‍💻\n  e\u{301} ", "  e\u{301} ", 4),
    ] {
        view.draft = Some(draft.into());
        let frame = view.render(&s, &[], 10, 32, Theme::default(), &[]);
        let (row, column) = frame.cursor.unwrap();
        let line = plain(&frame.lines[row]);
        assert_eq!(column, col, "{draft:?}");
        assert!(
            line.starts_with(last_line) && line.trim_end() == last_line.trim_end(),
            "{draft:?}: {line:?}"
        );
    }
}

#[test]
fn scrolling_back_keeps_the_same_entry_when_tool_details_above_it_reflow() {
    let s = callback(Status::Working);
    let mut entries = vec![tool(
        "Read test log",
        &"a long line of test output\n".repeat(8),
    )];
    entries.extend(filler(50));
    let mut view = ThreadView::default();
    let frame = view.render(&s, &entries, 60, 14, Theme::default(), &[]);
    view.scroll_by(&frame, -45);
    let before = view.render(&s, &entries, 60, 14, Theme::default(), &[]);
    let first_visible = before
        .lines
        .iter()
        .find(|line| line.contains("Background line"))
        .unwrap();
    view.toggle_tools(0);
    let resized = view.render(&s, &entries, 34, 15, color_theme(), &[]);
    assert_eq!(
        resized
            .lines
            .iter()
            .find(|line| line.contains("Background line")),
        Some(first_visible)
    );
}

#[test]
fn long_drafts_leave_the_readings_and_latest_reply_on_screen() {
    let s = callback(Status::Working);
    let entries = [agent("Latest reply")];
    let mut view = ThreadView::default();
    view.draft = Some(format!("{}last line", "One more paragraph.\n".repeat(100)));
    let frame = view.render(&s, &entries, 38, 15, color_theme(), &[]);
    let (row, col) = frame.cursor.unwrap();
    assert_eq!(plain(&frame.lines[row]).trim_end(), " last line");
    assert_eq!(col, " last line".width());
    let screen = plain(&frame.lines.join("\n"));
    for item in ["Latest reply", "high effort", "25% used", "last line"] {
        assert!(screen.contains(item), "{screen}");
    }
}

#[test]
fn a_real_lifecycle_summary_keeps_failed_checks_distinct_from_provider_failure() {
    use model::{State, ThreadContext};
    use serde_json::json;
    let mut state = State::new(
        "devbox/t1".into(),
        None,
        ThreadContext {
            session_host: "buildbox".into(),
            session_id: "s1".into(),
            session_name: "oauth".into(),
            thread_name: "Callback".into(),
            directory: "/workspace".into(),
        },
    );
    for event in [
        json!({"event":"started","provider":"Codex"}),
        json!({"event":"text_delta","text":"I traced it as far as"}),
        json!({"event":"activity","text":"Callback test failed"}),
    ] {
        state
            .apply("turn1", serde_json::from_value(event).unwrap())
            .unwrap();
    }
    let working = state.summary();
    let now = working.activity_at.unwrap() + 12;
    let log = [agent(&state.turns[0].reply)];
    let reader = ThreadView::default().render(&working, &log, 40, 16, Theme::default(), &[]);
    assert!(reader.lines.join("\n").contains("Callback test failed"));
    for panel in [SESSION, HOST] {
        let rows = dashboard::render(
            std::slice::from_ref(&working),
            panel,
            None,
            90,
            now,
            Theme::default(),
        );
        assert!(
            rows.contains("working...")
                && rows.contains("Callback test failed")
                && rows.contains("12s ago"),
            "{rows}"
        );
    }
    state
        .apply(
            "turn1",
            serde_json::from_value(json!({"event":"failed","error":"process exited"})).unwrap(),
        )
        .unwrap();
    let failed = state.summary();
    let entries = [agent(&state.turns[0].reply)];
    let text = ThreadView::default()
        .render(&failed, &entries, 38, 16, Theme::default(), &[])
        .lines
        .join("\n");
    assert!(
        text.contains("Failed")
            && text.contains("I traced it as far as")
            && text.contains("process exited"),
        "{text}"
    );
}

#[test]
fn a_small_split_keeps_occupied_tokens_and_the_window_limit_labeled() {
    let s = callback(Status::Working);
    let view = ThreadView::default();
    for width in [20, 24] {
        let frame = view.render(&s, &[], width, 20, Theme::default(), &[]);
        let text = frame.lines.join("\n");
        for field in ["32k tokens used", "128k token limit", "25% used"] {
            assert!(text.contains(field), "{text}");
        }
    }
}

#[test]
fn harness_preview() {
    let mut s = callback(Status::ReadyForReview);
    let id = Uuid::from_u128(42);
    s.result_id = Some(id);
    s.activity = Some("All 4 callback tests passed.".into());
    let entries = [
        Entry::User("Handle expired sign-in links.".into()),
        agent("I’ll trace the callback, then test the expired-link case."),
        tool("Edited handler", "src/callback.rs"),
        tool("Edited tests", "tests/callback.rs"),
        tool("Ran callback tests", "4 passed"),
        agent("Expired links now offer a fresh sign-in link."),
        Entry::Result {
            id,
            text: "All 4 callback tests passed.".into(),
            findings: vec![],
        },
    ];
    let selected = Some(("devbox", "t1"));
    let dashboard = dashboard::render(
        std::slice::from_ref(&s),
        SESSION,
        selected,
        96,
        54,
        Theme::default(),
    );
    let screen = ThreadView::default().render(&s, &entries, 40, 24, color_theme(), &[]);
    let transcript = plain(&screen.lines.join("\n"));
    let mut remaining = transcript.as_str();
    for part in [
        "You",
        "Handle expired sign-in links.",
        "Codex",
        "▸ 3 actions",
        "Expired links",
        "Result",
        "All 4 callback tests passed.",
        "[Accept]",
        "›",
        "gpt-5.4",
        "25% used",
    ] {
        remaining = remaining
            .split_once(part)
            .unwrap_or_else(|| panic!("missing {part:?} in {transcript}"))
            .1;
    }
    println!("{dashboard}\n\n{}", screen.lines.join("\n"));
}

#[test]
fn dashboard_columns_match_across_session_groups_and_pane_widths() {
    let mut first = callback(Status::Working);
    first.session_name = "orbmux".into();
    first.execution_host = first.session_host.clone();
    first.thread_name = "Session indexing".into();
    first.activity = None;
    first.activity_at = None;
    let mut second = first.clone();
    second.session_host = "devbox".into();
    second.execution_host = "devbox".into();
    second.session_name = "oauth".into();
    second.thread_name = "Retry token expiry".into();
    second.status = Status::WaitingForYou;
    let rows = [first, second];
    for width in [48, 94] {
        let mut tabs = Vec::new();
        for s in &rows {
            let scope = Panel::Session {
                host: &s.session_host,
                id: &s.session_id,
            };
            let (lines, selection) = dashboard::panel_rows(
                scope.threads(&rows).zip(0..),
                scope,
                Some((&s.execution_host, &s.thread_id)),
                width,
                0,
                Theme::default(),
                |_| None,
            );
            assert_eq!(
                plain(&lines[0]),
                format!("{} / {}", s.session_host, s.session_name)
            );
            assert_eq!(selection, Some(1..2));
            let row = plain(&lines[1]);
            assert_eq!(row.width(), width);
            assert!(
                row.trim_start()
                    .starts_with(&format!("[0] {}", s.thread_name))
            );
            let provider = row.find("Codex").unwrap();
            let status = row.find(s.status.label()).unwrap();
            assert!(provider < status);
            tabs.push((provider, status));
        }
        assert_eq!(tabs[0], tabs[1]);
    }
}

#[test]
fn conversation_places_the_banded_prompt_and_context_meter_under_the_exchange() {
    let s = callback(Status::Working);
    let entries = [
        Entry::User("Check the callback.".into()),
        agent("Running the tests."),
    ];
    for width in [50, 98] {
        let frame = ThreadView::default().render(&s, &entries, width, 24, color_theme(), &[]);
        let screen = plain(&frame.lines.join("\n"));
        let rows: Vec<_> = screen.lines().map(str::trim).collect();
        assert!(
            rows.windows(2)
                .any(|w| w == ["│ You", "│ Check the callback."])
        );
        let prompt = rows.iter().position(|s| s.starts_with('›')).unwrap();
        assert!(rows[..prompt].contains(&"working..."));
        assert!(rows[prompt - 1].chars().all(|c| c == '─'));
        assert_eq!(rows[prompt + 1], rows[prompt - 1]);
        let model = rows.iter().position(|r| r.contains("gpt-5.4")).unwrap();
        let context = rows
            .iter()
            .position(|r| r.contains("━━──── context 32k / 128k (25% used)"))
            .unwrap();
        assert!(model > prompt);
        assert_eq!(context, model + usize::from(width == 50));
    }
}

#[test]
fn chooser_selection_and_name_cursor_fit_the_available_cells() {
    let choices: Vec<_> = ["infra", "Orbmux", "New workspace…"]
        .map(String::from)
        .into();
    for w in [8, 24, 50] {
        let rows = layout::chooser(
            &["Workspaces".into()],
            &choices,
            2,
            &[],
            &["Enter switch"],
            (w, 4),
            color_theme(),
        );
        let selected = rows
            .iter()
            .find(|row| plain(row).starts_with("› "))
            .unwrap();
        assert!(plain(selected).starts_with("› New"));
        assert_eq!(plain(selected).width(), w);
        let (rows, cursor) = layout::name_form(
            "New workspace…",
            "Workspace name",
            "billing 界",
            "Enter create",
            w,
            8,
            color_theme(),
        );
        let (row, col) = cursor.unwrap();
        assert!(row < rows.len() && col < w);
        let input = plain(&rows[row]);
        assert_eq!(input.trim_end().width(), col);
        assert!(input.trim_end().ends_with('界'));
    }
}

#[test]
fn command_approvals_show_the_operation_and_retain_unfamiliar_permission_fields() {
    let mut s = callback(Status::WaitingForYou);
    let mut request = approval("turn", RequestId::Number(1.into()));
    let mut details = serde_json::json!({"itemId":"internal-ref","reason":"Check sign-in","command":"cargo test","cwd":"/work"});
    for extended in [false, true] {
        if extended {
            details["additionalPermissions"] = serde_json::json!({"network":true});
        }
        request.text = format!(
            "Allow this command?\n{}",
            serde_json::to_string_pretty(&details).unwrap()
        );
        s.pending_request = Some(request.clone());
        let frame = ThreadView::default().render(&s, &[], 90, 28, color_theme(), &[]);
        let screen = plain(&frame.lines.join("\n"));
        for field in [
            "Check sign-in",
            "cargo test",
            "/work",
            "1 Allow once",
            "2 Decline",
        ] {
            assert!(screen.contains(field), "{screen}");
        }
        assert_eq!(screen.contains("internal-ref"), extended);
        assert_eq!(screen.contains("additionalPermissions"), extended);
    }
}
