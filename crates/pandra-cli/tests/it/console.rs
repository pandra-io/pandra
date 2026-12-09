//! The console: `pandra` alone on a terminal opens it, and off a terminal, or when asked not to
//! prompt, keeps the usage error it gave before.
//!
//! Each test runs the binary on a new pseudo-terminal, as a shell on a terminal starts it, with
//! the terminal as its standard input, standard output, and standard error unless a row redirects
//! one, and reads what the terminal shows as an emulator does.

mod configuration;

use std::fs;
use std::io::{Read as _, Write as _};
use std::os::fd::OwnedFd;
use std::process::{Child, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use pandra_test_support::{PROMPT_ACK, Scenario, Step};
use rustix::process::Signal;
use rustix::termios::{LocalModes, tcgetattr};

use crate::common::Sandbox;
use crate::detach::terminal::open_terminal;
use crate::runs::PATIENCE;
use crate::runs::{RunFixture, signal};

/// The sequence that enters the alternate screen.
const ENTER_ALTERNATE: &str = "\x1b[?1049h";

/// The sequence that leaves the alternate screen.
const LEAVE_ALTERNATE: &str = "\x1b[?1049l";

/// The terminal's size, large enough for the console.
const SIZE: (u16, u16) = (100, 30);

/// The sequences that turn mouse reporting on and off, as crossterm writes them first.
const MOUSE_ON: &str = "\x1b[?1000h";
const MOUSE_OFF: &str = "\x1b[?1000l";
const PRESS_ENTER: &str = "Press Enter to return to the console";

/// Where a row puts one of the standard streams.
#[derive(Clone, Copy)]
enum Stream {
    Terminal,
    Redirected,
}

/// `pandra` running on a pseudo-terminal, with a thread that reads what the terminal shows.
struct OnTerminal {
    child: Child,
    /// A copy of the terminal's own end, whose modes a test reads.
    own_end: OwnedFd,
    /// The emulator's end, where keys are typed.
    keys: fs::File,
    shown: Receiver<Vec<u8>>,
    /// Everything the terminal showed so far.
    seen: Vec<u8>,
    /// How far [`wait_for`](Self::wait_for) has read in `seen`.
    from: usize,
    deadline: Instant,
    _reader: JoinHandle<()>,
}

impl OnTerminal {
    /// Starts `pandra` with `args` and `extra` in the sandbox's root, the terminal as standard
    /// error, and standard input and standard output as `streams` say.
    fn start(
        sandbox: &Sandbox,
        args: &[&str],
        extra: &[(&str, &str)],
        streams: (Stream, Stream),
    ) -> Self {
        Self::start_in(sandbox, sandbox.root.path(), args, extra, streams)
    }

    /// [`OnTerminal::start`] in `dir`.
    fn start_in(
        sandbox: &Sandbox,
        dir: &std::path::Path,
        args: &[&str],
        extra: &[(&str, &str)],
        streams: (Stream, Stream),
    ) -> Self {
        Self::start_sized(sandbox, dir, (args, extra), streams, SIZE)
    }

    /// [`OnTerminal::start_in`] on a terminal of `size` columns and rows.
    fn start_sized(
        sandbox: &Sandbox,
        dir: &std::path::Path,
        (args, extra): (&[&str], &[(&str, &str)]),
        (stdin, stdout): (Stream, Stream),
        size: (u16, u16),
    ) -> Self {
        let (emulator, own_end, _) = open_terminal();
        rustix::termios::tcsetwinsize(
            &own_end,
            rustix::termios::Winsize {
                ws_row: size.1,
                ws_col: size.0,
                ws_xpixel: 0,
                ws_ypixel: 0,
            },
        )
        .expect("the terminal's size");
        let copy = |end: &OwnedFd| end.try_clone().expect("a copy of the terminal");
        let mut command = sandbox.command(dir, args, extra);
        command
            .stdin(match stdin {
                Stream::Terminal => Stdio::from(copy(&own_end)),
                Stream::Redirected => Stdio::null(),
            })
            .stdout(match stdout {
                Stream::Terminal => Stdio::from(copy(&own_end)),
                Stream::Redirected => Stdio::piped(),
            })
            .stderr(copy(&own_end));
        let child = command.spawn().expect("start pandra");
        drop(command);
        let keys = fs::File::from(emulator.try_clone().expect("a copy of the emulator"));
        let (sender, shown) = mpsc::channel();
        let reader = thread::spawn(move || {
            let mut emulator = fs::File::from(emulator);
            let mut buffer = [0; 4096];
            // The read fails once every program has closed the terminal.
            while let Ok(read @ 1..) = emulator.read(&mut buffer) {
                if sender.send(buffer[..read].to_vec()).is_err() {
                    break;
                }
            }
        });
        Self {
            child,
            own_end,
            keys,
            shown,
            seen: Vec::new(),
            from: 0,
            deadline: Instant::now() + PATIENCE,
            _reader: reader,
        }
    }

    /// Reads what the terminal shows until it shows `text` after what an earlier wait found.
    fn wait_for(&mut self, text: &str) {
        loop {
            let seen = String::from_utf8_lossy(&self.seen[self.from..]).into_owned();
            if let Some(at) = seen.find(text) {
                self.from += at + text.len();
                return;
            }
            let left = self.deadline.saturating_duration_since(Instant::now());
            let Ok(chunk) = self.shown.recv_timeout(left) else {
                let _ = self.child.kill();
                panic!("never shown: {text:?}\n{seen:?}");
            };
            self.seen.extend(chunk);
        }
    }

    /// Reads what the terminal shows until the screen of `size` it has drawn holds for `holds`,
    /// and returns its rows.
    fn wait_for_screen(
        &mut self,
        size: (u16, u16),
        holds: impl Fn(&[String]) -> bool,
    ) -> Vec<String> {
        loop {
            let rows = screen(&String::from_utf8_lossy(&self.seen), size);
            if holds(&rows) {
                return rows;
            }
            let left = self.deadline.saturating_duration_since(Instant::now());
            let Ok(chunk) = self.shown.recv_timeout(left) else {
                let _ = self.child.kill();
                panic!("never shown:\n{}", rows.join("\n"));
            };
            self.seen.extend(chunk);
        }
    }

    /// Waits for a frame that shows the cursor, and returns the row and column it moves it to.
    fn cursor_shown(&mut self) -> (u16, u16) {
        self.wait_for("\x1b[?25h");
        let at = self.from;
        self.wait_for("H");
        let moved = String::from_utf8_lossy(&self.seen[at..self.from]).into_owned();
        let place = moved
            .strip_prefix("\x1b[")
            .and_then(|place| place.strip_suffix('H'))
            .and_then(|place| place.split_once(';'))
            .and_then(|(row, column)| Some((row.parse().ok()?, column.parse().ok()?)));
        place.unwrap_or_else(|| panic!("the cursor's move: {moved:?}"))
    }

    /// Sends `signal` to `pandra`, by the PID the test started.
    fn signal(&self, signal: Signal) {
        crate::runs::signal(&self.child, signal);
    }

    /// Types `keys` on the terminal.
    fn type_keys(&mut self, keys: &str) {
        self.keys.write_all(keys.as_bytes()).expect("type");
    }

    /// Waits for `pandra` to exit, within the test's patience, and returns its exit code and
    /// everything the terminal showed.
    fn wait_exit(mut self) -> (Option<i32>, String) {
        let status = loop {
            if let Some(status) = self.child.try_wait().expect("wait for pandra") {
                break status;
            }
            if Instant::now() >= self.deadline {
                let _ = self.child.kill();
                let _ = self.child.wait();
                panic!(
                    "pandra did not end\n{:?}",
                    String::from_utf8_lossy(&self.seen)
                );
            }
            if let Ok(chunk) = self.shown.recv_timeout(Duration::from_millis(50)) {
                self.seen.extend(chunk);
            }
        };
        // What it wrote last may still be on its way from the terminal.
        while let Ok(chunk) = self.shown.recv_timeout(Duration::from_millis(200)) {
            self.seen.extend(chunk);
        }
        (
            status.code(),
            String::from_utf8_lossy(&self.seen).into_owned(),
        )
    }
}

/// A row of [`pandra_alone_keeps_the_usage_error`]: one reason not to open the console.
struct Gate {
    row: &'static str,
    args: &'static [&'static str],
    env: &'static [(&'static str, &'static str)],
    streams: (Stream, Stream),
}

#[test]
fn pandra_alone_keeps_the_usage_error() {
    use Stream::{Redirected, Terminal};
    const TERM: (&str, &str) = ("TERM", "xterm-256color");
    let rows = [
        Gate {
            row: "stdin redirected",
            args: &[],
            env: &[TERM],
            streams: (Redirected, Terminal),
        },
        Gate {
            row: "stdout redirected",
            args: &[],
            env: &[TERM],
            streams: (Terminal, Redirected),
        },
        Gate {
            row: "--json",
            args: &["--json"],
            env: &[TERM],
            streams: (Terminal, Terminal),
        },
        Gate {
            row: "--no-interactive",
            args: &["--no-interactive"],
            env: &[TERM],
            streams: (Terminal, Terminal),
        },
        Gate {
            row: "PANDRA_NO_INTERACTIVE=1",
            args: &[],
            env: &[TERM, ("PANDRA_NO_INTERACTIVE", "1")],
            streams: (Terminal, Terminal),
        },
        Gate {
            row: "nested",
            args: &[],
            env: &[TERM, ("PANDRA_RUN_ID", "run-in-progress")],
            streams: (Terminal, Terminal),
        },
        Gate {
            row: "TERM=dumb",
            args: &[],
            env: &[("TERM", "dumb")],
            streams: (Terminal, Terminal),
        },
    ];
    let sandbox = Sandbox::new();
    for Gate {
        row,
        args,
        env,
        streams,
    } in rows
    {
        let (code, shown) = OnTerminal::start(&sandbox, args, env, streams).wait_exit();
        assert_eq!(code, Some(2), "{row}: {shown:?}");
        assert!(
            shown.contains("a subcommand is required"),
            "{row}: {shown:?}"
        );
        assert!(!shown.contains(ENTER_ALTERNATE), "{row}: {shown:?}");
    }
}

#[test]
fn pandra_alone_opens_the_console_on_a_terminal() {
    let sandbox = Sandbox::new();
    let mut console = OnTerminal::start(
        &sandbox,
        &[],
        &[("TERM", "xterm-256color")],
        (Stream::Terminal, Stream::Terminal),
    );
    console.wait_for(ENTER_ALTERNATE);
    console.wait_for("Sessions");
    console.wait_for("Agents");
    console.type_keys("q");
    let (code, shown) = console.wait_exit();
    assert_eq!(code, Some(0), "{shown:?}");
    let after = shown
        .rfind("Sessions")
        .map_or("", |at| &shown[at..])
        .to_owned();
    assert!(after.contains(LEAVE_ALTERNATE), "{shown:?}");
}

#[test]
fn a_signal_restores_the_terminal() {
    let sandbox = Sandbox::new();
    for (row, signal, exit) in [("SIGTERM", Signal::TERM, 143), ("SIGHUP", Signal::HUP, 129)] {
        let mut console = OnTerminal::start(
            &sandbox,
            &[],
            &[("TERM", "xterm-256color")],
            (Stream::Terminal, Stream::Terminal),
        );
        console.wait_for("Sessions");
        let modes = tcgetattr(&console.own_end).expect("the terminal's modes");
        assert!(
            !modes.local_modes.contains(LocalModes::ICANON),
            "{row}: raw mode"
        );
        let before = console.seen.len();
        console.signal(signal);
        let own_end = console.own_end.try_clone().expect("a copy of the terminal");
        let (code, shown) = console.wait_exit();
        assert_eq!(code, Some(exit), "{row}: {shown:?}");
        let after = String::from_utf8_lossy(&shown.as_bytes()[before..]).into_owned();
        assert!(after.contains(LEAVE_ALTERNATE), "{row}: {after:?}");
        assert!(after.contains("\x1b[?25h"), "{row}: {after:?}");
        assert!(after.contains(MOUSE_OFF), "{row}: {after:?}");
        let modes = tcgetattr(&own_end)
            .expect("the terminal's modes")
            .local_modes;
        assert!(
            modes.contains(LocalModes::ICANON | LocalModes::ECHO),
            "{row}: {modes:?}"
        );
    }
}

#[test]
fn a_field_shows_the_terminals_cursor_until_it_closes() {
    let sandbox = Sandbox::new();
    let mut console = OnTerminal::start(
        &sandbox,
        &[],
        &[("TERM", "xterm-256color")],
        (Stream::Terminal, Stream::Terminal),
    );
    console.wait_for("Agents");
    console.type_keys("p");
    console.wait_for("Reference");
    // The frame that draws the field shows the cursor, after its cells.
    console.cursor_shown();
    let typed = console.from;
    console.type_keys("YZ");
    console.wait_for("Z");
    let drawn = String::from_utf8_lossy(&console.seen[typed..console.from]).into_owned();
    let z = drawn_at(&drawn).expect("the frame draws Z after moving to its cell");
    let after = console.cursor_shown();
    assert_eq!(after, (z.0, z.1 + 1), "after the text");
    console.type_keys("\x1b[D");
    // A redraw for a load that ends before the console takes the key leaves the cursor in place.
    let mut moved = console.cursor_shown();
    while moved == after {
        moved = console.cursor_shown();
    }
    assert_eq!(moved, z, "over the last character");
    console.type_keys("\x1b");
    // The frame after the pull is cancelled hides it again.
    console.wait_for("\x1b[?25l");
    console.type_keys("q");
    let (code, shown) = console.wait_exit();
    assert_eq!(code, Some(0), "{shown:?}");
}

/// The row and column the terminal draws the first `Z` of `frame` in: each move sets the place,
/// each other sequence, such as a color, takes none, and each character drawn takes a column.
fn drawn_at(frame: &str) -> Option<(u16, u16)> {
    let mut place = None;
    let mut chars = frame.chars();
    while let Some(c) = chars.next() {
        match c {
            '\x1b' => {
                let mut sequence = String::new();
                for c in chars.by_ref() {
                    sequence.push(c);
                    if c.is_ascii_alphabetic() || c == '~' {
                        break;
                    }
                }
                if let Some(moved) = sequence.strip_prefix('[').and_then(|s| s.strip_suffix('H')) {
                    let (row, column) = moved.split_once(';')?;
                    place = Some((row.parse().ok()?, column.parse().ok()?));
                }
            }
            'Z' => return place,
            _ => place = place.map(|(row, column): (u16, u16)| (row, column + 1)),
        }
    }
    None
}

/// The rows of a terminal of `size` once it drew `drawn`: each move sets the place, a clear
/// blanks every cell, each other sequence, such as a color, takes none, and each character drawn
/// takes a column.
fn screen(drawn: &str, (width, height): (u16, u16)) -> Vec<String> {
    let blank = || vec![vec![' '; usize::from(width)]; usize::from(height)];
    let mut cells = blank();
    let (mut row, mut column) = (0, 0);
    let mut chars = drawn.chars();
    while let Some(c) = chars.next() {
        if c != '\x1b' {
            if let Some(cell) = cells.get_mut(row).and_then(|cells| cells.get_mut(column)) {
                *cell = c;
            }
            column += 1;
            continue;
        }
        let mut sequence = String::new();
        for c in chars.by_ref() {
            sequence.push(c);
            if c.is_ascii_alphabetic() || c == '~' {
                break;
            }
        }
        if sequence == "[2J" {
            cells = blank();
        } else if let Some((to_row, to_column)) = sequence
            .strip_prefix('[')
            .and_then(|moved| moved.strip_suffix('H'))
            .and_then(|moved| moved.split_once(';'))
            .and_then(|(r, c)| Some((r.parse::<usize>().ok()?, c.parse::<usize>().ok()?)))
        {
            (row, column) = (to_row.saturating_sub(1), to_column.saturating_sub(1));
        }
    }
    cells
        .into_iter()
        .map(|row| row.into_iter().collect())
        .collect()
}

/// The configuration file of the sandbox, holding `text`.
fn configure(sandbox: &Sandbox, text: &str) {
    let dir = sandbox.root.path().join("config/pandra");
    fs::create_dir_all(&dir).expect("create the configuration's directory");
    fs::write(dir.join("config.toml"), text).expect("write the configuration");
}

#[test]
fn the_console_reports_the_mouse_unless_the_file_turns_it_off() {
    for (row, file, reports) in [
        ("default", "", true),
        ("mouse = false", "[console]\nmouse = false\n", false),
    ] {
        let sandbox = Sandbox::new();
        configure(&sandbox, file);
        let mut console = OnTerminal::start(
            &sandbox,
            &[],
            &[("TERM", "xterm-256color")],
            (Stream::Terminal, Stream::Terminal),
        );
        console.wait_for(ENTER_ALTERNATE);
        console.wait_for("Sessions");
        console.type_keys("q");
        let (code, shown) = console.wait_exit();
        assert_eq!(code, Some(0), "{row}: {shown:?}");
        let opened = shown.find(ENTER_ALTERNATE).expect("the alternate screen");
        assert_eq!(
            shown[opened..].contains(MOUSE_ON),
            reports,
            "{row}: {shown:?}"
        );
        if reports {
            let last = shown.rfind("Sessions").expect("the last frame");
            assert!(shown[last..].contains(MOUSE_OFF), "{row}: {shown:?}");
        }
    }
}

#[test]
fn a_click_reaches_the_console() {
    // A press and a release on the top border of Secrets, row 20 counted from 1, at 80 by 24
    // with each panel 5 rows high from the top and 4 after.
    let click = "\x1b[<0;3;20M\x1b[<0;3;20m";
    for (row, file) in [
        ("default", ""),
        ("mouse = false", "[console]\nmouse = false\n"),
    ] {
        let sandbox = Sandbox::new();
        configure(&sandbox, file);
        let mut console = OnTerminal::start_sized(
            &sandbox,
            sandbox.root.path(),
            (&[], &[("TERM", "xterm-256color")]),
            (Stream::Terminal, Stream::Terminal),
            (80, 24),
        );
        console.wait_for("┏[2] Agents");
        console.wait_for("Secrets");
        console.type_keys(click);
        if file.is_empty() {
            console.wait_for("┏[5] Secrets");
        } else {
            // Read after the click, the keys pop-up shows that the click was read and did
            // nothing: Agents keeps the focus once it closes.
            console.type_keys("?");
            console.wait_for("Keys");
            console.type_keys("\x1b");
            console.wait_for("┏[2] Agents");
        }
        console.type_keys("q");
        let (code, shown) = console.wait_exit();
        assert_eq!(code, Some(0), "{row}: {shown:?}");
    }
}

/// An editor script at `dir/name` that runs `body`, and `$VISUAL` naming it, quoted for the shell
/// that `config edit` runs it with.
fn editor(dir: &std::path::Path, name: &str, body: &str) -> String {
    use std::os::unix::fs::PermissionsExt as _;

    let path = dir.join(name);
    fs::write(&path, format!("#!/bin/sh\n{body}\n")).expect("write the editor");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("make it runnable");
    shlex::try_quote(path.to_str().expect("a UTF-8 path"))
        .expect("a quotable path")
        .into_owned()
}

#[test]
fn the_editor_gets_the_terminal_and_the_console_comes_back() {
    let sandbox = Sandbox::new();
    let root = sandbox.root.path();
    let marker = root.join("edited");
    let visual = editor(root, "my editor", "printf 'EDITOR RAN\\n'\n: > \"$MARKER\"");
    // A global option the console was given goes to the command, and shows in its line.
    let mut console = OnTerminal::start(
        &sandbox,
        &["--offline"],
        &[
            ("TERM", "xterm-256color"),
            ("PATH", "/usr/bin:/bin"),
            ("VISUAL", &visual),
            ("MARKER", marker.to_str().expect("a UTF-8 path")),
        ],
        (Stream::Terminal, Stream::Terminal),
    );
    console.wait_for("Sessions");
    console.type_keys("e");
    // The editor gets the terminal without mouse reporting.
    console.wait_for(MOUSE_OFF);
    console.wait_for("pandra --offline config edit");
    console.wait_for("EDITOR RAN");
    console.wait_for("Press Enter to return to the console");
    assert!(marker.exists(), "the editor ran");
    // The return line takes what is typed up to Enter: a console that came back without waiting
    // would close on this `q`. Its line ends once the key is read, so the next text on the main
    // screen, a second handoff's line or the shell's prompt, starts a line of its own.
    console.type_keys("q\r");
    console.wait_for(&format!("\r\n{ENTER_ALTERNATE}"));
    // Cleared, since the first frame back draws only the cells that are not blank.
    console.wait_for("\x1b[2J");
    console.wait_for(MOUSE_ON);
    console.wait_for("Agents");
    console.type_keys("?");
    console.wait_for("Keys");
    console.type_keys("q");
    console.type_keys("q");
    let (code, shown) = console.wait_exit();
    assert_eq!(code, Some(0), "{shown:?}");
}

#[test]
fn a_signal_during_a_handoff_writes_no_console_sequence() {
    let sandbox = Sandbox::new();
    let root = sandbox.root.path();
    let started = root.join("started");
    // The editor waits while its terminal and the sandbox last: the test's process closing the
    // emulator's end hangs the terminal up, even when the test is killed mid-run, and dropping the
    // sandbox removes `started` for good. A file written to release it would go with the sandbox,
    // often before the editor looked.
    let visual = editor(
        root,
        "waiting editor",
        ": > \"$STARTED\"\nwhile [ -t 0 ] && [ -e \"$STARTED\" ]; do sleep 0.05; done",
    );
    let mut console = OnTerminal::start(
        &sandbox,
        &[],
        &[
            ("TERM", "xterm-256color"),
            ("PATH", "/usr/bin:/bin"),
            ("VISUAL", &visual),
            ("STARTED", started.to_str().expect("a UTF-8 path")),
        ],
        (Stream::Terminal, Stream::Terminal),
    );
    console.wait_for("Sessions");
    console.type_keys("e");
    console.wait_for("pandra config edit");
    let deadline = Instant::now() + PATIENCE;
    while !started.exists() {
        assert!(Instant::now() < deadline, "the editor never started");
        thread::sleep(Duration::from_millis(10));
    }
    let before = console.seen.len();
    console.signal(Signal::TERM);
    let (code, shown) = console.wait_exit();
    assert_eq!(code, Some(143), "{shown:?}");
    let after = String::from_utf8_lossy(&shown.as_bytes()[before..]).into_owned();
    assert!(!after.contains(LEAVE_ALTERNATE), "{after:?}");
}

#[test]
fn ctrl_c_at_the_return_line_closes_the_console() {
    let sandbox = Sandbox::new();
    let visual = editor(sandbox.root.path(), "editor", "exit 0");
    let mut console = OnTerminal::start(
        &sandbox,
        &[],
        &[
            ("TERM", "xterm-256color"),
            ("PATH", "/usr/bin:/bin"),
            ("VISUAL", &visual),
        ],
        (Stream::Terminal, Stream::Terminal),
    );
    console.wait_for("Sessions");
    console.type_keys("e");
    console.wait_for("Press Enter to return to the console");
    // Raw mode is on before the line shows, so a Ctrl-C typed at once is a key, never a SIGINT
    // of a terminal that would still be cooked.
    let modes = tcgetattr(&console.own_end).expect("the terminal's modes");
    assert!(
        !modes.local_modes.contains(LocalModes::ISIG),
        "raw at the line"
    );
    console.type_keys("\x03");
    let (code, shown) = console.wait_exit();
    assert_eq!(code, Some(0), "{shown:?}");
    let after = shown.rfind("Press Enter").map_or("", |at| &shown[at..]);
    assert!(
        after.starts_with(&format!("{PRESS_ENTER}\r\n")),
        "{after:?}"
    );
    assert!(after.contains(LEAVE_ALTERNATE), "{after:?}");
}

#[test]
fn ctrl_c_ends_a_followed_log_not_the_console() {
    // A run that records its prompt, then waits until it is interrupted, as the log's tests run.
    let mut scenario = Scenario::slow_until_interrupt().with_transcript();
    let acked = scenario
        .steps
        .iter()
        .position(|step| matches!(step, Step::Expect { ack: Some(ack), .. } if ack == PROMPT_ACK))
        .expect("the scenario takes the prompt");
    scenario.steps.insert(
        acked + 1,
        Step::AppendFile {
            path: "${env:CLAUDE_CONFIG_DIR}/projects/pandra/${arg:--session-id|--resume}.jsonl"
                .to_owned(),
            text: serde_json::json!({
                "type": "user",
                "timestamp": "${now}",
                "message": {"role": "user", "content": "hi"},
            })
            .to_string(),
        },
    );
    let fixture = RunFixture::new(&scenario);
    let run = fixture.spawn(["run", ".", "--prompt", "hi"]);
    fixture.harness.wait_for(PROMPT_ACK, PATIENCE);
    let path = fixture
        .harness
        .path_dir()
        .to_str()
        .expect("UTF-8")
        .to_owned();
    let mut console = OnTerminal::start_in(
        &fixture.sandbox,
        &fixture.project,
        &[],
        &[("TERM", "xterm-256color"), ("PATH", &path)],
        (Stream::Terminal, Stream::Terminal),
    );
    console.wait_for("Sessions");
    console.type_keys("1");
    console.wait_for("active");
    console.type_keys("l");
    console.wait_for("--follow");
    console.wait_for("#1 > ");
    // The terminal's Ctrl-C, which the test's terminal, the controlling terminal of no process,
    // cannot send: SIGINT to the console's process, which runs the log.
    console.signal(Signal::INT);
    console.wait_for("Press Enter to return to the console");
    console.type_keys("\r");
    console.wait_for(ENTER_ALTERNATE);
    console.wait_for("Sessions");
    console.type_keys("q");
    let (code, shown) = console.wait_exit();
    signal(&run, Signal::INT);
    run.wait_with_output().expect("wait for the run");
    assert_eq!(code, Some(0), "{shown:?}");
}

#[test]
fn a_run_hands_the_terminal_to_the_harness_and_comes_back() {
    // A TUI that shows one line, writes its transcript, and exits.
    let tui = Scenario {
        version: "2.1.295 (Claude Code)".to_owned(),
        steps: vec![Step::EmitRaw("FAKE-TUI: ran".to_owned()), Step::Exit(0)],
    }
    .with_transcript();
    let fixture = RunFixture::new(&tui);
    let path = fixture
        .harness
        .path_dir()
        .to_str()
        .expect("UTF-8")
        .to_owned();
    let mut console = OnTerminal::start_in(
        &fixture.sandbox,
        &fixture.project,
        &[],
        &[("TERM", "xterm-256color"), ("PATH", &path)],
        (Stream::Terminal, Stream::Terminal),
    );
    console.wait_for("Sessions");
    // The local project's row comes first, its tree in the main pane.
    console.wait_for("Approval");
    console.type_keys("\r");
    // The main pane's first row, the summary, is drawn again as it is selected.
    console.wait_for("ready");
    console.type_keys("r");
    console.wait_for("pandra run . --tui");
    console.wait_for("FAKE-TUI: ran");
    console.wait_for("pandra resume ");
    console.wait_for("Press Enter to return to the console");
    console.type_keys("\r");
    console.wait_for(ENTER_ALTERNATE);
    console.wait_for("Approval");
    console.type_keys("q");
    let (code, shown) = console.wait_exit();
    assert_eq!(code, Some(0), "{shown:?}");
    // The version probes aside, the harness ran once, as the TUI.
    let invocations: Vec<_> = fixture
        .harness
        .invocations()
        .into_iter()
        .filter(|invocation| !invocation.argv.iter().any(|arg| arg == "--version"))
        .collect();
    assert_eq!(invocations.len(), 1, "{invocations:?}");
    assert_eq!(
        fs::canonicalize(&invocations[0].cwd).expect("the harness's directory"),
        fs::canonicalize(&fixture.project).expect("the console's directory")
    );
}
