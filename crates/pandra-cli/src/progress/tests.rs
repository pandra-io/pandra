use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use pandra_protocol::{Issue, IssueCode, LockKind, Phase, ToolKind, ToolStatus};

use super::*;

/// A clock that moves only when the test moves it.
#[derive(Debug)]
struct FakeClock(Mutex<SystemTime>);

impl FakeClock {
    fn advance(&self, by: Duration) {
        *self.0.lock().expect("clock lock") += by;
    }
}

impl Clock for FakeClock {
    fn now(&self) -> SystemTime {
        *self.0.lock().expect("clock lock")
    }
}

/// The bytes written to the terminal, shared with the test.
#[derive(Clone, Default)]
struct Screen(Arc<Mutex<Vec<u8>>>);

impl Screen {
    /// Everything written since the last call.
    fn take(&self) -> String {
        let bytes = std::mem::take(&mut *self.0.lock().expect("screen lock"));
        String::from_utf8(bytes).expect("the renderer writes UTF-8")
    }
}

impl Write for Screen {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("screen lock").extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// A renderer on a fake terminal of `width` columns.
struct Terminal {
    renderer: Renderer,
    clock: Arc<FakeClock>,
    screen: Screen,
}

impl Terminal {
    fn new(style: Style, width: Option<usize>) -> Self {
        let clock = Arc::new(FakeClock(Mutex::new(SystemTime::UNIX_EPOCH)));
        let screen = Screen::default();
        let renderer = Renderer::new(
            Box::new(screen.clone()),
            style,
            move || width,
            Arc::<FakeClock>::clone(&clock),
        );
        Self {
            renderer,
            clock,
            screen,
        }
    }

    fn animated() -> Self {
        Self::animated_with(None)
    }

    fn animated_with(width: Option<usize>) -> Self {
        Self::new(
            Style::Animated {
                color: Coloring::Off,
            },
            width,
        )
    }

    fn start(&self, phase: Phase, subject: Option<&str>) {
        self.renderer.event(&Event::Progress {
            phase,
            subject: subject.map(str::to_owned),
        });
    }

    fn advance_ms(&self, millis: u64) {
        self.clock.advance(Duration::from_millis(millis));
    }
}

#[test]
fn a_run_s_label_starts_its_progress_lines() {
    let t = Terminal::animated();
    let start = Event::Progress {
        phase: Phase::Running,
        subject: Some("coder".to_owned()),
    };
    t.renderer.event_labeled(&start, Some("implement / code"));
    t.renderer.tick();
    t.renderer.finish(Outcome::Done);
    assert_eq!(
        t.screen.take(),
        "\u{1b}[?25l\r\u{1b}[2K[implement / code] ⠋ Running coder · 0.0s · ctrl-c to stop\r\u{1b}[2K[implement / code] ✓ Ran coder · 0.0s\n\u{1b}[?25h"
    );
}

#[test]
fn a_phase_animates_and_settles() {
    let t = Terminal::animated();
    t.start(Phase::Building, Some("reviewer 1.2.0"));
    t.renderer.tick();
    assert_eq!(
        t.screen.take(),
        "\u{1b}[?25l\r\u{1b}[2K⠋ Building reviewer 1.2.0 · 0.0s"
    );
    t.advance_ms(400);
    t.renderer.tick();
    assert_eq!(
        t.screen.take(),
        "\r\u{1b}[2K⠙ Building reviewer 1.2.0 · 0.4s"
    );
    t.renderer.finish(Outcome::Done);
    assert_eq!(
        t.screen.take(),
        "\r\u{1b}[2K✓ Built reviewer 1.2.0 · 0.4s\n\u{1b}[?25h"
    );
    let Terminal {
        renderer, screen, ..
    } = t;
    drop(renderer);
    assert_eq!(screen.take(), "", "the cursor is already shown");
}

#[test]
fn an_erased_phase_leaves_no_line() {
    let t = Terminal::animated();
    t.start(Phase::Building, Some("reviewer 1.2.0"));
    t.renderer.tick();
    t.screen.take();
    t.renderer.finish(Outcome::Erased);
    assert_eq!(t.screen.take(), "\r\u{1b}[2K\u{1b}[?25h");

    let t = Terminal::new(Style::Plain, None);
    t.start(Phase::Building, Some("reviewer 1.2.0"));
    t.screen.take();
    t.renderer.finish(Outcome::Erased);
    assert_eq!(t.screen.take(), "");
}

#[test]
fn a_question_pauses_the_line_and_its_time() {
    let t = Terminal::animated();
    t.start(Phase::Building, Some("reviewer"));
    t.renderer.tick();
    t.advance_ms(400);
    t.screen.take();
    let paused = t.renderer.pause();
    assert_eq!(
        t.screen.take(),
        "\r\u{1b}[2K\u{1b}[?25h",
        "erased, cursor shown"
    );
    t.advance_ms(5000);
    t.renderer.tick();
    assert_eq!(t.screen.take(), "", "nothing drawn over the question");
    drop(paused);
    assert_eq!(
        t.screen.take(),
        "\u{1b}[?25l\r\u{1b}[2K⠋ Building reviewer · 0.4s",
        "drawn again without the time the question waited"
    );
}

#[test]
fn dropping_a_live_line_shows_the_cursor() {
    let t = Terminal::animated();
    t.start(Phase::Building, Some("reviewer"));
    t.renderer.tick();
    t.screen.take();
    let Terminal {
        renderer, screen, ..
    } = t;
    drop(renderer);
    assert_eq!(screen.take(), "\u{1b}[?25h");
}

#[test]
fn the_next_phase_settles_the_previous() {
    let t = Terminal::animated();
    t.start(Phase::Building, Some("reviewer 1.2.0"));
    t.renderer.tick();
    t.screen.take();
    t.advance_ms(400);
    t.start(Phase::Preparing, None);
    assert_eq!(
        t.screen.take(),
        "\r\u{1b}[2K✓ Built reviewer 1.2.0 · 0.4s\n"
    );
    t.renderer.tick();
    assert_eq!(t.screen.take(), "\r\u{1b}[2K⠋ Preparing · 0.0s");
}

#[test]
fn an_ended_phase_is_done_whatever_the_operation_ends_in() {
    let t = Terminal::animated();
    t.start(Phase::Building, Some("reviewer 1.2.0"));
    t.renderer.tick();
    t.screen.take();
    t.advance_ms(400);
    t.renderer.event(&Event::PhaseEnded);
    assert_eq!(
        t.screen.take(),
        "\r\u{1b}[2K✓ Built reviewer 1.2.0 · 0.4s\n\u{1b}[?25h"
    );
    t.renderer.tick();
    t.renderer.finish(Outcome::Failed);
    assert_eq!(t.screen.take(), "", "no phase is left to fail");
}

#[test]
fn warnings_and_lock_waits_are_printed_above_the_line() {
    for (row, event, line) in [
        (
            "warning",
            Event::Warning(Issue {
                code: IssueCode::LicenseFileSkipped,
                message: "skipped LICENSE.sh: the file is executable".to_owned(),
                details: None,
            }),
            "warning: skipped LICENSE.sh: the file is executable",
        ),
        (
            "lock wait",
            Event::LockWait {
                lock: LockKind::Store,
            },
            "waiting for the store lock held by another pandra process",
        ),
    ] {
        let t = Terminal::animated();
        t.start(Phase::Building, Some("reviewer 1.2.0"));
        t.renderer.tick();
        t.screen.take();
        t.advance_ms(400);
        t.renderer.event(&event);
        assert_eq!(
            t.screen.take(),
            format!("\r\u{1b}[2K{line}\n\r\u{1b}[2K⠋ Building reviewer 1.2.0 · 0.4s"),
            "{row}"
        );
    }
}

fn tool_call(title: &str) -> Event {
    Event::Activity(ConversationUpdate::ToolCall {
        id: "toolu_01".to_owned(),
        title: title.to_owned(),
        kind: ToolKind::Execute,
        status: ToolStatus::Pending,
        input: None,
    })
}

#[test]
fn the_latest_action_replaces_the_previous() {
    // Fifty columns leave 41 after the mark, the time, and their spaces; the text takes 16
    // and the separator 3, so an action gets 22.
    let t = Terminal::animated_with(Some(50));
    t.start(Phase::Running, Some("reviewer"));
    t.renderer.tick();
    assert_eq!(
        t.screen.take(),
        "\u{1b}[?25l\r\u{1b}[2K⠋ Running reviewer · 0.0s · ctrl-c to stop"
    );
    t.renderer.event(&tool_call("Bash"));
    assert_eq!(
        t.screen.take(),
        "\r\u{1b}[2K⠋ Running reviewer · 0.0s · Bash"
    );
    // Only the first line, made inert.
    t.renderer.event(&tool_call("Edit \u{1b}[2J\nrm -rf /"));
    assert_eq!(
        t.screen.take(),
        "\r\u{1b}[2K⠋ Running reviewer · 0.0s · Edit \\u{1b}[2J"
    );
    // Quotes and backslashes as the log shows them.
    t.renderer.event(&tool_call(r#"Bash: grep "a\b" x"#));
    assert_eq!(
        t.screen.take(),
        "\r\u{1b}[2K⠋ Running reviewer · 0.0s · Bash: grep \"a\\b\" x"
    );
    t.renderer
        .event(&tool_call("Read src/a/long/path/to/one/file.rs"));
    assert_eq!(
        t.screen.take(),
        "\r\u{1b}[2K⠋ Running reviewer · 0.0s · Read src/a/long/path/t"
    );
}

#[test]
fn background_wait_names_the_wait() {
    let t = Terminal::animated_with(Some(80));
    t.start(Phase::Running, Some("reviewer"));
    t.renderer.tick();
    t.renderer.event(&tool_call("Bash"));
    t.screen.take();
    t.renderer.event(&Event::BackgroundWait);
    assert_eq!(
        t.screen.take(),
        "\r\u{1b}[2K⠋ Running reviewer · 0.0s · waiting for background work"
    );
    t.renderer.event(&tool_call("Edit"));
    assert_eq!(
        t.screen.take(),
        "\r\u{1b}[2K⠋ Running reviewer · 0.0s · Edit"
    );
}

#[test]
fn a_transfer_shows_on_the_running_line_at_the_next_tick() {
    let t = Terminal::animated_with(Some(80));
    t.start(Phase::Fetching, Some("reviewer"));
    t.renderer.tick();
    t.screen.take();
    t.advance_ms(1000);
    t.renderer.event(&Event::Transfer {
        received: 1536,
        total: None,
    });
    assert_eq!(t.screen.take(), "", "a chunk alone draws nothing");
    t.renderer.tick();
    assert_eq!(
        t.screen.take(),
        "\r\u{1b}[2K⠙ Fetching reviewer · 1.0s · 1.5 KiB 1.5 KiB/s"
    );
}

#[test]
fn the_settled_line_drops_the_action() {
    let t = Terminal::animated();
    t.start(Phase::Running, Some("reviewer"));
    t.renderer.tick();
    t.renderer.event(&tool_call("Bash"));
    t.screen.take();
    t.advance_ms(400);
    t.renderer.finish(Outcome::Done);
    assert_eq!(
        t.screen.take(),
        "\r\u{1b}[2K✓ Ran reviewer · 0.4s\n\u{1b}[?25h"
    );
}

#[test]
fn a_signal_leaves_a_clean_line_only_on_a_terminal() {
    assert_eq!(reset_on_exit(Stream::Terminal), "\r\u{1b}[2K\u{1b}[?25h");
    assert_eq!(reset_on_exit(Stream::Redirected), "");
}

#[test]
fn failure_settles_with_a_cross() {
    let t = Terminal::animated();
    t.start(Phase::Building, Some("reviewer"));
    t.renderer.tick();
    t.screen.take();
    t.advance_ms(400);
    t.renderer.finish(Outcome::Failed);
    assert_eq!(
        t.screen.take(),
        "\r\u{1b}[2K✗ Building reviewer · 0.4s\n\u{1b}[?25h"
    );
}

#[test]
fn untrusted_subjects_are_escaped() {
    let t = Terminal::animated();
    t.start(Phase::Building, Some("a\u{1b}[31mb"));
    t.renderer.tick();
    assert_eq!(
        t.screen.take(),
        "\u{1b}[?25l\r\u{1b}[2K⠋ Building a\\u{1b}[31mb · 0.0s"
    );
}

#[test]
fn lines_fit_the_terminal_width() {
    let t = Terminal::animated_with(Some(20));
    // The mark, the time, and two spaces leave eleven columns for the text; "Building a" takes
    // ten, and the wide character after it needs two, so it is left out whole.
    t.start(Phase::Building, Some("aレビュー担当"));
    t.renderer.tick();
    assert_eq!(t.screen.take(), "\u{1b}[?25l\r\u{1b}[2K⠋ Building a · 0.0s");
    // "Built a" leaves four columns, exactly two wide characters: 20 columns in all.
    t.renderer.finish(Outcome::Done);
    assert_eq!(
        t.screen.take(),
        "\r\u{1b}[2K✓ Built aレビ · 0.0s\n\u{1b}[?25h"
    );
}

#[test]
fn plain_style_does_not_animate() {
    let t = Terminal::new(Style::Plain, None);
    t.start(Phase::Building, Some("reviewer 1.2.0"));
    assert_eq!(t.screen.take(), "Building reviewer 1.2.0...\n");
    t.renderer.tick();
    t.advance_ms(400);
    t.renderer.tick();
    assert_eq!(t.screen.take(), "", "ticks draw nothing");
    t.renderer.finish(Outcome::Done);
    assert_eq!(t.screen.take(), "Built reviewer 1.2.0 (0.4s)\n");
}

// Every other test pins the uncolored bytes exactly.
#[test]
fn color_is_only_added_when_enabled() {
    let colored = Style::Animated {
        color: Coloring::On,
    };
    for (outcome, settled) in [
        (
            Outcome::Done,
            "\r\u{1b}[2K\u{1b}[32m✓\u{1b}[0m Built reviewer \u{1b}[2m· 0.0s\u{1b}[0m\n\u{1b}[?25h",
        ),
        (
            Outcome::Failed,
            "\r\u{1b}[2K\u{1b}[31m✗\u{1b}[0m Building reviewer \u{1b}[2m· 0.0s\u{1b}[0m\n\u{1b}[?25h",
        ),
    ] {
        let t = Terminal::new(colored, None);
        t.start(Phase::Building, Some("reviewer"));
        t.renderer.tick();
        assert_eq!(
            t.screen.take(),
            "\u{1b}[?25l\r\u{1b}[2K\u{1b}[36m⠋\u{1b}[0m Building reviewer \u{1b}[2m· 0.0s\u{1b}[0m"
        );
        t.renderer.finish(outcome);
        assert_eq!(t.screen.take(), settled, "{outcome:?}");
    }
}

#[test]
fn transfers_show_a_bar_only_with_a_total() {
    let rows = [
        (
            "a known total",
            transfer(
                3 * 1024 * 1024,
                Some(4 * 1024 * 1024),
                Duration::from_secs(2),
            ),
            vec![
                "███████████████░░░░░ 75% 3.0 MiB / 4.0 MiB 1.5 MiB/s",
                "███████████████░░░░░ 75% 3.0 MiB / 4.0 MiB",
                "███████████████░░░░░ 75% 3.0 MiB",
                "███░░ 3.0 MiB",
                "███░░ 75%",
                "75%",
            ],
        ),
        (
            "no total",
            transfer(1536, None, Duration::from_secs(1)),
            vec!["1.5 KiB 1.5 KiB/s", "1.5 KiB"],
        ),
    ];
    for (row, got, want) in rows {
        assert_eq!(got, want, "{row}");
    }
}

#[test]
fn elapsed_times_are_short() {
    for (millis, want) in [
        (40, "0.0s"),
        (400, "0.4s"),
        // Tenths are cut, not rounded, so the time never shows "10.0s".
        (9_990, "9.9s"),
        (12_300, "12s"),
        (65_000, "1m 05s"),
        (3_700_000, "1h 01m"),
    ] {
        let t = Terminal::new(Style::Plain, None);
        t.start(Phase::Building, None);
        t.screen.take();
        t.advance_ms(millis);
        t.renderer.finish(Outcome::Done);
        assert_eq!(t.screen.take(), format!("Built ({want})\n"), "{millis} ms");
    }
}

#[test]
fn a_hand_over_settles_the_line_and_draws_nothing_more() {
    // What each style shows of a download that settles at the hand-over, then of the phases
    // and ticks that follow it.
    let rows = [
        (
            "animated",
            Style::Animated {
                color: Coloring::Off,
            },
            "\r\u{1b}[2K✓ Fetched image · 1.0s\n\u{1b}[?25h",
        ),
        ("plain", Style::Plain, "Fetched image (1.0s)\n"),
    ];
    for (name, style, settled) in rows {
        let t = Terminal::new(style, Some(80));
        t.start(Phase::Fetching, Some("image"));
        t.renderer.tick();
        t.advance_ms(1000);
        t.renderer.event(&Event::Transfer {
            received: 1536,
            total: None,
        });
        t.renderer.tick();
        t.screen.take();
        t.renderer.hand_over();
        assert_eq!(t.screen.take(), settled, "{name}");
        t.start(Phase::Starting, None);
        t.renderer.tick();
        t.start(Phase::Running, Some("reviewer"));
        t.renderer.tick();
        t.renderer.finish(Outcome::Done);
        assert_eq!(t.screen.take(), "", "{name}: nothing after the hand-over");
    }
}

#[test]
fn a_download_keeps_its_longest_form_that_fits() {
    let rows = [
        (
            "unknown width",
            "image ghcr.io/pandra-io/vm-base, layer 2 of 5",
            None,
            "⠙ Fetching image ghcr.io/pandra-io/vm-base, layer 2 of 5 · 2.0s · ███████████████░░░░░ 75% 30.0 MiB / 40.0 MiB 15.0 MiB/s",
        ),
        (
            "120 columns",
            "image ghcr.io/pandra-io/vm-base, layer 2 of 5",
            Some(120),
            "⠙ Fetching image ghcr.io/pandra-io/vm-base, layer 2 of 5 · 2.0s · ███████████████░░░░░ 75% 30.0 MiB / 40.0 MiB",
        ),
        (
            "80 columns",
            "image ghcr.io/pandra-io/vm-base, layer 2 of 5",
            Some(80),
            "⠙ Fetching image ghcr.io/pandra-io/vm-base, layer 2 of 5 · 2.0s · ███░░ 30.0 MiB",
        ),
        (
            "a short subject at 80 columns",
            "claude-code 2.1.285",
            Some(80),
            "⠙ Fetching claude-code 2.1.285 · 2.0s · ███████████████░░░░░ 75% 30.0 MiB",
        ),
    ];
    for (name, subject, width, want) in rows {
        let t = Terminal::animated_with(width);
        t.start(Phase::Fetching, Some(subject));
        t.renderer.tick();
        t.advance_ms(2000);
        t.renderer.event(&Event::Transfer {
            received: 30 * 1024 * 1024,
            total: Some(40 * 1024 * 1024),
        });
        t.screen.take();
        t.renderer.tick();
        assert_eq!(t.screen.take(), format!("\r\u{1b}[2K{want}"), "{name}");
    }
}
