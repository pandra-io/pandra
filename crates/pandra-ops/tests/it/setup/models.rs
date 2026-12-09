//! A new target's `Model` and `Effort` in `pandra config setup AGENT`: the list each harness
//! gives, read from the program a run would start in a folder of its own, kept for the whole walk,
//! and stopped when the walk ends.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use pandra_ops::testing::ContextBuilder;
use pandra_ops::{
    Answer, Context, ContextOptions, EventSink, Interaction, NewTargetFor, Question,
    ask_new_target, config_setup,
};
use pandra_protocol::{ErrorCode, Event, Phase};
use pandra_test_support::{HarnessFixture, Scenario, Step, TempDir, hermetic_env, skip_as_root};
use rustix::process::{Pid, test_kill_process};
use serde_json::{Value, json};

use super::{select, text};
use crate::common::Recorder;
use crate::scripted_prompter::ScriptedPrompter;
use crate::setup_common::Fixture;

/// The version of the fake Codex, one this Pandra supports.
const CODEX_VERSION: &str = "codex-cli 0.169.0";

/// The user's own Codex credential, which the listing's app server does not get.
const OPENAI_KEY: &str = "sk-canary-5d1e";

/// The setup's answers before the harness: skip the server, then `+ New target`.
fn to_the_harness() -> Vec<Answer> {
    vec![select(1), select(1)]
}

/// The harness's row in `Which harness does it use?`.
const CLAUDE: usize = 0;
const CODEX: usize = 1;
const PI: usize = 2;

/// A setup of `notifier` with a `bin` directory as `PATH`, recording its events.
struct Walk {
    fixture: Fixture,
    tools: TempDir,
    events: Arc<Recorder>,
}

impl Walk {
    async fn new() -> Self {
        let tools = TempDir::new();
        fs::create_dir(tools.path().join("bin")).expect("create bin");
        Self {
            fixture: Fixture::new("").await,
            tools,
            events: Arc::new(Recorder::default()),
        }
    }

    fn bin(&self) -> PathBuf {
        self.tools.path().join("bin")
    }

    fn home(&self) -> PathBuf {
        self.fixture.temp().path().join("home")
    }

    /// The folder that holds each listing's own folder.
    fn lists(&self) -> PathBuf {
        self.home().join(".cache/pandra/model-lists")
    }

    fn cx(&self, prompter: &Arc<ScriptedPrompter>, wait: Option<Duration>) -> Context {
        ContextBuilder::new(self.fixture.project())
            .vars(hermetic_env(self.fixture.temp().path()))
            .var("PATH", self.bin())
            // A credential of the user's, which the listing's app server does not get.
            .var("OPENAI_API_KEY", OPENAI_KEY)
            .options(ContextOptions {
                interaction: Interaction::Terminal,
                model_list_wait: wait,
                // A release lookup fails at once, so a harness that is not installed is offered
                // no install.
                harness_releases_base: Some("http://127.0.0.1:1".to_owned()),
                ..ContextOptions::default()
            })
            .build()
            .expect("a context")
            .with_prompter(Arc::<ScriptedPrompter>::clone(prompter))
            .with_events(Arc::<Recorder>::clone(&self.events))
    }
}

/// A model of `model/list`.
fn model(name: &str) -> Value {
    json!({"id": name, "model": name, "description": format!("about {name}"), "hidden": false})
}

/// A fake Codex whose app server answers the handshake, then `then`.
fn codex(then: Vec<Step>) -> Scenario {
    let mut steps = vec![
        Step::expect(json!({"method": "initialize"})),
        Step::Emit(json!({"id": 1, "result": {}})),
        Step::expect(json!({"method": "initialized"})),
        Step::expect(json!({"method": "model/list", "params": {"limit": 100}})),
    ];
    steps.extend(then);
    Scenario {
        version: CODEX_VERSION.to_owned(),
        steps,
    }
}

/// A fake Codex that lists `models`, then waits for its input to end.
fn codex_listing(models: &[&str]) -> Scenario {
    let data: Vec<Value> = models.iter().map(|name| model(name)).collect();
    codex(vec![
        Step::Emit(json!({"id": 2, "result": {"data": data}})),
        Step::WaitEof,
    ])
}

/// The rows of the `Model` question, each with its cells joined, and its message.
fn model_question(prompter: &ScriptedPrompter) -> (String, Vec<String>) {
    prompter
        .asked()
        .into_iter()
        .find_map(|question| match question {
            Question::Select {
                message, choices, ..
            } if message.lines().last() == Some("Model") => Some((
                message,
                choices
                    .into_iter()
                    .map(|choice| choice.cells.join(" "))
                    .collect(),
            )),
            _ => None,
        })
        .expect("Model is asked")
}

/// Each start of the fake program, by its arguments after the program's name.
fn starts(fixture: &HarnessFixture) -> Vec<Vec<String>> {
    fixture
        .invocations()
        .into_iter()
        .map(|invocation| invocation.argv[1..].to_vec())
        .collect()
}

/// Whether nothing is left in `dir`, which may not exist.
fn empty(dir: &Path) -> bool {
    fs::read_dir(dir).map_or(true, |mut entries| entries.next().is_none())
}

#[tokio::test]
async fn the_model_list_is_the_harnesses() {
    let claude_rows = [
        "claude-code's default",
        "best The same model as opus",
        "fable Fable, for the hardest and longest tasks",
        "opus The latest Opus, for complex reasoning",
        "sonnet The latest Sonnet, for daily coding",
        "haiku Haiku, fast for simple tasks",
        "sonnet[1m] Sonnet with a 1 million token context",
        "opus[1m] Opus with a 1 million token context",
        "opusplan Opus in plan mode, then Sonnet",
        "+ Type a model name",
    ];
    // Each row: the harness's row, the rows `Model` lists, and how many app servers start.
    let rows: [(&str, usize, &[&str], usize); 3] = [
        ("claude", CLAUDE, &claude_rows, 0),
        (
            "codex",
            CODEX,
            &[
                "codex's default",
                "gpt-6 about gpt-6",
                "gpt-6-mini about gpt-6-mini",
                "+ Type a model name",
            ],
            1,
        ),
        ("pi", PI, &["pi's default", "+ Type a model name"], 0),
    ];
    for (name, harness, expected, servers) in rows {
        let walk = Walk::new().await;
        let _claude = HarnessFixture::install(
            &walk.bin(),
            &Scenario {
                version: "2.1.317 (Claude Code)".to_owned(),
                ..Scenario::answer("ok")
            },
        );
        let codex = HarnessFixture::install_as(
            &walk.bin(),
            "codex",
            &codex_listing(&["gpt-6", "gpt-6-mini"]),
        );
        // The harness, its own login, both defaults, Enter at the name.
        let prompter = Arc::new(ScriptedPrompter::new(
            [
                to_the_harness(),
                vec![select(harness), select(0), select(0), select(0), text("")],
            ]
            .concat(),
            Vec::new(),
        ));

        config_setup(&walk.cx(&prompter, None), "notifier".to_owned())
            .await
            .unwrap_or_else(|error| panic!("{name}: {error:?}"));

        let (_, listed) = model_question(&prompter);
        assert_eq!(listed, expected, "{name}");
        let Some(Question::Select {
            selection, kept, ..
        }) = prompter.asked().into_iter().find(
            |question| matches!(question, Question::Select { message, .. } if message == "Model"),
        )
        else {
            panic!("{name}: Model is asked");
        };
        assert_eq!((selection, kept), (pandra_ops::Selection::One, 1), "{name}");
        // Codex alone is asked, and its folder is gone afterwards.
        let served = starts(&codex)
            .into_iter()
            .filter(|args| *args == ["app-server"])
            .count();
        assert_eq!(served, servers, "{name}");
        assert!(empty(&walk.lists()), "{name}");
    }
}

#[tokio::test]
async fn the_codex_query_runs_in_a_folder_of_its_own() {
    let walk = Walk::new().await;
    let codex = HarnessFixture::install_as(&walk.bin(), "codex", &codex_listing(&["gpt-6"]));
    let prompter = Arc::new(ScriptedPrompter::new(
        [
            to_the_harness(),
            vec![select(CODEX), select(0), select(0), select(0), text("")],
        ]
        .concat(),
        Vec::new(),
    ));

    config_setup(&walk.cx(&prompter, None), "notifier".to_owned())
        .await
        .expect("set up");

    let served = codex
        .invocations()
        .into_iter()
        .find(|invocation| invocation.argv[1..] == ["app-server"])
        .expect("the app server started");
    let folder = PathBuf::from(&served.env["HOME"]);
    assert_eq!(served.env.get("CODEX_HOME"), Some(&served.env["HOME"]));
    assert_eq!(served.cwd, folder);
    assert_eq!(folder.parent(), Some(walk.lists().as_path()));
    // On macOS, CoreFoundation, which the fake harness links, sets `__CF_USER_TEXT_ENCODING` in the
    // environment of the process it starts in.
    let mut names: Vec<&str> = served
        .env
        .keys()
        .map(String::as_str)
        .filter(|name| *name != "__CF_USER_TEXT_ENCODING")
        .collect();
    names.sort_unstable();
    assert_eq!(names, ["CODEX_HOME", "HOME", "PATH"]);
    assert!(!folder.exists(), "the folder is removed");
}

#[tokio::test]
async fn a_read_only_folder_the_harness_made_is_removed() {
    if skip_as_root() {
        return;
    }
    let walk = Walk::new().await;
    // Codex leaves a directory it cannot write in, holding a file, before it answers.
    let done = walk.bin().join("chmodded");
    let chmod = format!("/bin/chmod 500 sub && : > '{}'", done.display());
    let data = vec![model("gpt-6")];
    let _codex = HarnessFixture::install_as(
        &walk.bin(),
        "codex",
        &codex(vec![
            Step::WriteFile {
                path: "sub/state".to_owned(),
                contents: "x".to_owned(),
            },
            Step::SpawnInGroup {
                command: vec!["/bin/sh".to_owned(), "-c".to_owned(), chmod],
            },
            Step::WaitFile("chmodded".to_owned()),
            Step::Emit(json!({"id": 2, "result": {"data": data}})),
            Step::WaitEof,
        ]),
    );
    let prompter = codex_defaults();

    config_setup(&walk.cx(&prompter, None), "notifier".to_owned())
        .await
        .expect("set up");

    let (_, listed) = model_question(&prompter);
    assert_eq!(
        listed,
        [
            "codex's default",
            "gpt-6 about gpt-6",
            "+ Type a model name"
        ]
    );
    assert!(empty(&walk.lists()), "the folder is removed");
}

#[tokio::test]
async fn the_chosen_model_and_effort_are_written() {
    // Each row: the answers at `Model` and `Effort`, and the target the file gets.
    let rows: [(&str, Vec<Answer>, &str); 3] = [
        (
            "listed",
            vec![select(1), select(3)],
            "[targets.codex]\nharness = \"codex\"\nmodel = \"gpt-6\"\neffort = \"high\"\n",
        ),
        (
            "defaults",
            vec![select(0), select(0)],
            "[targets.codex]\nharness = \"codex\"\n\n",
        ),
        (
            "typed",
            vec![select(3), text("gpt-7"), select(0)],
            "[targets.codex]\nharness = \"codex\"\nmodel = \"gpt-7\"\n",
        ),
    ];
    for (name, answers, target) in rows {
        let walk = Walk::new().await;
        let _codex = HarnessFixture::install_as(
            &walk.bin(),
            "codex",
            &codex_listing(&["gpt-6", "gpt-6-mini"]),
        );
        let prompter = Arc::new(ScriptedPrompter::new(
            [
                to_the_harness(),
                vec![select(CODEX), select(0)],
                answers,
                vec![text("")],
            ]
            .concat(),
            Vec::new(),
        ));

        config_setup(&walk.cx(&prompter, None), "notifier".to_owned())
            .await
            .unwrap_or_else(|error| panic!("{name}: {error:?}"));

        let written = walk.fixture.text();
        assert!(written.contains(target), "{name}: {written}");
    }
}

#[tokio::test]
async fn going_back_lists_the_same_models() {
    // Each row: the answers from the harness on, going back on the way.
    let rows: [(&str, Vec<Answer>); 2] = [
        (
            "back_to_model",
            // gpt-6-mini, Back at Effort and at the name, then the same answers.
            vec![
                select(CODEX),
                select(0),
                select(2),
                Answer::Back,
                select(2),
                select(0),
                Answer::Back,
                select(0),
                text(""),
            ],
        ),
        (
            "back_to_harness",
            // Codex, Back at the login, Codex again, then gpt-6-mini.
            vec![
                select(CODEX),
                Answer::Back,
                select(CODEX),
                select(0),
                select(2),
                select(0),
                text(""),
            ],
        ),
    ];
    for (name, answers) in rows {
        let walk = Walk::new().await;
        let codex = HarnessFixture::install_as(
            &walk.bin(),
            "codex",
            &codex_listing(&["gpt-6", "gpt-6-mini"]),
        );
        let prompter = Arc::new(ScriptedPrompter::new(
            [to_the_harness(), answers].concat(),
            Vec::new(),
        ));

        config_setup(&walk.cx(&prompter, None), "notifier".to_owned())
            .await
            .unwrap_or_else(|error| panic!("{name}: {error:?}"));

        assert!(
            walk.fixture.text().contains("model = \"gpt-6-mini\"\n"),
            "{name}: {}",
            walk.fixture.text()
        );
        let served = starts(&codex)
            .into_iter()
            .filter(|args| *args == ["app-server"])
            .count();
        assert_eq!(served, 1, "{name}");
    }
}

#[tokio::test]
async fn a_walk_that_ends_stops_its_listing() {
    let walk = Walk::new().await;
    // The app server answers the handshake, then waits for its input to end.
    let codex = HarnessFixture::install_as(&walk.bin(), "codex", &codex(vec![Step::WaitEof]));
    let prompter = Arc::new(ScriptedPrompter::new(
        [to_the_harness(), vec![select(CODEX), select(0)]].concat(),
        Vec::new(),
    ));
    let cx = walk.cx(&prompter, None);
    let watcher = {
        let cancel = cx.cancel().clone();
        let codex = HarnessFixture::at(codex.path_dir(), "codex");
        std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                let asked = codex.invocations().into_iter().find(|invocation| {
                    invocation.argv[1..] == ["app-server"]
                        && invocation
                            .stdin
                            .iter()
                            .any(|line| line.contains("model/list"))
                });
                if let Some(asked) = asked {
                    cancel.cancel();
                    return asked.pid;
                }
                assert!(Instant::now() < deadline, "the listing asks model/list");
                std::thread::sleep(Duration::from_millis(5));
            }
        })
    };

    let error = config_setup(&cx, "notifier".to_owned())
        .await
        .expect_err("cancelled");

    let pid = watcher.join().expect("the watcher saw the listing");
    assert_eq!(error.code(), ErrorCode::Interrupted);
    let pid = Pid::from_raw(pid).expect("a positive PID");
    assert!(
        matches!(test_kill_process(pid), Err(rustix::io::Errno::SRCH)),
        "the app server is reaped"
    );
    assert!(empty(&walk.lists()), "the folder is removed");
}

/// A fake Codex on `PATH` of a version this Pandra does not run, which lists `gpt-path`.
fn unsupported_on_path(walk: &Walk) -> HarnessFixture {
    HarnessFixture::install_as(
        &walk.bin(),
        "codex",
        &Scenario {
            version: "codex-cli 0.100.0".to_owned(),
            ..codex_listing(&["gpt-path"])
        },
    )
}

/// The answers of a new Codex target with every default.
fn codex_defaults() -> Arc<ScriptedPrompter> {
    Arc::new(ScriptedPrompter::new(
        [
            to_the_harness(),
            vec![select(CODEX), select(0), select(0), select(0), text("")],
        ]
        .concat(),
        Vec::new(),
    ))
}

#[tokio::test]
async fn the_listing_asks_the_program_a_run_uses() {
    let walk = Walk::new().await;
    let on_path = unsupported_on_path(&walk);
    // A managed Codex of a supported version, which a run starts over the one on `PATH`.
    let entry = walk
        .home()
        .join(".local/share/pandra/harnesses/codex/0.169.0/bin");
    fs::create_dir_all(&entry).expect("create the managed Codex");
    let _managed =
        HarnessFixture::install_managed_as(&entry, "codex", &codex_listing(&["gpt-managed"]));
    let prompter = codex_defaults();

    config_setup(&walk.cx(&prompter, None), "notifier".to_owned())
        .await
        .expect("set up");

    let (message, listed) = model_question(&prompter);
    assert_eq!(
        listed,
        [
            "codex's default",
            "gpt-managed about gpt-managed",
            "+ Type a model name"
        ],
        "{message}"
    );
    // The program on `PATH` is asked its version alone.
    assert!(
        starts(&on_path).iter().all(|args| *args == ["--version"]),
        "{:?}",
        starts(&on_path)
    );
}

#[tokio::test]
async fn a_program_a_run_refuses_is_not_asked() {
    let walk = Walk::new().await;
    let on_path = unsupported_on_path(&walk);
    let prompter = codex_defaults();

    config_setup(&walk.cx(&prompter, None), "notifier".to_owned())
        .await
        .expect("set up");

    let (message, listed) = model_question(&prompter);
    assert_eq!(listed, ["codex's default", "+ Type a model name"]);
    let lines: Vec<&str> = message.lines().collect();
    assert_eq!(lines.len(), 2, "{message}");
    assert!(
        lines[0].starts_with("codex did not list its models: `codex` 0.100.0 cannot run agents"),
        "{message}"
    );
    // The program on `PATH` is asked its version alone.
    assert!(
        starts(&on_path).iter().all(|args| *args == ["--version"]),
        "{:?}",
        starts(&on_path)
    );
}

#[tokio::test]
async fn the_version_probe_gets_the_new_targets_environment() {
    let harness = "[harnesses.codex.env]\nCODEX_CHANNEL = \"stable\"\n";
    // The target the new one replaces, whose variable a run of the new target no longer gets.
    let old =
        "[targets.old]\nharness = \"codex\"\n\n[targets.old.env]\nCODEX_CHANNEL = \"legacy\"\n\n";
    // `+ New target`'s row, after the targets the file has.
    for (name, config, new_row) in [
        ("harness", harness.to_owned(), 1),
        (
            "defaults",
            format!("[defaults]\ntarget = \"old\"\n\n{old}{harness}"),
            2,
        ),
        (
            "agent",
            format!("{old}{harness}\n[agents.\"notifier\"]\ntarget = \"old\"\n"),
            2,
        ),
    ] {
        let walk = Walk::new().await;
        walk.fixture.configure(&config);
        let codex = HarnessFixture::install_as(&walk.bin(), "codex", &codex_listing(&["gpt-6"]));
        let prompter = Arc::new(ScriptedPrompter::new(
            vec![
                select(1),
                select(new_row),
                select(CODEX),
                select(0),
                select(0),
                select(0),
                text(""),
            ],
            Vec::new(),
        ));

        config_setup(&walk.cx(&prompter, None), "notifier".to_owned())
            .await
            .expect(name);

        // The last version read, which chose the program the listing asks; the harness
        // question's row reads it before.
        let probe = codex
            .invocations()
            .into_iter()
            .rev()
            .find(|invocation| invocation.argv[1..] == ["--version"])
            .expect(name);
        // The harness's configured variable, which a run's version probe gets too.
        assert_eq!(
            probe.env.get("CODEX_CHANNEL").map(String::as_str),
            Some("stable"),
            "{name}"
        );
    }
}

#[tokio::test]
async fn the_version_probe_gets_the_settings_of_the_agent_a_path_names() {
    let walk = Walk::new().await;
    let identity = fs::canonicalize(walk.fixture.project())
        .expect("the project")
        .display()
        .to_string();
    walk.fixture.configure(&format!(
        "[agents.\"{identity}\".env]\nCODEX_CHANNEL = \"agent\"\n"
    ));
    let codex = HarnessFixture::install_as(&walk.bin(), "codex", &codex_listing(&["gpt-6"]));
    // Codex, its own login, the model's and the effort's defaults, Enter at the name.
    let prompter = Arc::new(ScriptedPrompter::new(
        vec![select(CODEX), select(0), select(0), select(0), text("")],
        Vec::new(),
    ));

    // The project's agent, by the path an agent's picker in the project gives.
    ask_new_target(
        &walk.cx(&prompter, None),
        NewTargetFor::Agent(".".to_owned()),
    )
    .await
    .expect("asked");

    let probe = codex
        .invocations()
        .into_iter()
        .rev()
        .find(|invocation| invocation.argv[1..] == ["--version"])
        .expect("the version was read");
    assert_eq!(
        probe.env.get("CODEX_CHANNEL").map(String::as_str),
        Some("agent")
    );
}

#[tokio::test]
async fn a_login_that_needs_a_model_has_no_default_row() {
    let walk = Walk::new().await;
    let prompter = Arc::new(ScriptedPrompter::new(
        [
            to_the_harness(),
            // Pi, anthropic api-key from the variable PI_KEY.
            vec![select(PI), select(1), select(0), select(4), text("PI_KEY")],
            // The type row, Back at its name, the type row again and a name, the effort's
            // default, Enter at both names.
            vec![
                select(0),
                Answer::Back,
                select(0),
                text("claude-opus-5-5"),
                select(0),
                text(""),
                text(""),
            ],
        ]
        .concat(),
        Vec::new(),
    ));

    config_setup(&walk.cx(&prompter, None), "notifier".to_owned())
        .await
        .expect("set up");

    let asked: Vec<Vec<String>> = prompter
        .asked()
        .into_iter()
        .filter_map(|question| match question {
            Question::Select {
                message, choices, ..
            } if message == "Model" => Some(
                choices
                    .into_iter()
                    .map(|choice| choice.cells.join(" "))
                    .collect(),
            ),
            _ => None,
        })
        .collect();
    assert_eq!(asked, [["+ Type a model name"], ["+ Type a model name"]]);
    assert!(
        walk.fixture
            .text()
            .contains("model = \"claude-opus-5-5\"\n"),
        "{}",
        walk.fixture.text()
    );
}

#[tokio::test]
async fn a_listing_that_fails_keeps_the_default_and_type_rows() {
    // Each row: the fake Codex, if one is installed, and the line before `Model`.
    let rows: [(&str, Option<Scenario>, &str); 5] = [
        (
            "not_installed",
            None,
            "codex did not list its models: codex is not installed",
        ),
        (
            "silent",
            Some(codex(vec![Step::WaitEof])),
            "codex did not list its models: it did not answer within 15 seconds",
        ),
        (
            "error",
            Some(codex(vec![
                Step::Emit(
                    json!({"id": 2, "error": {"code": -32600, "message": "not\n\u{1b}[2J allowed"}}),
                ),
                Step::WaitEof,
            ])),
            r"codex did not list its models: its answer could not be read: not\n\u{1b}[2J allowed",
        ),
        (
            "exited",
            Some(codex(Vec::new())),
            "codex did not list its models: it exited with status 0",
        ),
        (
            // One line past 256 KiB, which no answer completes.
            "oversized",
            Some(codex(vec![
                Step::Emit(json!({"id": 3, "pad": "x".repeat(256 * 1024)})),
                Step::WaitEof,
            ])),
            "codex did not list its models: its answer was over 256 KiB",
        ),
    ];
    for (name, scenario, reason) in rows {
        let walk = Walk::new().await;
        let codex =
            scenario.map(|scenario| HarnessFixture::install_as(&walk.bin(), "codex", &scenario));
        let prompter = codex_defaults();

        config_setup(
            &walk.cx(&prompter, Some(Duration::from_millis(200))),
            "notifier".to_owned(),
        )
        .await
        .unwrap_or_else(|error| panic!("{name}: {error:?}"));

        let (message, listed) = model_question(&prompter);
        assert_eq!(listed, ["codex's default", "+ Type a model name"], "{name}");
        assert_eq!(message, format!("{reason}\nModel"), "{name}");
        // No process of the fake Codex is left.
        for invocation in codex.iter().flat_map(HarnessFixture::invocations) {
            let pid = Pid::from_raw(invocation.pid).expect("a positive PID");
            assert!(
                matches!(test_kill_process(pid), Err(rustix::io::Errno::SRCH)),
                "{name}: {invocation:?} is gone"
            );
        }
    }
}

#[tokio::test]
async fn the_model_rows_are_escaped() {
    let walk = Walk::new().await;
    let _codex =
        HarnessFixture::install_as(&walk.bin(), "codex", &codex_listing(&["gpt\u{1b}[2J"]));
    let prompter = codex_defaults();

    config_setup(&walk.cx(&prompter, None), "notifier".to_owned())
        .await
        .expect("set up");

    // The prompter gets the name as listed, and escapes it as it draws a row.
    let (_, listed) = model_question(&prompter);
    assert_eq!(listed[1], "gpt\u{1b}[2J about gpt\u{1b}[2J");
}

/// Records each event with how many questions were asked before it, and lets the fake Codex
/// answer, by creating `open`, once the wait's progress shows.
#[derive(Debug)]
struct Gate {
    prompter: Arc<ScriptedPrompter>,
    open: PathBuf,
    seen: std::sync::Mutex<Vec<(Event, usize)>>,
}

impl EventSink for Gate {
    fn emit(&self, event: Event) {
        if matches!(
            &event,
            Event::Progress {
                phase: Phase::Fetching,
                ..
            }
        ) {
            fs::write(&self.open, "").expect("open the gate");
        }
        let asked = self.prompter.asked().len();
        self.seen.lock().expect("not poisoned").push((event, asked));
    }
}

#[tokio::test]
async fn a_wait_shows_progress() {
    let fetching = Event::Progress {
        phase: Phase::Fetching,
        subject: Some("codex's models".to_owned()),
    };
    // Each row: the harness, the fake Codex, and the events of the wait.
    let rows: [(&str, usize, Scenario, Vec<Event>); 2] = [
        (
            // Codex answers only once the wait shows its progress.
            "slow",
            CODEX,
            codex(vec![
                Step::WaitFile("fetching".to_owned()),
                Step::Emit(json!({"id": 2, "result": {"data": [model("gpt-6")]}})),
                Step::WaitEof,
            ]),
            vec![fetching.clone(), Event::PhaseEnded],
        ),
        ("fast", CLAUDE, codex_listing(&["gpt-6"]), Vec::new()),
    ];
    for (name, harness, scenario, expected) in rows {
        let walk = Walk::new().await;
        let _claude = HarnessFixture::install(
            &walk.bin(),
            &Scenario {
                version: "2.1.317 (Claude Code)".to_owned(),
                ..Scenario::answer("ok")
            },
        );
        let _codex = HarnessFixture::install_as(&walk.bin(), "codex", &scenario);
        let prompter = Arc::new(ScriptedPrompter::new(
            [
                to_the_harness(),
                vec![select(harness), select(0), select(0), select(0), text("")],
            ]
            .concat(),
            Vec::new(),
        ));
        let gate = Arc::new(Gate {
            prompter: Arc::clone(&prompter),
            open: walk.bin().join("fetching"),
            seen: std::sync::Mutex::default(),
        });

        let cx = walk
            .cx(&prompter, None)
            .with_events(Arc::<Gate>::clone(&gate));
        config_setup(&cx, "notifier".to_owned())
            .await
            .unwrap_or_else(|error| panic!("{name}: {error:?}"));

        // The listing's progress, and the event after it.
        let waited: Vec<(Event, usize)> = gate
            .seen
            .lock()
            .expect("not poisoned")
            .iter()
            .skip_while(|(event, _)| *event != fetching)
            .take(2)
            .cloned()
            .collect();
        let events: Vec<&Event> = waited.iter().map(|(event, _)| event).collect();
        assert_eq!(events, expected.iter().collect::<Vec<_>>(), "{name}");
        // Both come before `Model` is asked.
        let model_at = prompter
            .asked()
            .iter()
            .position(|question| {
                matches!(question, Question::Select { message, .. } if message == "Model")
            })
            .expect("Model is asked");
        for (event, asked) in &waited {
            assert!(*asked <= model_at, "{name}: {event:?} after Model");
        }
    }
}
