use std::fs;

use pandra_protocol::{LogEvent, SessionId, SessionState, Timestamp};
use pandra_test_support::{PROMPT_ACK, Scenario, Step};
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::KeyCode;
use ratatui::style::Color;
use serde_json::json;

use crate::screen::Screen;
use crate::screens::log::{
    Framed, Inbox, LOG_KEPT_BYTES, LOG_KEPT_LINES, LineKind, LogLine, LogTab, Shown,
    Step as LogStep, deliver, frame,
};
use crate::screens::sessions::Named;
use crate::sections::Section;
use crate::style::Coloring;
use crate::testing::{PATIENCE, Sandbox, focus_panel, idle, key, lines, main_lines, wait_until};

/// A session's row as its panel names it.
fn named() -> Named {
    let id: SessionId =
        serde_json::from_value(json!("5e9f2c6d1fbc4a9498ac058c8702f7b6")).expect("an ID");
    let updated: Timestamp = serde_json::from_value(json!("2026-11-29T10:00:00Z")).expect("a time");
    Named {
        id,
        title: id.short(),
        agent: "plain".to_owned(),
        agent_name: "plain".to_owned(),
        workspace: "/w".to_owned(),
        status: SessionState::Idle,
        updated,
        harness: pandra_protocol::HarnessKind::ClaudeCode,
        last_run: None,
        ago: "0s".to_owned(),
    }
}

/// An entry of the log: `fields` of its activity, with `seq`.
fn activity(seq: u64, fields: serde_json::Value) -> LogEvent {
    let mut value = fields;
    value["seq"] = json!(seq);
    LogEvent::Activity(serde_json::from_value(value).expect("an activity"))
}

/// An agent's message `text` at `seq`.
fn message(seq: u64, text: &str) -> LogEvent {
    activity(seq, json!({"update": "agent_message", "text": text}))
}

/// A run's header, ended as `outcome` when it has one, costing `cost`.
fn run(outcome: Option<&str>, cost: Option<f64>, mode: &str) -> LogEvent {
    LogEvent::Run(
        serde_json::from_value(json!({
            "run_id": "0123456789abcdef0123456789abcdef",
            "mode": mode,
            "started_at": "2026-11-29T10:00:00Z",
            "ended_at": null,
            "outcome": outcome,
            "usage": {"input_tokens": null, "output_tokens": null, "cached_input_tokens": null, "cost_usd": cost},
        }))
        .expect("a run"),
    )
}

/// A tab with `events` pushed as a stream framed them for it.
fn tab_of(events: &[LogEvent]) -> LogTab {
    let mut tab = LogTab::new(named());
    push(&mut tab, events);
    tab
}

/// Pushes `events` into `tab`, framed against what it shows.
fn push(tab: &mut LogTab, events: &[LogEvent]) {
    for event in events {
        let shown = tab.shown.clone();
        if let Some(framed) = frame(event, &shown) {
            tab.push(framed);
        }
    }
}

/// `tab` drawn on `width` by `height`.
fn drawn(tab: &LogTab, width: u16, height: u16, coloring: Coloring) -> Buffer {
    crate::testing::render_screen(tab, width, height, coloring)
}

#[test]
fn a_restart_keeps_a_calls_completion() {
    let call = |status: &str| {
        activity(
            5,
            json!({"update": "tool_call", "title": "Read", "status": status}),
        )
    };
    let mut tab = tab_of(&[call("in_progress")]);
    push(&mut tab, &[call("completed")]);
    let texts: Vec<&str> = tab.lines.iter().map(|line| line.text.as_str()).collect();
    assert_eq!(texts, ["… Read", "✓ Read"]);
    // Started again once more: nothing new.
    push(&mut tab, &[call("completed")]);
    assert_eq!(tab.lines.len(), 2);
}

#[test]
fn a_restart_past_the_byte_bound_keeps_the_newest() {
    let big = |seq: u64| message(seq, &format!("{seq} {}", "x".repeat(1 << 20)));
    // Nine entries of 1 MiB pass the 8 MiB bound.
    let events: Vec<LogEvent> = (1..=9).map(big).collect();
    let mut tab = tab_of(&events);
    let kept_before: Vec<String> = tab.lines.iter().map(|line| line.text.clone()).collect();
    assert!(kept_before.len() < 9, "the bound dropped the oldest");
    push(&mut tab, &events);
    let kept_after: Vec<String> = tab.lines.iter().map(|line| line.text.clone()).collect();
    assert_eq!(kept_after, kept_before);
}

#[test]
fn a_narrow_pane_wraps_the_last_line() {
    let words = "word ".repeat(40);
    // A log longer than the pane, its last entry wrapped.
    let mut events: Vec<LogEvent> = (1..=30).map(|seq| message(seq, "short")).collect();
    events.push(message(31, words.trim_end()));
    let tab = tab_of(&events);
    let shown = lines(&drawn(&tab, 52, 22, Coloring::Off));
    let rows: Vec<&String> = shown.iter().filter(|row| !row.is_empty()).collect();
    assert_eq!(
        rows.last().map(|row| row.trim_end()),
        Some("       word word word word")
    );
    assert!(
        shown[21].ends_with("word"),
        "the last row is its end: {shown:#?}"
    );
    let first = shown
        .iter()
        .position(|row| row.starts_with("   #31 word"))
        .expect("the entry");
    for row in &shown[first + 1..] {
        assert!(row.starts_with("       word"), "{shown:#?}");
    }
}

#[test]
fn a_runs_header_is_a_rule_across_the_pane() {
    let tab = tab_of(&[run(Some("completed"), Some(0.0123), "tui")]);
    let buffer = drawn(&tab, 100, 4, Coloring::On);
    let shown = lines(&buffer);
    assert_eq!(
        shown[0],
        format!(
            "── run 01234567  2026-11-29T10:00:00Z  tui  completed  $0.0123 {}",
            "─".repeat(100 - 63)
        )
    );
    let at = shown[0].find("completed").expect("the outcome");
    let column = u16::try_from(shown[0][..at].chars().count()).expect("a column");
    assert_eq!(buffer[(column, 0)].fg, Color::Green);
}

#[test]
fn a_run_header_with_cost_charges_only_its_length_to_the_byte_bound() {
    let header_event = run(Some("completed"), Some(0.0123), "headless");
    let expected = "run 01234567  2026-11-29T10:00:00Z  headless  completed  $0.0123";
    let tab = tab_of(&[
        header_event,
        message(1, &"x".repeat(LOG_KEPT_BYTES - expected.len())),
    ]);
    assert_eq!(
        tab.lines.len(),
        2,
        "header must not be evicted at the exact byte bound"
    );
    assert_eq!(tab.lines[0].text, expected);
}

#[test]
fn a_multiline_plan_entry_keeps_console_continuation_indent() {
    let plan_event = activity(
        1,
        json!({
            "update": "plan",
            "entries": [
                {"content": "done step", "priority": "medium", "status": "completed"},
                {"content": "first line\nsecond line", "priority": "high", "status": "in_progress"},
            ]
        }),
    );
    let tab = tab_of(&[plan_event]);
    let shown = lines(&drawn(&tab, 50, 2, Coloring::Off));
    assert_eq!(
        shown,
        [
            "    #1 Plan: 1 of 2 done; now: first line",
            "       second line",
        ]
    );
}

#[test]
fn a_narrow_pane_continues_a_runs_header() {
    let tab = tab_of(&[run(Some("completed"), Some(1.5), "headless")]);
    let shown = lines(&drawn(&tab, 38, 4, Coloring::Off));
    assert_eq!(
        shown[..3],
        [
            "── run 01234567  2026-11-29T10:00:00Z",
            "   headless  completed  $1.5000 ──────",
            "",
        ]
    );
}

#[test]
fn entry_numbers_stand_in_a_column_of_their_own() {
    let tab = tab_of(&[message(9, "nine\nmore"), message(10, "ten\nmore")]);
    let shown = lines(&drawn(&tab, 40, 4, Coloring::Off));
    assert_eq!(
        shown,
        ["    #9 nine", "       more", "   #10 ten", "       more"]
    );
}

#[test]
fn a_calls_mark_is_colored_as_a_state() {
    let call = |seq: u64, status: &str, error: Option<&str>| {
        activity(
            seq,
            json!({"update": "tool_call", "title": "Run", "status": status, "error": error}),
        )
    };
    let tab = tab_of(&[
        call(1, "completed", None),
        call(2, "failed", Some("no such file")),
    ]);
    for (coloring, done, failed) in [
        (Coloring::On, Color::Green, Color::Red),
        (Coloring::Off, Color::Reset, Color::Reset),
    ] {
        let buffer = drawn(&tab, 40, 3, coloring);
        assert_eq!(
            lines(&buffer),
            ["    #1 ✓ Run", "    #2 ✗ Run", "       no such file"]
        );
        assert_eq!(buffer[(7, 0)].fg, done);
        assert_eq!(buffer[(7, 1)].fg, failed);
    }
}

#[test]
fn log_text_is_escaped() {
    let tab = tab_of(&[message(1, "a\u{1b}[2Jb")]);
    let shown = lines(&drawn(&tab, 40, 1, Coloring::Off)).join("\n");
    assert!(shown.contains(r"a\u{1b}[2Jb"), "{shown}");
    assert!(!shown.contains('\u{1b}'));
}

#[test]
fn one_event_of_many_lines_is_bounded_before_it_is_sent() {
    let text: Vec<String> = (0..20_000).map(|line| format!("line {line}")).collect();
    let event = message(1, &text.join("\n"));
    let framed = frame(&event, &Shown::default()).expect("a batch");
    assert_eq!(framed.lines.len(), LOG_KEPT_LINES);
    assert_eq!(
        framed.lines.last().map(|line| line.text.as_str()),
        Some("line 19999")
    );
    let mut tab = LogTab::new(named());
    tab.push(framed);
    drawn(&tab, 40, 10, Coloring::Off);
    tab.handle(key(KeyCode::PageUp));
    let before = lines(&drawn(&tab, 40, 10, Coloring::Off));
    // Started again: the event is not appended again, and the same rows stay in view.
    push(&mut tab, &[event]);
    assert_eq!(tab.lines.len(), LOG_KEPT_LINES);
    assert_eq!(lines(&drawn(&tab, 40, 10, Coloring::Off)), before);
}

#[test]
fn scrolling_stops_following_and_end_brings_it_back() {
    let events: Vec<LogEvent> = (1..=30)
        .map(|seq| message(seq, &format!("entry {seq}")))
        .collect();
    let mut tab = tab_of(&events);
    drawn(&tab, 40, 10, Coloring::Off);
    tab.handle(key(KeyCode::Up));
    let first = lines(&drawn(&tab, 40, 10, Coloring::Off))[0].clone();
    push(&mut tab, &[message(31, "entry 31")]);
    assert_eq!(lines(&drawn(&tab, 40, 10, Coloring::Off))[0], first);
    tab.handle(key(KeyCode::End));
    assert_eq!(
        lines(&drawn(&tab, 40, 10, Coloring::Off))[9],
        "   #31 entry 31"
    );
}

#[test]
fn the_log_tab_keeps_its_bounds() {
    let line = |text: String| LogLine {
        text,
        kind: LineKind::Under,
    };
    let batch = |lines: Vec<LogLine>| Framed {
        seq: None,
        hash: 0,
        run: None,
        lines,
    };
    // `x` up to a byte before the bound, then a 3-byte character across it.
    let mut wide = "x".repeat(LOG_KEPT_BYTES - 1);
    wide.push('€');
    wide.push_str(&"y".repeat(1 << 20));
    let rows: [(&str, Vec<LogLine>, usize); 3] = [
        (
            "5,001 lines",
            (0..5_001).map(|at| line(format!("{at}"))).collect(),
            5_000,
        ),
        (
            "9 lines of 1 MiB",
            (0..9)
                .map(|at| line(format!("{at}{}", "x".repeat((1 << 20) - 8))))
                .collect(),
            8,
        ),
        ("one line of 9 MiB", vec![line(wide)], 1),
    ];
    for (row, lines, kept) in rows {
        let mut tab = LogTab::new(named());
        for one in lines {
            tab.push(batch(vec![one]));
        }
        assert_eq!(tab.lines.len(), kept, "{row}");
        let bytes: usize = tab.lines.iter().map(|line| line.text.len()).sum();
        assert!(bytes <= LOG_KEPT_BYTES, "{row}: {bytes}");
        if row == "5,001 lines" {
            assert_eq!(tab.lines[0].text, "1", "{row}: the first dropped");
        }
        if row == "one line of 9 MiB" {
            assert_eq!(tab.lines[0].text.len(), LOG_KEPT_BYTES - 1, "{row}");
        }
    }
}

/// A run whose harness records the prompt `hi`, then, once the file `go` exists beside it, a
/// second entry, and waits until it is interrupted; and the console on its session's `Log` tab.
fn followed(
    sandbox: &Sandbox,
) -> (
    std::process::Child,
    pandra_test_support::HarnessFixture,
    crate::app::App,
) {
    let mut scenario = Scenario::slow_until_interrupt().with_transcript();
    let acked = scenario
        .steps
        .iter()
        .position(|step| matches!(step, Step::Expect { ack: Some(ack), .. } if ack == PROMPT_ACK))
        .expect("the scenario takes the prompt");
    let path = "${env:CLAUDE_CONFIG_DIR}/projects/pandra/${arg:--session-id|--resume}.jsonl";
    let entry = |text: &str| {
        json!({"type": "user", "timestamp": "${now}", "message": {"role": "user", "content": text}})
            .to_string()
    };
    scenario.steps.splice(
        acked + 1..=acked,
        [
            Step::AppendFile {
                path: path.to_owned(),
                text: entry("hi"),
            },
            Step::WaitFile("go".to_owned()),
            Step::AppendFile {
                path: path.to_owned(),
                text: entry("second"),
            },
        ],
    );
    let harness = sandbox.harness_playing(&scenario);
    let dir = sandbox.project("plain", "");
    let run = sandbox
        .pandra(&dir, &["run", "plain", "--prompt", "hi"])
        .spawn()
        .expect("start the run");
    harness.wait_for(PROMPT_ACK, PATIENCE);
    let mut app = sandbox.app(Coloring::On);
    focus_panel(&mut app, Section::Sessions);
    app.key(key(KeyCode::Char(']')));
    (run, harness, app)
}

#[test]
fn the_log_tab_follows_a_running_session() {
    let sandbox = Sandbox::new();
    let (mut run, harness, mut app) = followed(&sandbox);
    wait_until(&mut app, |shown| shown.contains("#1 > hi"));
    fs::write(harness.path_dir().join("go"), "").expect("let the run go on");
    wait_until(&mut app, |shown| shown.contains("#2 > second"));
    assert!(
        main_lines(&mut app)
            .iter()
            .any(|line| line.contains("#2 > second"))
    );
    let _ = run.kill();
    let _ = run.wait();
}

#[test]
fn leaving_the_tab_ends_its_stream() {
    // Each row: whether the tab took what the stream read before it is left. Left at once, the
    // stream may still read, and its next delivery finds the tab gone; taken, it follows the
    // run, which writes nothing more, until leaving cancels it.
    for (row, drained) in [("left at once", false), ("following", true)] {
        let sandbox = Sandbox::new();
        let (mut run, _harness, mut app) = followed(&sandbox);
        if drained {
            wait_until(&mut app, |shown| shown.contains("#1 > hi"));
        }
        app.key(key(KeyCode::Char('[')));
        // Its thread ends, so nothing runs once the panels' loads are done.
        idle(&mut app);
        assert!(!app.busy(), "{row}");
        let _ = run.kill();
        let _ = run.wait();
    }
}

#[test]
fn the_sessions_status_or_its_last_activity_starts_the_stream_again() {
    let later: Timestamp = serde_json::from_value(json!("2026-11-29T10:05:00Z")).expect("a time");
    let rows = [
        ("the same row", named(), false),
        (
            "another status",
            Named {
                status: SessionState::Active,
                ..named()
            },
            true,
        ),
        (
            "a later activity",
            Named {
                updated: later,
                ..named()
            },
            true,
        ),
    ];
    for (row, refreshed, again) in rows {
        let item = crate::item::Item::Session(refreshed);
        let mut tab = LogTab::new(named());
        let job = tab.reload();
        assert!(job.is_some(), "{row}: the first start");
        // The stream said it started.
        tab.stale.set(false);
        assert!(tab.reload().is_none(), "{row}: no reload of its own");
        // A stream that still follows its run is not replaced.
        assert!(!tab.refreshed(&item), "{row}: while the stream runs");
        // Once it ended, the row's change starts it again.
        let mut tab = LogTab::new(named());
        drop(tab.reload());
        tab.stale.set(false);
        tab.loaded(Ok(Box::new(())));
        assert_eq!(tab.refreshed(&item), again, "{row}");
        assert_eq!(tab.reload().is_some(), again, "{row}");
    }
}

#[test]
fn hashes_stay_within_the_line_bound_when_batches_lose_their_numbered_rows() {
    let mut tab = LogTab::new(named());
    let last = u64::try_from(LOG_KEPT_LINES).expect("a count") + 10;
    for seq in 1..=last {
        tab.push(Framed {
            seq: Some(seq),
            hash: seq,
            run: None,
            lines: vec![LogLine {
                text: "x".to_owned(),
                kind: LineKind::Under,
            }],
        });
    }
    assert_eq!(tab.shown.hashes.len(), LOG_KEPT_LINES);
    assert_eq!(tab.shown.highest, Some(last));
}

#[test]
fn scrolling_moves_by_rows_through_a_tall_entry() {
    // Sixty words of three letters: eight to a row of 33 columns after the number's column.
    let words: Vec<String> = (0..60).map(|word| format!("t{word:02}")).collect();
    let mut tab = tab_of(&[message(1, &words.join(" "))]);
    let first = |tab: &LogTab| lines(&drawn(tab, 40, 3, Coloring::Off))[0].clone();
    // The end: rows 5 to 7 of the entry.
    assert!(
        first(&tab).trim_start().starts_with("t40"),
        "{}",
        first(&tab)
    );
    tab.handle(key(KeyCode::Up));
    assert!(
        first(&tab).trim_start().starts_with("t32"),
        "one row up: {}",
        first(&tab)
    );
    tab.handle(key(KeyCode::Down));
    assert!(
        first(&tab).trim_start().starts_with("t40"),
        "one row down: {}",
        first(&tab)
    );
    tab.handle(key(KeyCode::PageUp));
    assert!(
        first(&tab).trim_start().starts_with("t16"),
        "a page up: {}",
        first(&tab)
    );
    tab.handle(key(KeyCode::Home));
    assert!(
        first(&tab).starts_with("    #1 t00"),
        "the start: {}",
        first(&tab)
    );
}

#[test]
fn a_long_line_is_cut_into_rows_by_characters() {
    let text = format!("{}{}", "x".repeat(100 << 10), "end");
    let tab = tab_of(&[message(1, &text)]);
    let shown = lines(&drawn(&tab, 40, 3, Coloring::Off));
    // 33 characters to a row after the number's column; the last row holds the end.
    assert_eq!(
        shown[2],
        // 102,400 characters of `x` leave one on the last row.
        "       xend"
    );
    assert_eq!(shown[1], format!("       {}", "x".repeat(33)));
}

#[test]
fn a_restart_appends_only_what_is_new() {
    let sandbox = Sandbox::new();
    let (mut run, harness, mut app) = crate::testing::live(&sandbox, 120);
    // The stream read the history, `hi`, before the entries come.
    crate::testing::ticking_until(&mut app, |rows| {
        rows.iter().any(|row| row.ends_with("#1 > hi"))
    });
    fs::write(harness.path_dir().join("go"), "").expect("let the run go on");
    let entry = |rows: &[String], n: usize| {
        rows.iter()
            .filter(|row| row.trim_start().starts_with(&format!("#{n} > entry {n}")))
            .count()
    };
    crate::testing::ticking_until(&mut app, |rows| entry(rows, 121) == 1);
    // The run ends, which changes the session's status and starts the stream again, replaying
    // the last 100 entries, every one of them already shown, and #1 to #21 older than them.
    let status = std::process::Command::new("kill")
        .args(["-INT", &run.id().to_string()])
        .status()
        .expect("interrupt the run");
    assert!(status.success());
    run.wait().expect("the run ends");
    crate::testing::ticking_until(&mut app, |rows| {
        rows.iter().filter(|row| row.starts_with("── run")).count() == 2
    });
    // The restarted stream reads the history to its end, the run having ended.
    crate::testing::idle(&mut app);
    let rows = crate::testing::main_lines_at(&mut app, 160, 200);
    for n in 2..=121 {
        assert_eq!(entry(&rows, n), 1, "#{n}: {rows:#?}");
    }
    let first = rows.iter().filter(|row| row.ends_with("#1 > hi")).count();
    assert_eq!(first, 1, "#1 is still kept, once: {rows:#?}");
}

#[test]
fn a_log_that_reaches_its_read_bound_says_so() {
    let mut sandbox = Sandbox::new();
    sandbox.limits(pandra_ops::OperationLimits {
        log_record_bytes: 66 << 10,
        ..pandra_ops::OperationLimits::default()
    });
    // A finished run whose record holds 200 entries of 1 KiB.
    let mut scenario = Scenario::answer("ok").with_transcript();
    let at = scenario
        .steps
        .iter()
        .position(|step| matches!(step, Step::Expect { .. }))
        .expect("the scenario takes the prompt");
    let path = "${env:CLAUDE_CONFIG_DIR}/projects/pandra/${arg:--session-id|--resume}.jsonl";
    let entries: Vec<String> = (0..200)
        .map(|_| json!({"type": "user", "timestamp": "${now}", "message": {"role": "user", "content": "y".repeat(1000)}}).to_string())
        .collect();
    scenario.steps.insert(
        at + 1,
        Step::AppendFile {
            path: path.to_owned(),
            text: entries.join("\n"),
        },
    );
    sandbox.harness_playing(&scenario);
    let dir = sandbox.project("plain", "");
    let status = sandbox
        .pandra(&dir, &["run", "plain", "--prompt", "hi"])
        .status()
        .expect("run the agent");
    assert!(status.success(), "the run");
    let mut app = sandbox.app(Coloring::On);
    focus_panel(&mut app, Section::Sessions);
    app.key(key(KeyCode::Char(']')));
    crate::testing::ticking_until(&mut app, |rows| {
        rows.iter().any(|row| row.contains("66 KiB"))
    });
}

#[test]
fn an_entry_no_longer_kept_is_not_shown_again_when_it_changes() {
    let call = |status: &str| {
        activity(
            5,
            json!({"update": "tool_call", "title": "Read", "status": status}),
        )
    };
    let flood: Vec<String> = (0..=LOG_KEPT_LINES)
        .map(|line| format!("line {line}"))
        .collect();
    // The call, then a message whose lines push it, and the message's own numbered row, out.
    let mut tab = tab_of(&[call("in_progress"), message(6, &flood.join("\n"))]);
    assert!(!tab.lines.iter().any(|line| line.text.contains("Read")));
    assert_eq!(
        tab.shown.hashes.get(&5),
        None,
        "the call's hash left with its lines"
    );
    push(&mut tab, &[call("completed")]);
    assert!(
        !tab.lines.iter().any(|line| line.text.contains("Read")),
        "not shown again"
    );
}

#[test]
fn a_long_line_of_wide_characters_is_cut_by_cells() {
    // 40,000 characters of two cells each, past the long line's 64 KiB, then `end`; a tab,
    // which the log keeps and the terminal does not draw, takes no cell and shifts no cut.
    let wide = format!("{}end", "\u{3042}".repeat(40_000));
    for (name, text) in [
        ("wide characters", wide.clone()),
        ("a tab before them", format!("\t{wide}")),
    ] {
        let tab = tab_of(&[message(1, &text)]);
        let shown = lines(&drawn(&tab, 40, 2, Coloring::Off));
        // 16 of them take 32 of the 33 columns after the number's column, and `e` the last; the
        // terminal's second cell of a wide character reads as a space.
        assert_eq!(
            shown,
            [
                format!("       {}e", "\u{3042} ".repeat(16)),
                "       nd".to_owned()
            ],
            "{name}"
        );
    }
}

#[test]
fn the_anchor_moves_after_its_line_is_dropped_and_after_a_resize() {
    let mut tab = tab_of(
        &(1..=10)
            .map(|seq| message(seq, &format!("entry {seq}")))
            .collect::<Vec<_>>(),
    );
    drawn(&tab, 40, 3, Coloring::Off);
    tab.handle(key(KeyCode::Home));
    // The anchored line leaves the kept lines.
    let flood: Vec<String> = (0..LOG_KEPT_LINES)
        .map(|line| format!("line {line}"))
        .collect();
    push(&mut tab, &[message(11, &flood.join("\n"))]);
    let first = lines(&drawn(&tab, 40, 3, Coloring::Off))[0].clone();
    tab.handle(key(KeyCode::Down));
    assert_ne!(
        lines(&drawn(&tab, 40, 3, Coloring::Off))[0],
        first,
        "Down moves"
    );
    // A row past the line once the pane widened is the line's last row.
    let words: Vec<String> = (0..60).map(|word| format!("t{word:02}")).collect();
    // Lines under it keep the last page past the row the anchor reaches.
    let mut tab = tab_of(&[
        message(1, &words.join(" ")),
        message(2, "after"),
        message(3, "more"),
        message(4, "more"),
        message(5, "more"),
    ]);
    drawn(&tab, 40, 3, Coloring::Off);
    tab.handle(key(KeyCode::Home));
    for _ in 0..7 {
        tab.handle(key(KeyCode::Down));
    }
    // The pane widened draws from that last row at once.
    assert_eq!(
        lines(&drawn(&tab, 200, 3, Coloring::Off))[0],
        "       t48 t49 t50 t51 t52 t53 t54 t55 t56 t57 t58 t59"
    );
    tab.handle(key(KeyCode::Down));
    assert_eq!(
        lines(&drawn(&tab, 200, 3, Coloring::Off))[0],
        "    #2 after"
    );
}

/// A frame of one line `text`, its capacity `capacity`.
fn one_line(text: &str, capacity: usize) -> Framed {
    let mut line = String::with_capacity(capacity);
    line.push_str(text);
    Framed {
        seq: None,
        hash: 0,
        run: None,
        lines: vec![LogLine {
            text: line,
            kind: LineKind::Under,
        }],
    }
}

#[test]
fn a_batch_is_taken_whole() {
    let inbox = std::sync::Arc::new(std::sync::Mutex::new(Inbox::default()));
    let mut tab = LogTab::new(named());
    *tab.inbox.get_mut() = Some(std::sync::Arc::clone(&inbox));
    for seq in 1..=100 {
        let framed = frame(&message(seq, "m"), &Shown::default()).expect("a frame");
        inbox.lock().expect("the inbox").put(framed);
    }
    assert!(!tab.drain(), "nothing published yet");
    assert!(tab.lines.is_empty());
    inbox.lock().expect("the inbox").publish();
    assert!(tab.drain());
    assert_eq!(tab.lines.len(), 100);
    assert!(
        inbox.lock().expect("the inbox").take().is_empty(),
        "taken whole"
    );
}

#[test]
fn the_inbox_keeps_the_tab_s_bound() {
    // Each row: the frames put and published, and how many `take` gives.
    let rows: [(&str, Vec<Framed>, usize); 2] = [
        (
            "lines",
            (0..5_001).map(|at| one_line(&format!("{at}"), 0)).collect(),
            5_000,
        ),
        (
            "bytes",
            (0..82)
                .map(|at| one_line(&format!("{at}"), 102_400))
                .collect(),
            81,
        ),
    ];
    for (row, frames, kept) in rows {
        let mut inbox = Inbox::default();
        let last = frames.last().expect("a frame").lines[0].text.clone();
        for framed in frames {
            inbox.put(framed);
        }
        inbox.publish();
        let taken = inbox.take();
        assert_eq!(taken.len(), kept, "{row}");
        assert_eq!(
            taken.last().expect("a frame").lines[0].text,
            last,
            "{row}: the last one put last"
        );
    }
}

#[test]
fn a_closed_tab_ends_the_stream() {
    let inbox = std::sync::Arc::new(std::sync::Mutex::new(Inbox::default()));
    // The tab's `Arc` is gone: only the stream's is left.
    assert_eq!(
        deliver(&inbox, LogStep::Put(one_line("x", 0))),
        std::ops::ControlFlow::Break(())
    );
    assert_eq!(
        deliver(&inbox, LogStep::Publish),
        std::ops::ControlFlow::Break(())
    );
}

/// The record of the conversation, under the sandbox, whose text holds `text`.
fn record_holding(sandbox: &Sandbox, text: &str) -> std::path::PathBuf {
    let mut dirs = vec![sandbox.root.path().to_path_buf()];
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(&dir).expect("read a directory") {
            let path = entry.expect("an entry").path();
            if path.is_dir() {
                dirs.push(path);
            } else if path.extension().is_some_and(|ext| ext == "jsonl")
                && fs::read_to_string(&path).is_ok_and(|read| read.contains(text))
            {
                return path;
            }
        }
    }
    panic!("no record holds {text}");
}

#[test]
fn a_reselected_session_reads_its_log_again() {
    let sandbox = Sandbox::new();
    let dir = sandbox.project("plain", "");
    let user = |text: &str| {
        json!({"type": "user", "timestamp": "${now}", "message": {"role": "user", "content": text}})
            .to_string()
    };
    // Two ended sessions, each record holding an entry that names its session.
    let session = "${arg:--session-id|--resume}";
    let mut scenario = Scenario::answer("ok").with_transcript();
    let at = scenario
        .steps
        .iter()
        .position(|step| matches!(step, Step::Expect { .. }))
        .expect("the scenario takes the prompt");
    scenario.steps.insert(
        at + 1,
        Step::AppendFile {
            path: format!("${{env:CLAUDE_CONFIG_DIR}}/projects/pandra/{session}.jsonl"),
            text: user(&format!("of {session}")),
        },
    );
    sandbox.harness_playing(&scenario);
    for _ in 0..2 {
        let status = sandbox
            .pandra(&dir, &["run", "plain", "--prompt", "hi"])
            .status()
            .expect("run the agent");
        assert!(status.success(), "the run");
    }
    let mut app = sandbox.app(Coloring::On);
    focus_panel(&mut app, Section::Sessions);
    app.key(key(KeyCode::Char(']')));
    // The session whose log is shown, by the entry that names it.
    let named = |app: &mut crate::app::App| {
        main_lines(app)
            .iter()
            .find_map(|line| line.split("> of ").nth(1).map(|id| id.trim().to_owned()))
    };
    wait_until(&mut app, |shown| shown.contains("> of "));
    let one = named(&mut app).expect("the first session's entry");
    app.key(key(KeyCode::Down));
    wait_until(&mut app, |shown| {
        shown.contains("> of ") && !shown.contains(&format!("> of {one}"))
    });
    let mut record = fs::OpenOptions::new()
        .append(true)
        .open(record_holding(&sandbox, &format!("of {one}")))
        .expect("open the record");
    std::io::Write::write_all(&mut record, format!("{}\n", user("later")).as_bytes())
        .expect("append to the record");
    app.key(key(KeyCode::Up));
    wait_until(&mut app, |shown| shown.contains("> later"));
}

/// The rows of `screen` drawn alone on `width` by `height`, their trailing spaces cut.
fn rows_of(screen: &dyn Screen, width: u16, height: u16) -> Vec<String> {
    lines(&crate::testing::render_screen(
        screen,
        width,
        height,
        Coloring::Off,
    ))
    .into_iter()
    .map(|row| row.trim_end().to_owned())
    .collect()
}

#[test]
fn a_log_stops_at_its_last_page_and_follows_it() {
    // Each row: the text of the 50th line, the text its last row ends with, and the `j` that
    // bring the last page's top to the top of 20 rows.
    let long = "word ".repeat(14);
    let rows = [
        ("one_row_lines", "line 50".to_owned(), "line 50", 30),
        ("long_last_line", format!("{long}end"), "end", 32),
    ];
    for (row, last, ends, downs) in rows {
        let mut events: Vec<LogEvent> = (1..50).map(|n| message(n, &format!("line {n}"))).collect();
        events.push(message(50, &last));
        let mut tab = tab_of(&events);
        tab.handle(key(KeyCode::Home));
        rows_of(&tab, 40, 20);
        for _ in 0..downs {
            tab.handle(key(KeyCode::Char('j')));
            rows_of(&tab, 40, 20);
        }
        let shown = rows_of(&tab, 40, 20);
        assert!(shown[19].ends_with(ends), "{row}: {shown:#?}");
        assert!(
            shown.iter().all(|line| !line.is_empty()),
            "{row}: {shown:#?}"
        );
        // The move that reached the last page follows the end.
        push(&mut tab, &[message(51, "arrived")]);
        let followed = rows_of(&tab, 40, 20);
        assert!(followed[19].ends_with("arrived"), "{row}: {followed:#?}");
        tab.handle(key(KeyCode::Char('j')));
        assert_eq!(rows_of(&tab, 40, 20), followed, "{row}: one more j");
    }
}

#[test]
fn a_pane_grown_past_the_anchor_shows_the_end_and_follows_it() {
    let events: Vec<LogEvent> = (1..=50).map(|n| message(n, &format!("line {n}"))).collect();
    let mut tab = tab_of(&events);
    tab.handle(key(KeyCode::Home));
    rows_of(&tab, 40, 20);
    for _ in 0..25 {
        tab.handle(key(KeyCode::Char('j')));
    }
    assert!(rows_of(&tab, 40, 20)[0].ends_with("line 26"));
    // At 30 rows the last page starts at line 21, above the anchor.
    let grown = rows_of(&tab, 40, 30);
    assert!(grown[0].ends_with("line 21"), "{grown:#?}");
    assert!(grown[29].ends_with("line 50"), "{grown:#?}");
    push(&mut tab, &[message(51, "arrived")]);
    let followed = rows_of(&tab, 40, 30);
    assert!(followed[29].ends_with("arrived"), "{followed:#?}");
}

#[test]
fn a_burst_that_turns_at_the_end_lands_as_single_keys() {
    use std::sync::Arc;

    use crate::screens::message::NoticeScreen;
    use crate::screens::package::Whole;
    use crate::screens::whole::TextScreen;
    use crate::text::ErrorView;

    let text: Vec<String> = (1..=50).map(|n| format!("line {n}")).collect();
    let log = |last: &str| {
        let mut events: Vec<LogEvent> = (1..50).map(|n| message(n, &format!("line {n}"))).collect();
        events.push(message(50, last));
        let mut tab = tab_of(&events);
        tab.handle(key(KeyCode::Home));
        tab
    };
    let whole = Whole {
        title: "Prompt",
        text: Arc::from(text.join("\n")),
    };
    // Each row: the view, and its first line once drawn. The last page starts at line 31, or at
    // line 33 when the last line takes three rows, and two `k` go up from there.
    let views: Vec<(&str, Box<dyn Screen>, &str)> = vec![
        ("log", Box::new(log("line 50")), "line 29"),
        (
            "log_long_last_line",
            Box::new(log(&format!("{}end", "word ".repeat(14)))),
            "line 31",
        ),
        (
            "whole_text",
            Box::new(TextScreen::new(&whole, "plain")),
            "line 29",
        ),
        (
            "notice",
            Box::new(NoticeScreen::of(
                "Notice",
                vec![ErrorView::notice(&text.join("\n"))],
            )),
            "line 29",
        ),
    ];
    for (row, mut view, first) in views {
        rows_of(view.as_ref(), 40, 20);
        for _ in 0..45 {
            view.handle(key(KeyCode::Char('j')));
        }
        for _ in 0..2 {
            view.handle(key(KeyCode::Char('k')));
        }
        let shown = rows_of(view.as_ref(), 40, 20);
        assert!(shown[0].ends_with(first), "{row}: {shown:#?}");
    }
}
