//! What the console's tests share: a context in temporary user directories, a console drawn on
//! ratatui's test backend, and a screen whose loads and changes a test holds and releases.

use std::collections::VecDeque;
use std::fs;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pandra_fs::CancelToken;
use pandra_ops::testing::ContextBuilder;
use pandra_ops::{
    BuildOutput, BuildRequest, Context, ContextOptions, EventSink, InitRequest, Interaction,
    LoadRequest, LockfileMode, agent_load, build, init,
};
use pandra_protocol::{Event, LocalName};
use pandra_test_support::{FakeReleaseServer, HarnessFixture, Scenario, TempDir};
use ratatui::Frame;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::{Position, Rect};
use ratatui::text::Line;

use crate::app::App;
use crate::jobs::{self, Job, JobOutput, Jobs};
use crate::prompter::ConsolePrompter;
use crate::screen::{Action, KeyHint, Screen};
use crate::sections::{Panel, Section};
use crate::style::{Coloring, Styles};
use crate::text::Naming;

mod fixtures;

pub(crate) use fixtures::{
    artifact, package_of, pull_default_branch, pull_git_agent, serve_git_agent, serve_git_agent_in,
    serving,
};

/// How long a test waits for a job before it fails.
pub(crate) const PATIENCE: Duration = Duration::from_secs(20);

/// Temporary user directories, with no configuration file until a test writes one.
pub(crate) struct Sandbox {
    pub(crate) root: TempDir,
    /// The fake keychain's program, once [`Sandbox::keychain`] made one.
    keychain: Option<PathBuf>,
    /// The variables every context of the sandbox has besides its directories.
    vars: Vec<(String, String)>,
    /// The server every vendor's releases come from, once [`Sandbox::releases`] named one.
    releases: Option<String>,
    /// The operations' limits of every context, once [`Sandbox::limits`] set them.
    limits: Option<pandra_ops::OperationLimits>,
    /// Whether every context reads no configuration file, as `--no-config` says.
    no_config: bool,
}

impl Sandbox {
    pub(crate) fn new() -> Self {
        let root = TempDir::new();
        for dir in ["home", "config", "data", "cache"] {
            fs::create_dir(root.path().join(dir)).expect("create a user directory");
        }
        Self {
            root,
            keychain: None,
            vars: Vec::new(),
            releases: None,
            limits: None,
            no_config: false,
        }
    }

    /// Has every context of the sandbox read no configuration file from now on, as `--no-config`
    /// says.
    pub(crate) fn no_config(&mut self) {
        self.no_config = true;
    }

    /// Gives every context of the sandbox `limits` from now on.
    pub(crate) fn limits(&mut self, limits: pandra_ops::OperationLimits) {
        self.limits = Some(limits);
    }

    /// Gives every context of the sandbox the variable `name` from now on.
    pub(crate) fn var(&mut self, name: &str, value: &str) {
        self.vars.push((name.to_owned(), value.to_owned()));
    }

    /// Has every context of the sandbox download each vendor's releases from `server`, trusting
    /// its certificate, from now on.
    pub(crate) fn releases(&mut self, server: &FakeReleaseServer) {
        let ca = server.ca_file();
        self.var("SSL_CERT_FILE", ca.to_str().expect("a UTF-8 path"));
        self.releases = Some(server.base_url());
    }

    /// Gives every context of the sandbox a fake keychain from now on.
    pub(crate) fn keychain(&mut self) -> Keychain {
        let (keychain, program) = Keychain::install(&self.root.path().join("keychain"));
        self.keychain = Some(program);
        keychain
    }

    /// Writes the user's configuration file and returns its path.
    pub(crate) fn config(&self, text: &str) -> PathBuf {
        let dir = self.root.path().join("config/pandra");
        fs::create_dir_all(&dir).expect("create the configuration directory");
        let path = dir.join("config.toml");
        fs::write(&path, text).expect("write the configuration");
        path
    }

    /// A context in the sandbox's directories.
    pub(crate) fn context(&self) -> Context {
        self.context_in(self.root.path())
    }

    /// A context in the sandbox's directories whose current directory is `dir`, with the
    /// sandbox's `bin` as `PATH`.
    pub(crate) fn context_in(&self, dir: &Path) -> Context {
        self.builder(dir).build().expect("a context")
    }

    fn builder(&self, dir: &Path) -> ContextBuilder {
        let root = self.root.path();
        ContextBuilder::new(dir)
            // The console asks on its own screen, as the binary's context says.
            .options(ContextOptions {
                interaction: Interaction::Terminal,
                keychain_program: self.keychain.clone(),
                harness_releases_base: self.releases.clone(),
                limits: self.limits.unwrap_or_default(),
                no_config: self.no_config,
                ..ContextOptions::default()
            })
            .vars([
                ("HOME", root.join("home")),
                ("XDG_CONFIG_HOME", root.join("config")),
                ("XDG_DATA_HOME", root.join("data")),
                ("XDG_CACHE_HOME", root.join("cache")),
                ("PATH", root.join("bin")),
            ])
            .vars(
                self.vars
                    .iter()
                    .map(|(name, value)| (name.clone(), PathBuf::from(value))),
            )
    }

    /// Installs the fake harness as Claude Code on the sandbox's `PATH`.
    pub(crate) fn harness(&self) -> HarnessFixture {
        self.harness_playing(&Scenario::answer("ok"))
    }

    /// Installs the fake harness as Claude Code on the sandbox's `PATH`, playing `scenario`.
    pub(crate) fn harness_playing(&self, scenario: &Scenario) -> HarnessFixture {
        let bin = self.root.path().join("bin");
        fs::create_dir_all(&bin).expect("create the harness directory");
        HarnessFixture::install(&bin, scenario)
    }

    /// The built `pandra` with `args`, run in `dir` with the sandbox's directories and `PATH`, its
    /// streams closed.
    pub(crate) fn pandra(&self, dir: &Path, args: &[&str]) -> std::process::Command {
        let root = self.root.path();
        let mut command = std::process::Command::new(pandra_test_support::workspace_bin("pandra"));
        command
            .args(args)
            .current_dir(dir)
            .env_clear()
            .env("HOME", root.join("home"))
            .env("XDG_CONFIG_HOME", root.join("config"))
            .env("XDG_DATA_HOME", root.join("data"))
            .env("XDG_CACHE_HOME", root.join("cache"))
            .env("PATH", root.join("bin"))
            .envs(self.vars.iter().map(|(name, value)| (name, value)))
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        command
    }

    /// A project `name` in the sandbox with `tables` after what `pandra init` writes, built into
    /// the store as the local name `name`; returns its directory.
    pub(crate) fn project(&self, name: &str, tables: &str) -> PathBuf {
        let dir = self.root.path().join(name);
        fs::create_dir(&dir).expect("create the project directory");
        let cx = self.context_in(&dir);
        block_on(init(&cx, InitRequest::default())).expect("init");
        let definition = dir.join("pandra.toml");
        let mut text = fs::read_to_string(&definition).expect("read pandra.toml");
        text.push_str(tables);
        fs::write(&definition, text).expect("write pandra.toml");
        block_on(build(
            &cx,
            BuildRequest {
                project: None,
                output: BuildOutput::Store {
                    name: Some(LocalName::try_new(name).expect("a name")),
                },
                lockfile: LockfileMode::Update,
            },
        ))
        .expect("build");
        dir
    }

    /// A copy of the project in `dir`, with other instructions, written to a file and loaded
    /// into the store as `name`, a package that needs approval. It is another package than the
    /// project's build, which a load of the same digest would rename.
    pub(crate) fn load(&self, dir: &Path, name: &str) {
        let copy = self.root.path().join(format!("{name}.source"));
        fs::create_dir(&copy).expect("create the copy");
        fs::copy(dir.join("pandra.toml"), copy.join("pandra.toml")).expect("copy pandra.toml");
        if dir.join("pandra.lock").exists() {
            fs::copy(dir.join("pandra.lock"), copy.join("pandra.lock")).expect("copy pandra.lock");
        }
        fs::write(copy.join("instructions.md"), "Loaded.\n").expect("write the instructions");
        let cx = self.context_in(&copy);
        let file = self.root.path().join(format!("{name}.agent.tar"));
        block_on(build(
            &cx,
            BuildRequest {
                project: None,
                output: BuildOutput::File(file.clone()),
                lockfile: LockfileMode::Frozen,
            },
        ))
        .expect("build the file");
        block_on(agent_load(
            &cx,
            LoadRequest {
                file,
                name: Some(LocalName::try_new(name).expect("a name")),
            },
        ))
        .expect("load");
    }

    /// A console in the sandbox, with color or without as `coloring` says, once every panel and the main pane have loaded.
    pub(crate) fn app(&self, coloring: Coloring) -> App {
        self.app_in(self.root.path(), coloring)
    }

    /// A console opened in `dir`, once every panel and the main pane have loaded.
    pub(crate) fn app_in(&self, dir: &Path, coloring: Coloring) -> App {
        let mut app = app_in(self.context_in(dir), coloring);
        idle(&mut app);
        app
    }

    /// A console in the sandbox with color on, focused on `section`'s panel and loaded.
    pub(crate) fn app_on(&self, section: Section) -> App {
        let mut app = self.app(Coloring::On);
        focus_panel(&mut app, section);
        app
    }
}

mod keychain;
mod tables;
pub(crate) use keychain::Keychain;
pub(crate) use tables::table;

/// A sandbox with the agent `notifier`, its project with `tables` added, and `TOK` set.
pub(crate) fn notifier(tables: &str) -> Sandbox {
    let mut sandbox = Sandbox::new();
    sandbox.var("TOK", "dummy-tok");
    sandbox.project("notifier", tables);
    sandbox.config("");
    sandbox
}

/// The user's configuration file as it is now.
pub(crate) fn file(sandbox: &Sandbox) -> String {
    fs::read_to_string(sandbox.root.path().join("config/pandra/config.toml"))
        .expect("read the configuration")
}

/// Runs `future` to its end on a runtime of its own, as a job's thread does.
pub(crate) fn block_on<T>(future: impl Future<Output = T>) -> T {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a runtime")
        .block_on(future)
}

/// A console whose operations run in `cx`, and a copy of every event they emit.
pub(crate) fn app_observed(cx: Context, coloring: Coloring) -> (App, Receiver<Event>) {
    let (copies, observed) = mpsc::channel();
    let (sink, events) = jobs::events();
    let sink: Arc<dyn EventSink> = Arc::new(Tee {
        sink,
        copies: Mutex::new(copies),
    });
    let (prompter, prompts) = ConsolePrompter::new();
    let cx = cx.with_events(sink);
    let jobs = Jobs::new(cx, prompter, CancelToken::new());
    let panels = Section::ALL.map(Section::panel).into();
    (App::new(jobs, events, prompts, coloring, panels), observed)
}

/// An event sink that gives the console each event and the test a copy.
struct Tee {
    sink: Arc<dyn EventSink>,
    copies: Mutex<Sender<Event>>,
}

impl std::fmt::Debug for Tee {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Tee")
    }
}

impl EventSink for Tee {
    fn emit(&self, event: Event) {
        let _ = self.copies.lock().expect("the copies").send(event.clone());
        self.sink.emit(event);
    }
}

/// A console whose operations run in `cx`.
pub(crate) fn app_in(cx: Context, coloring: Coloring) -> App {
    let (sink, events) = jobs::events();
    let (prompter, prompts) = ConsolePrompter::new();
    let cx = cx.with_events(sink);
    let jobs = Jobs::new(cx, prompter, CancelToken::new());
    let panels = Section::ALL.map(Section::panel).into();
    App::new(jobs, events, prompts, coloring, panels)
}

/// `code` typed without a modifier.
pub(crate) fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

/// Types each character of `text`.
pub(crate) fn type_text(app: &mut App, text: &str) {
    for c in text.chars() {
        app.key(key(KeyCode::Char(c)));
    }
}

/// Answers a field with `text`, which replaces what the field starts with; an empty `text`
/// answers what the field holds, its default or its current value.
pub(crate) fn answer_field(app: &mut App, text: &str) {
    if !text.is_empty() {
        app.key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
        type_text(app, text);
    }
    app.key(key(KeyCode::Enter));
}

/// Moves the list asked down to the row holding `row`, and chooses it.
pub(crate) fn choose(app: &mut App, row: &str) {
    for _ in 0..30 {
        let cursor = cursor_line(app);
        if cursor.as_deref().is_some_and(|line| line.contains(row)) {
            app.key(key(KeyCode::Enter));
            return;
        }
        app.key(key(KeyCode::Down));
    }
    panic!("no row holds {row}: {}", shown(app));
}

/// Owned cells of a table row.
pub(crate) fn row(cells: &[&str]) -> Vec<String> {
    cells.iter().map(|&cell| cell.to_owned()).collect()
}

/// Waits for the next job to finish and gives its result to its screen.
pub(crate) fn settle(app: &mut App) {
    assert!(app.receive(PATIENCE), "no job finished");
}

/// Gives each job's result to its screen until no job runs, such as the loads of the main pane
/// following a panel or of every panel after a change.
pub(crate) fn idle(app: &mut App) {
    let deadline = std::time::Instant::now() + PATIENCE;
    while app.busy() {
        assert!(std::time::Instant::now() < deadline, "a job still runs");
        app.receive(Duration::from_millis(20));
    }
}

/// Focuses the panel of `section` by its number, shows `section`'s tab with `]`, and waits for
/// what that reads.
pub(crate) fn focus_panel(app: &mut App, section: Section) {
    let panel = Panel::of(section);
    let digit =
        char::from_digit(u32::try_from(panel.index()).expect("a digit"), 10).expect("a digit");
    app.key(key(KeyCode::Char(digit)));
    for _ in panel.sections() {
        if app.panes.followed() == section {
            break;
        }
        app.key(key(KeyCode::Char(']')));
    }
    assert_eq!(app.panes.followed(), section, "the tab of {section:?}");
    idle(app);
}

/// The panel the main pane follows.
fn panel(app: &App) -> &crate::panes::Pane {
    app.panes.panel(app.panes.followed())
}

/// Moves the focused panel's selection to the row whose item names `text`, and waits for the
/// main pane's view of it.
pub(crate) fn select_row(app: &mut App, text: &str) {
    let wanted = format!("{text:?}");
    let (at, of) = panel(app).screen.position().expect("a panel with rows");
    for _ in 1..at {
        app.key(key(KeyCode::Up));
    }
    for _ in 0..of {
        if panel(app).screen.item().is_some_and(|item| match item {
            // A harness's row names its kind.
            crate::item::Item::Harness(row) => row.kind.as_str() == text,
            _ => format!("{item:?}").contains(&wanted),
        }) {
            idle(app);
            return;
        }
        app.key(key(KeyCode::Down));
    }
    panic!("no row of {text}");
}

/// Focuses the main pane, as Enter on a panel's row does.
pub(crate) fn open_main(app: &mut App) {
    app.key(key(KeyCode::Enter));
    idle(app);
}

/// Takes what the jobs send, a little at a time, until `shown` holds for the console drawn on 160
/// by 60, as the console's loop does between its keys.
pub(crate) fn wait_until(app: &mut App, shown: impl Fn(&str) -> bool) {
    let deadline = std::time::Instant::now() + PATIENCE;
    loop {
        let screen = text(&drawn(app, 160, 60));
        if shown(&screen) {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "never shown: {screen}"
        );
        app.receive(Duration::from_millis(10));
    }
}

/// Takes what the jobs send until the console, drawn on 160 by 60 with color, shows an error's
/// message, red and bold, as the error pop-up and a screen's error show it.
pub(crate) fn wait_for_error(app: &mut App) {
    use ratatui::style::{Color, Modifier};
    let deadline = std::time::Instant::now() + PATIENCE;
    loop {
        let buffer = drawn(app, 160, 60);
        if buffer.content().iter().any(|cell| {
            cell.fg == Color::Red && cell.modifier.contains(Modifier::BOLD) && cell.symbol() != " "
        }) {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "no error shown: {}",
            text(&buffer)
        );
        app.receive(Duration::from_millis(10));
    }
}

/// What a step of a walk does once its question shows.
pub(crate) enum Do {
    /// Moves down this many rows, then Enter.
    Choose(usize),
    /// Moves down to the row holding the text, then Enter.
    Pick(&'static str),
    /// Answers a field with the text, as [`answer_field`] does.
    Type(&'static str),
    /// `y` and Enter at a yes or no question.
    Yes,
}

/// Answers each question once the text it waits for shows.
pub(crate) fn walk(app: &mut App, steps: &[(&str, Do)]) {
    for (question, step) in steps {
        wait_until(app, |shown| shown.contains(question));
        match step {
            Do::Choose(down) => {
                for _ in 0..*down {
                    app.key(key(KeyCode::Down));
                }
                app.key(key(KeyCode::Enter));
            }
            Do::Pick(row) => {
                for _ in 0..30 {
                    if crate::testing::cursor_line(app).is_some_and(|line| line.contains(row)) {
                        break;
                    }
                    app.key(key(KeyCode::Down));
                }
                app.key(key(KeyCode::Enter));
            }
            Do::Type(text) => answer_field(app, text),
            Do::Yes => confirm(app),
        }
    }
}

/// Selects the choice that answers yes at a yes or no question with `y`, then answers with Enter.
pub(crate) fn confirm(app: &mut App) {
    app.key(key(KeyCode::Char('y')));
    app.key(key(KeyCode::Enter));
}

/// Draws `draw` on a test terminal of `width` by `height` and returns its buffer.
pub(crate) fn render(width: u16, height: u16, draw: impl FnOnce(&mut Frame<'_>)) -> Buffer {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("a test terminal");
    terminal.draw(draw).expect("draw");
    terminal.backend().buffer().clone()
}

/// Draws `screen` across `width` by `height` with `coloring`.
pub(crate) fn render_screen(
    screen: &dyn Screen,
    width: u16,
    height: u16,
    coloring: Coloring,
) -> Buffer {
    let styles = Styles::new(coloring);
    render(width, height, |frame| {
        screen.draw(frame, frame.area(), &styles);
    })
}

/// The console drawn on a terminal of `width` by `height`, its panels' columns fitted to it first
/// as the console's loop fits them.
pub(crate) fn drawn(app: &mut App, width: u16, height: u16) -> Buffer {
    app.fit(Rect::new(0, 0, width, height));
    render(width, height, |frame| app.draw(frame))
}

/// The whole console as text on a 160 by 60 terminal.
pub(crate) fn shown(app: &mut App) -> String {
    text(&drawn(app, 160, 60))
}

/// The bottom line of the console drawn on `width` by `height`.
pub(crate) fn bottom_line_at(app: &mut App, width: u16, height: u16) -> String {
    lines(&drawn(app, width, height))
        .pop()
        .expect("a bottom line")
}

/// The console drawn as [`drawn`] draws it, and where the terminal shows its cursor; `None` when
/// the frame hides it.
pub(crate) fn drawn_cursor(app: &mut App, width: u16, height: u16) -> (Buffer, Option<Position>) {
    app.fit(Rect::new(0, 0, width, height));
    let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("a test terminal");
    terminal.draw(|frame| app.draw(frame)).expect("draw");
    let backend = terminal.backend();
    let cursor = backend.cursor_visible().then(|| backend.cursor_position());
    (backend.buffer().clone(), cursor)
}

/// The cell of `buffer` under `cursor`, and the text of its row left of it.
pub(crate) fn at_cursor(buffer: &Buffer, cursor: Position) -> (String, String) {
    let left: String = (buffer.area.left()..cursor.x)
        .map(|x| buffer[(x, cursor.y)].symbol())
        .collect();
    (buffer[(cursor.x, cursor.y)].symbol().to_owned(), left)
}

/// The rows of `buffer` as text, each without its trailing spaces.
pub(crate) fn lines(buffer: &Buffer) -> Vec<String> {
    let area = buffer.area;
    (area.top()..area.bottom())
        .map(|y| {
            let row: String = (area.left()..area.right())
                .map(|x| buffer[(x, y)].symbol())
                .collect();
            row.trim_end().to_owned()
        })
        .collect()
}

/// The rows of `buffer` inside the border of `area`, each without its trailing spaces.
pub(crate) fn inside(buffer: &Buffer, area: Rect) -> Vec<String> {
    (area.top() + 1..area.bottom().saturating_sub(1))
        .map(|y| {
            let row: String = (area.left() + 1..area.right().saturating_sub(1))
                .map(|x| buffer[(x, y)].symbol())
                .collect();
            row.trim_end().to_owned()
        })
        .collect()
}

/// The rows inside the main pane of the console drawn on 120 by 40.
pub(crate) fn main_lines(app: &mut App) -> Vec<String> {
    main_lines_at(app, 120, 40)
}

/// The rows inside the main pane of the console drawn on `width` by `height`.
pub(crate) fn main_lines_at(app: &mut App, width: u16, height: u16) -> Vec<String> {
    let area = Rect::new(0, 0, width, height);
    let main = crate::layout::arrange(area, &app.panes.view(app.mode)).main;
    inside(&drawn(app, area.width, area.height), main)
}

/// Whether the main pane of the console drawn on 120 by 40 underlines the first cell of `text`
/// on the first row inside it that starts with `row`, its `!` mark and indentation aside.
pub(crate) fn underlined(app: &mut App, row: &str, text: &str) -> bool {
    main_modifier(app, row, text).contains(ratatui::style::Modifier::UNDERLINED)
}

/// Whether the main pane of the console drawn on 120 by 40 dims the first cell of `text` on the
/// first row inside it that starts with `row`, as [`underlined`] finds it.
pub(crate) fn dim(app: &mut App, row: &str, text: &str) -> bool {
    main_modifier(app, row, text).contains(ratatui::style::Modifier::DIM)
}

/// The modifier of the first cell of `text` on the main pane's first row that starts with `row`,
/// as [`underlined`] finds it.
fn main_modifier(app: &mut App, row: &str, text: &str) -> ratatui::style::Modifier {
    let area = Rect::new(0, 0, 120, 40);
    let main = crate::layout::arrange(area, &app.panes.view(app.mode)).main;
    let buffer = drawn(app, area.width, area.height);
    let shown = inside(&buffer, main);
    let (y, line) = shown
        .iter()
        .enumerate()
        .find(|(_, line)| line.trim_start_matches(['!', ' ']).starts_with(row))
        .unwrap_or_else(|| panic!("no row {row}: {shown:#?}"));
    let start = line.find(row).expect("the row");
    let at = start
        + line[start..]
            .find(text)
            .unwrap_or_else(|| panic!("no {text} in {line}"));
    let x = main.x + 1 + u16::try_from(line[..at].chars().count()).expect("a column");
    let y = main.y + 1 + u16::try_from(y).expect("a row");
    buffer[(x, y)].modifier
}

/// The rows inside the pop-up of the console drawn on `width` by `height`, without its border
/// and the column of padding after it, each without its trailing spaces.
pub(crate) fn popup_lines(app: &mut App, width: u16, height: u16) -> Vec<String> {
    lines(&drawn(app, width, height))
        .iter()
        .filter_map(|line| line.split('┃').nth(1))
        .map(|inside| {
            inside
                .strip_prefix(' ')
                .unwrap_or(inside)
                .trim_end()
                .to_owned()
        })
        .collect()
}

/// The title on the top border of the pop-up of the console drawn on `width` by `height`.
pub(crate) fn popup_title(app: &mut App, width: u16, height: u16) -> String {
    let buffer = drawn(app, width, height);
    let (outer, _) = app.areas().popup.expect("a pop-up");
    (outer.left() + 1..outer.right().saturating_sub(1))
        .map(|x| buffer[(x, outer.top())].symbol())
        .collect::<String>()
        .trim_end_matches('━')
        .to_owned()
}

/// The rows of a save pop-up's `Changes to` heading among `rows`, those of [`popup_lines`]: the
/// heading wraps with the path of `file`, which it must name, and ends at the first change.
pub(crate) fn changes_heading(rows: &[String], file: &Path) -> std::ops::Range<usize> {
    let start = rows
        .iter()
        .position(|row| row.starts_with("Changes to"))
        .unwrap_or_else(|| panic!("no changes: {rows:#?}"));
    let end = start
        + 1
        + rows[start + 1..]
            .iter()
            .position(|row| row.is_empty() || row.starts_with("  "))
            .unwrap_or_else(|| panic!("no change under the heading: {rows:#?}"));
    // A break drops the space it falls on, and a path too long for a row breaks inside it.
    let words = |text: &str| text.split_whitespace().collect::<String>();
    assert_eq!(
        words(&rows[start..end].concat()),
        words(&format!("Changes to {}", file.display())),
        "{rows:#?}"
    );
    start..end
}

/// The words inside the pop-up of `shown`, a drawn console's text, one space apart, so a
/// sentence reads whole however it wraps.
pub(crate) fn popup_text(shown: &str) -> String {
    let words: Vec<&str> = shown
        .lines()
        .filter_map(|line| line.split('┃').nth(1))
        .flat_map(str::split_whitespace)
        .collect();
    words.join(" ")
}

/// The line of a pop-up's list that the bar marks, inside the pop-up's border, after its
/// column of padding: the first whose first cell has the selected row's background, or reverse
/// video with color off.
pub(crate) fn cursor_line(app: &mut App) -> Option<String> {
    cursor_line_at(app, 160, 60)
}

/// The line [`cursor_line`] finds, with the console drawn on `width` by `height`.
pub(crate) fn cursor_line_at(app: &mut App, width: u16, height: u16) -> Option<String> {
    let buffer = drawn(app, width, height);
    let area = buffer.area;
    (area.top()..area.bottom()).find_map(|y| {
        let border = (area.left()..area.right()).find(|&x| buffer[(x, y)].symbol() == "┃")?;
        let start = border + 2;
        let first = &buffer[(start, y)];
        if first.bg != ratatui::style::Color::Blue
            && !first.modifier.contains(ratatui::style::Modifier::REVERSED)
        {
            return None;
        }
        let row: String = (start..area.right())
            .take_while(|&x| buffer[(x, y)].symbol() != "┃")
            .map(|x| buffer[(x, y)].symbol())
            .collect();
        Some(choice(&row).to_owned())
    })
}

/// The text of a row of a pop-up's list, after the gutter, its indent, the mark of the selected
/// row, and its number.
pub(crate) fn choice(row: &str) -> &str {
    let row = row
        .trim()
        .trim_start_matches('│')
        .trim_start()
        .trim_start_matches("› ")
        .trim_start();
    let digits = row.bytes().take_while(u8::is_ascii_digit).count();
    match row[digits..].strip_prefix(". ") {
        Some(rest) if digits > 0 => rest,
        _ => row,
    }
}

/// The rows inside the panel of `section` of the console drawn on 120 by 40, which shows
/// `section`'s tab.
pub(crate) fn panel_lines(app: &mut App, section: Section) -> Vec<String> {
    let area = Rect::new(0, 0, 120, 40);
    let at = Panel::of(section);
    assert_eq!(app.panes.shown(at), section, "the panel shows another tab");
    let panel = crate::layout::arrange(area, &app.panes.view(app.mode)).panels[at.index()];
    inside(&drawn(app, area.width, area.height), panel)
}

/// `buffer`'s text, all rows joined by newlines.
pub(crate) fn text(buffer: &Buffer) -> String {
    lines(buffer).join("\n")
}

/// A job held until the test releases it, which tells the test when it starts and then gives
/// `value`.
pub(crate) struct Held {
    /// Receives once when the job starts.
    pub(crate) started: Receiver<()>,
    /// Releases the job.
    pub(crate) release: Sender<()>,
}

/// A job that waits for its release, and the handles that start and release it.
pub(crate) fn held(value: &'static str) -> (Job, Held) {
    let (started_tx, started) = mpsc::channel();
    let (release, released) = mpsc::channel::<()>();
    let job = Job::new(move |_cx| async move {
        let _ = started_tx.send(());
        // Dropping the sender releases it as well.
        let _ = released.recv();
        Ok(value.to_owned())
    });
    (job, Held { started, release })
}

/// A job that gives `value` at once.
pub(crate) fn ready(value: &'static str) -> Job {
    Job::new(move |_cx| async move { Ok(value.to_owned()) })
}

/// What a [`Probe`] shares with its test.
#[derive(Clone, Default)]
pub(crate) struct ProbeLog {
    /// The jobs its reloads return, in order; none when empty.
    pub(crate) loads: Arc<Mutex<VecDeque<Job>>>,
    /// The values of the results it received, in order.
    pub(crate) seen: Arc<Mutex<Vec<String>>>,
    /// The mutation `m` runs.
    pub(crate) change: Arc<Mutex<VecDeque<Job>>>,
}

impl ProbeLog {
    pub(crate) fn queue_load(&self, job: Job) {
        self.loads.lock().expect("the loads").push_back(job);
    }

    pub(crate) fn queue_change(&self, job: Job) {
        self.change.lock().expect("the changes").push_back(job);
    }

    pub(crate) fn seen(&self) -> Vec<String> {
        self.seen.lock().expect("the results").clone()
    }
}

/// A screen of tests: a text field that takes every character typed, whose loads and changes
/// come from its [`ProbeLog`].
pub(crate) struct Probe {
    pub(crate) title: &'static str,
    pub(crate) field: String,
    pub(crate) log: ProbeLog,
}

impl Probe {
    pub(crate) fn new(title: &'static str, log: &ProbeLog) -> Self {
        Self {
            title,
            field: String::new(),
            log: log.clone(),
        }
    }
}

impl Screen for Probe {
    fn title(&self) -> Naming {
        self.title.into()
    }

    fn keys(&self) -> Vec<KeyHint> {
        vec![KeyHint::new(
            "f2",
            "save",
            "Save",
            "Runs the probe's change.",
        )]
    }

    fn draw(&self, frame: &mut Frame<'_>, area: Rect, _styles: &Styles) {
        frame.render_widget(Line::from(format!("Field: {}", self.field)), area);
    }

    fn handle(&mut self, key: KeyEvent) -> Action {
        match key.code {
            KeyCode::F(2) => match self.log.change.lock().expect("the changes").pop_front() {
                Some(job) => Action::Run(job),
                None => Action::None,
            },
            KeyCode::Char(c) => {
                self.field.push(c);
                Action::None
            }
            _ => Action::None,
        }
    }

    fn paste(&mut self, text: &str) {
        self.field.push_str(text);
    }

    fn loaded(&mut self, output: JobOutput) {
        let value = match output {
            Ok(value) => *value
                .downcast::<String>()
                .expect("a probe's job gives text"),
            Err(error) => format!("error: {}", error.to_error_object().message),
        };
        self.log.seen.lock().expect("the results").push(value);
    }

    fn reload(&self) -> Option<Job> {
        self.log.loads.lock().expect("the loads").pop_front()
    }

    fn typing(&self) -> bool {
        !self.field.is_empty()
    }
}

/// A run whose harness records `hi`, then, once the file `go` exists beside it, `entries` messages, then
/// waits until it is interrupted; and the console on its session's `Log` tab.
pub(crate) fn live(
    sandbox: &Sandbox,
    entries: usize,
) -> (std::process::Child, HarnessFixture, App) {
    let mut scenario = Scenario::slow_until_interrupt().with_transcript();
    let acked = scenario
        .steps
        .iter()
        .position(|step| matches!(step, pandra_test_support::Step::Expect { ack: Some(ack), .. } if ack == pandra_test_support::PROMPT_ACK))
        .expect("the scenario takes the prompt");
    let path = "${env:CLAUDE_CONFIG_DIR}/projects/pandra/${arg:--session-id|--resume}.jsonl";
    let user = |text: String| {
        serde_json::json!({"type": "user", "timestamp": "${now}", "message": {"role": "user", "content": text}})
            .to_string()
    };
    // `hi` first, as #1, then the entries from #2 on.
    let mut steps = vec![
        pandra_test_support::Step::AppendFile {
            path: path.to_owned(),
            text: user("hi".to_owned()),
        },
        pandra_test_support::Step::WaitFile("go".to_owned()),
    ];
    steps.extend(
        (2..=entries + 1).map(|entry| pandra_test_support::Step::AppendFile {
            path: path.to_owned(),
            text: user(format!("entry {entry}")),
        }),
    );
    scenario.steps.splice(acked + 1..=acked, steps);
    let harness = sandbox.harness_playing(&scenario);
    let dir = sandbox.project("plain", "");
    let run = sandbox
        .pandra(&dir, &["run", "plain", "--prompt", "hi"])
        .spawn()
        .expect("start the run");
    harness.wait_for(pandra_test_support::PROMPT_ACK, PATIENCE);
    let mut app = sandbox.app(Coloring::On);
    focus_panel(&mut app, Section::Sessions);
    app.key(key(KeyCode::Char(']')));
    (run, harness, app)
}

/// Takes what arrives and reads every 2 seconds' panes, until the main pane drawn on 160 by 200
/// satisfies `shown`.
pub(crate) fn ticking_until(app: &mut App, shown: impl Fn(&[String]) -> bool) {
    let deadline = std::time::Instant::now() + PATIENCE;
    loop {
        let rows = main_lines_at(app, 160, 200);
        if shown(&rows) {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "never shown: {rows:#?}"
        );
        app.tick();
        // A draw this tall costs more than a read under a loaded machine, so every read already
        // published is taken before the next draw.
        let mut wait = std::time::Duration::from_millis(50);
        while app.receive(wait) && std::time::Instant::now() < deadline {
            wait = std::time::Duration::from_millis(1);
        }
    }
}
