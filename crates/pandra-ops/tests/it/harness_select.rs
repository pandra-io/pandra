//! Which harness a run uses when neither a target nor `--harness` selects one: the harnesses on
//! `PATH`, else the managed ones, the picker on a terminal, and the errors otherwise.

use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};

use crate::common::Recorder;
use crate::common::runs::request;
use pandra_fs::NetworkMode;
use pandra_ops::testing::ContextBuilder;
use pandra_ops::{
    Answer, Confirmations, Context, ContextOptions, InitRequest, Interaction, OutputSchemaSource,
    PromptChoice, PromptError, Prompter, Question, RunRequest, dry_run, init, run_in,
};
use pandra_protocol::{ErrorCode, Event, IssueCode};
use pandra_test_support::{
    FakeRelease, FakeReleaseServer, HarnessFixture, Scenario, TempDir, hermetic_env, workspace_bin,
};

/// Picks the first row of every choice and keeps each question's message and rows.
#[derive(Debug, Default)]
struct Picking(Mutex<Vec<(String, Vec<Vec<String>>)>>);

impl Prompter for Picking {
    fn ask(&self, question: &Question) -> Result<Answer, PromptError> {
        let (message, rows, answer) = match question {
            Question::Select {
                message, choices, ..
            } => (
                message.clone(),
                choices.iter().map(|choice| choice.cells.clone()).collect(),
                Answer::Selected(vec![0]),
            ),
            Question::Confirm { message, .. } | Question::Text { message, .. } => {
                (message.clone(), Vec::new(), Answer::No)
            }
        };
        self.0.lock().expect("not poisoned").push((message, rows));
        Ok(answer)
    }
}

/// Where a supported fake Claude Code is put before the run.
#[derive(Debug, Clone, Copy)]
struct Setup {
    /// The version of a `claude` on `PATH`.
    on_path: Option<&'static str>,
    /// The version of a managed Claude Code.
    managed: Option<&'static str>,
    interaction: Interaction,
    offline: bool,
    /// `--yes`, which answers Pandra's confirmations but never chooses a harness.
    yes: bool,
    /// Text added to the agent's `pandra.toml`, such as a variable it requires.
    definition: &'static str,
    /// A dry run instead of a run.
    dry_run: bool,
    /// The configuration file's text.
    config: &'static str,
    /// `--output-schema`, a file a late check reads.
    output_schema: Option<&'static str>,
}

/// What the run came to.
#[derive(Debug, PartialEq, Eq)]
struct Observed {
    /// Whether the fake on `PATH` and the managed one took the prompt.
    ran: (bool, bool),
    /// The issue codes of the failure and its steps, when the preflight failed.
    failure: Option<(Vec<IssueCode>, Vec<String>)>,
    /// The questions asked, with their rows.
    asked: Vec<(String, Vec<Vec<String>>)>,
    /// The managed versions on disk afterwards.
    installed: Vec<String>,
}

const NOTHING: Setup = Setup {
    on_path: None,
    managed: None,
    interaction: Interaction::NonInteractive,
    offline: false,
    yes: false,
    definition: "",
    dry_run: false,
    config: "",
    output_schema: None,
};

#[tokio::test]
async fn candidates_and_choice() {
    let rows: [(&str, Setup, Observed); 7] = [
        (
            "only claude on PATH",
            Setup {
                on_path: Some("2.1.311"),
                ..NOTHING
            },
            ran((true, false), &[]),
        ),
        (
            "a managed Claude Code only",
            Setup {
                managed: Some("2.1.311"),
                ..NOTHING
            },
            ran((false, true), &["2.1.311"]),
        ),
        (
            "an unsupported claude on PATH and a supported managed one",
            Setup {
                on_path: Some("2.1.100"),
                managed: Some("2.1.311"),
                ..NOTHING
            },
            ran((false, true), &["2.1.311"]),
        ),
        ("nothing and no terminal", NOTHING, not_found()),
        (
            "nothing, no terminal, and --yes",
            Setup {
                yes: true,
                ..NOTHING
            },
            not_found(),
        ),
        (
            "nothing, a terminal, and offline",
            Setup {
                interaction: Interaction::Terminal,
                offline: true,
                ..NOTHING
            },
            not_found(),
        ),
        (
            "nothing and a terminal",
            Setup {
                interaction: Interaction::Terminal,
                ..NOTHING
            },
            Observed {
                asked: vec![picker()],
                ..ran((false, false), &["2.1.311"])
            },
        ),
    ];
    for (name, setup, expected) in rows {
        assert_eq!(observe(setup).await, expected, "{name}");
    }
}

/// A run that a check refuses, early or late, installs nothing: a picked harness and a missing
/// pinned version alike wait for the last step before the run's first change.
#[tokio::test]
async fn a_refused_run_installs_nothing() {
    let rows: [(&str, Setup, Observed); 4] = [
        (
            "nothing and a terminal, in a run a late check refuses",
            Setup {
                interaction: Interaction::Terminal,
                output_schema: Some("missing.json"),
                ..NOTHING
            },
            Observed {
                ran: (false, false),
                failure: Some((
                    vec![IssueCode::OutputSchemaInvalid, IssueCode::HarnessNotFound],
                    vec![
                        "pandra harness install claude-code".to_owned(),
                        "pandra run . --workspace new --headless --prompt 'Review the diff.'"
                            .to_owned(),
                    ],
                )),
                asked: vec![picker()],
                installed: vec![],
            },
        ),
        (
            "a missing pinned version, in a run its checks refuse",
            Setup {
                config: "[harnesses.claude-code]\nversion = \"2.1.311\"\n",
                definition: "\n[env.API_TOKEN]\nrequired = true\n",
                ..NOTHING
            },
            Observed {
                ran: (false, false),
                failure: Some((
                    vec![IssueCode::HarnessVersionNotInstalled, IssueCode::EnvMissing],
                    vec![
                        "pandra harness install claude-code@2.1.311".to_owned(),
                        "export API_TOKEN=...".to_owned(),
                    ],
                )),
                asked: vec![],
                installed: vec![],
            },
        ),
        (
            "nothing and a terminal, in a dry run",
            Setup {
                interaction: Interaction::Terminal,
                dry_run: true,
                ..NOTHING
            },
            Observed {
                failure: Some((
                    vec![IssueCode::HarnessNotFound],
                    vec!["pandra harness install HARNESS".to_owned()],
                )),
                ..not_found()
            },
        ),
        (
            "nothing and a terminal, in a run its checks refuse",
            Setup {
                interaction: Interaction::Terminal,
                definition: "\n[env.API_TOKEN]\nrequired = true\n",
                ..NOTHING
            },
            Observed {
                ran: (false, false),
                failure: Some((
                    vec![IssueCode::HarnessNotFound, IssueCode::EnvMissing],
                    vec![
                        "pandra harness install claude-code".to_owned(),
                        "export API_TOKEN=...".to_owned(),
                    ],
                )),
                asked: vec![picker()],
                installed: vec![],
            },
        ),
    ];
    for (name, setup, expected) in rows {
        assert_eq!(observe(setup).await, expected, "{name}");
    }
}

/// The question that picks a harness to install, with its rows.
fn picker() -> (String, Vec<Vec<String>>) {
    (
        "No harness is installed. Which one should Pandra install?".to_owned(),
        vec![
            vec!["claude-code".to_owned()],
            vec!["codex".to_owned()],
            vec!["pi (runs in bypass or read-only)".to_owned()],
            vec!["antigravity".to_owned()],
        ],
    )
}

/// A run that passed the preflight, on the fake on `PATH` or the managed one, with `installed`
/// managed versions afterwards and nothing asked.
fn ran(ran: (bool, bool), installed: &[&str]) -> Observed {
    Observed {
        ran,
        failure: None,
        asked: vec![],
        installed: installed
            .iter()
            .map(|&version| version.to_owned())
            .collect(),
    }
}

/// A run that failed with `harness_not_found`: the install step, then the run's own command,
/// which ends every failed preflight; nothing asked or installed.
fn not_found() -> Observed {
    Observed {
        ran: (false, false),
        failure: Some((
            vec![IssueCode::HarnessNotFound],
            vec!["pandra harness install HARNESS".to_owned()],
        )),
        asked: vec![],
        installed: vec![],
    }
}

/// Runs an agent with the harness `setup` puts in place and reports what happened.
async fn observe(setup: Setup) -> Observed {
    let temp = TempDir::new();
    let bin = temp.path().join("bin");
    fs::create_dir(&bin).expect("create bin");
    fs::create_dir(temp.path().join("reviewer")).expect("create the project");
    fs::write(temp.path().join("config.toml"), setup.config).expect("write the configuration");
    let home = temp.path().join("home");
    let data = home.join(".local/share/pandra/harnesses/claude-code");
    let server = FakeReleaseServer::start(
        "2.1.311",
        vec![FakeRelease::everywhere(
            "2.1.311",
            FakeReleaseServer::script_binary("2.1.311"),
        )],
    );
    let events = Arc::new(Recorder::default());
    let prompter = Arc::new(Picking::default());
    let cx = |options: ContextOptions| {
        ContextBuilder::new(temp.path().join("reviewer"))
            .vars(hermetic_env(temp.path()))
            .var("PATH", &bin)
            .var("SSL_CERT_FILE", server.ca_file())
            // Named by the variable, which steps do not repeat, so the expected steps hold no
            // path of this test's own directory.
            .var("PANDRA_CONFIG_FILE", temp.path().join("config.toml"))
            .pandra_bin(workspace_bin("pandra"))
            .options(ContextOptions {
                harness_releases_base: Some(server.base_url()),
                ..options
            })
            .build()
            .expect("HOME is set")
            .with_events(Arc::<Recorder>::clone(&events))
            .with_prompter(Arc::<Picking>::clone(&prompter))
    };
    init(&cx(ContextOptions::default()), InitRequest::default())
        .await
        .expect("init");
    let definition = temp.path().join("reviewer/pandra.toml");
    let mut text = fs::read_to_string(&definition).expect("read the definition");
    text.push_str(setup.definition);
    fs::write(&definition, text).expect("write the definition");
    let on_path = setup
        .on_path
        .map(|version| HarnessFixture::install(&bin, &answering(version)));
    let managed = setup.managed.map(|version| {
        let dir = data.join(version);
        fs::create_dir_all(&dir).expect("create the version directory");
        HarnessFixture::install_managed(&dir, &answering(version))
    });
    let options = options_of(setup);
    // The prompts above were the setup's; only the run's are observed.
    prompter.0.lock().expect("not poisoned").clear();
    let failure = if setup.dry_run {
        let document = dry_run(&cx(options), request()).await.expect("a plan");
        let problems = document.problems.iter();
        Some((
            problems.clone().map(|problem| problem.issue.code).collect(),
            problems
                .flat_map(|problem| &problem.remediation)
                .map(|step| step.command.clone().unwrap_or_default())
                .collect(),
        ))
    } else {
        let request = RunRequest {
            output_schema: setup
                .output_schema
                .map(|path| OutputSchemaSource::File(path.into())),
            ..request()
        };
        run_in(&cx(options), request, temp.path()).await;
        preflight_failure(&events)
    };
    Observed {
        ran: (
            on_path.as_ref().is_some_and(took_prompt),
            managed.as_ref().is_some_and(took_prompt),
        ),
        failure,
        asked: prompter.0.lock().expect("not poisoned").clone(),
        installed: versions(&data),
    }
}

/// The run's options for `setup`.
fn options_of(setup: Setup) -> ContextOptions {
    ContextOptions {
        interaction: setup.interaction,
        network: if setup.offline {
            NetworkMode::Offline
        } else {
            NetworkMode::Online
        },
        confirmations: if setup.yes {
            Confirmations::AssumeYes
        } else {
            Confirmations::Ask
        },
        ..ContextOptions::default()
    }
}

/// The issue codes and steps of the preflight's failure, if it failed.
fn preflight_failure(events: &Recorder) -> Option<(Vec<IssueCode>, Vec<String>)> {
    events
        .0
        .lock()
        .expect("not poisoned")
        .iter()
        .find_map(|event| match event {
            Event::Error(error) if error.code == ErrorCode::PreflightFailed => Some((
                error.issues.iter().map(|issue| issue.code).collect(),
                error
                    .remediation
                    .iter()
                    .map(|step| step.command.clone().unwrap_or_default())
                    .collect(),
            )),
            _ => None,
        })
}

/// The names in the managed store's directory of a harness, sorted.
fn versions(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir).map_or_default(|entries| {
        entries
            .map(|entry| {
                entry
                    .expect("an entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect()
    });
    names.sort();
    names
}

/// A fake Claude Code of `version` that answers the run.
fn answering(version: &str) -> Scenario {
    Scenario {
        version: format!("{version} (Claude Code)"),
        ..Scenario::answer("ok")
    }
}

/// Whether the fake started a conversation.
fn took_prompt(harness: &HarnessFixture) -> bool {
    harness
        .invocations()
        .iter()
        .any(|invocation| invocation.argv.iter().any(|arg| arg == "-p"))
}

/// Answers the picker with a row and the default question with `keep`, and keeps each question's
/// message.
#[derive(Debug)]
struct Answering {
    pick: Answer,
    keep: Answer,
    asked: Mutex<Vec<String>>,
}

impl Prompter for Answering {
    fn ask(&self, question: &Question) -> Result<Answer, PromptError> {
        let (message, answer) = match question {
            Question::Select { message, .. } => (message, self.pick.clone()),
            Question::Confirm { message, .. } => (message, self.keep.clone()),
            Question::Text { message, .. } => (message, Answer::No),
        };
        self.asked
            .lock()
            .expect("not poisoned")
            .push(message.clone());
        Ok(answer)
    }
}

/// `claude` and `codex` on `PATH`, each answering a run.
struct Both {
    temp: TempDir,
    claude: HarnessFixture,
    codex: HarnessFixture,
}

impl Both {
    async fn new() -> Self {
        let temp = TempDir::new();
        let bin = temp.path().join("bin");
        fs::create_dir(&bin).expect("create bin");
        fs::create_dir(temp.path().join("reviewer")).expect("create the project");
        fs::write(temp.path().join("config.toml"), "").expect("write the configuration");
        let claude = HarnessFixture::install(&bin, &answering("2.1.311"));
        let codex = HarnessFixture::install_as(&bin, "codex", &Scenario::codex_headless("ok"));
        let both = Self {
            temp,
            claude,
            codex,
        };
        let cx = both.cx(
            Interaction::NonInteractive,
            None,
            &Arc::new(Recorder::default()),
        );
        init(&cx, InitRequest::default()).await.expect("init");
        both
    }

    fn cx(
        &self,
        interaction: Interaction,
        prompter: Option<Arc<Answering>>,
        events: &Arc<Recorder>,
    ) -> Context {
        let cx = ContextBuilder::new(self.temp.path().join("reviewer"))
            .vars(hermetic_env(self.temp.path()))
            .var("PATH", self.temp.path().join("bin"))
            .var("PANDRA_CONFIG_FILE", self.temp.path().join("config.toml"))
            .pandra_bin(workspace_bin("pandra"))
            .options(ContextOptions {
                interaction,
                ..ContextOptions::default()
            })
            .build()
            .expect("HOME is set")
            .with_events(Arc::<Recorder>::clone(events));
        match prompter {
            Some(prompter) => cx.with_prompter(prompter),
            None => cx,
        }
    }

    /// Runs on a terminal answered by `prompter`: the run's exit code and the questions asked.
    async fn run_answering(&self, row: usize, keep: Answer) -> (u8, Vec<String>) {
        self.run_picking(Answer::Selected(vec![row]), keep).await
    }

    /// Runs on a terminal whose picker gets `pick`: the run's exit code and the questions asked.
    async fn run_picking(&self, pick: Answer, keep: Answer) -> (u8, Vec<String>) {
        let prompter = Arc::new(Answering {
            pick,
            keep,
            asked: Mutex::new(Vec::new()),
        });
        let events = Arc::new(Recorder::default());
        let cx = self.cx(Interaction::Terminal, Some(Arc::clone(&prompter)), &events);
        let outcome = run_in(&cx, request(), self.temp.path()).await;
        let asked = prompter.asked.lock().expect("not poisoned").clone();
        (outcome.exit_code(), asked)
    }

    fn config(&self) -> String {
        fs::read_to_string(self.temp.path().join("config.toml")).expect("the configuration")
    }
}

/// `harness_ambiguous`'s steps from `events`.
fn ambiguous_steps(events: &Recorder) -> Vec<String> {
    events
        .0
        .lock()
        .expect("not poisoned")
        .iter()
        .find_map(|event| match event {
            Event::Error(error) if error.code == ErrorCode::HarnessAmbiguous => Some(
                error
                    .remediation
                    .iter()
                    .map(|step| step.command.clone().unwrap_or_default())
                    .collect(),
            ),
            _ => None,
        })
        .expect("harness_ambiguous")
}

#[tokio::test]
async fn claude_and_codex_on_path() {
    let steps =
        ["pandra run . --workspace new --harness HARNESS --headless --prompt 'Review the diff.'"];

    // No terminal: the run names both in its message and gives one step.
    let both = Both::new().await;
    let events = Arc::new(Recorder::default());
    let outcome = run_in(
        &both.cx(Interaction::NonInteractive, None, &events),
        request(),
        both.temp.path(),
    )
    .await;
    assert_eq!(outcome.exit_code(), 1);
    assert_eq!(ambiguous_steps(&events), steps);
    assert!(
        !took_prompt(&both.claude) && !took_codex_prompt(&both.codex),
        "a harness started"
    );
    // A package with no prompt and no `--prompt`: the step has the prompt to fill in.
    let events = Arc::new(Recorder::default());
    run_in(
        &both.cx(Interaction::NonInteractive, None, &events),
        RunRequest {
            prompt: PromptChoice::Package,
            ..request()
        },
        both.temp.path(),
    )
    .await;
    assert_eq!(
        ambiguous_steps(&events),
        ["pandra run . --workspace new --harness HARNESS --headless --prompt ..."],
        "no prompt"
    );
    // A detached run's step detaches too.
    let events = Arc::new(Recorder::default());
    run_in(
        &both.cx(Interaction::NonInteractive, None, &events),
        RunRequest {
            options: pandra_ops::RunOptions {
                detach: true,
                ..pandra_ops::RunOptions::default()
            },
            ..request()
        },
        both.temp.path(),
    )
    .await;
    assert_eq!(
        ambiguous_steps(&events),
        ["pandra run . --workspace new --harness HARNESS --detach --prompt 'Review the diff.'"],
        "--detach"
    );

    // A dry run never asks, even on a terminal.
    let prompter = Arc::new(Answering {
        pick: Answer::Selected(vec![1]),
        keep: Answer::Yes,
        asked: Mutex::new(Vec::new()),
    });
    let events = Arc::new(Recorder::default());
    let cx = both.cx(Interaction::Terminal, Some(Arc::clone(&prompter)), &events);
    let error = dry_run(&cx, request())
        .await
        .map(|_| ())
        .expect_err("ambiguous")
        .to_error_object();
    assert_eq!(error.code, ErrorCode::HarnessAmbiguous, "{error:?}");
    assert_eq!(
        *prompter.asked.lock().expect("not poisoned"),
        Vec::<String>::new(),
        "a dry run asked"
    );

    // A cancel at the picker, or at the question that keeps the choice: the run ends, no harness
    // started, and nothing is written.
    for (row, pick, asked_count) in [
        ("the picker", Answer::Cancelled, 1),
        ("the default", Answer::Selected(vec![1]), 2),
    ] {
        let (code, asked) = both.run_picking(pick, Answer::Cancelled).await;
        assert_eq!((code, asked.len()), (130, asked_count), "{row}: {asked:?}");
        assert!(
            !took_codex_prompt(&both.codex) && !took_prompt(&both.claude),
            "{row}"
        );
        assert_eq!(both.config(), "", "{row}");
    }

    // The second row, not kept: the run is Codex's, and the next run asks again.
    let (code, asked) = both.run_answering(1, Answer::No).await;
    assert_eq!(code, 0);
    assert!(took_codex_prompt(&both.codex) && !took_prompt(&both.claude));
    assert_eq!(asked.len(), 2, "{asked:?}");
    assert_eq!(both.config(), "");

    // Kept: the default target is Codex's, and the next run asks nothing.
    let (code, _) = both.run_answering(1, Answer::Yes).await;
    assert_eq!(code, 0);
    let config = both.config();
    assert!(config.contains("target = \"codex\""), "{config}");
    assert!(
        config.contains("[targets.codex]\nharness = \"codex\""),
        "{config}"
    );
    let (code, asked) = both.run_answering(0, Answer::No).await;
    assert_eq!(code, 0);
    assert_eq!(asked, Vec::<String>::new());
    assert!(!took_prompt(&both.claude));
}

/// Whether the fake Codex was asked a turn.
fn took_codex_prompt(harness: &HarnessFixture) -> bool {
    harness.invocations().iter().any(|invocation| {
        invocation
            .stdin
            .iter()
            .any(|line| line.contains("turn/start"))
    })
}

#[tokio::test]
async fn an_unknown_target_is_reported_before_any_harness_is_chosen() {
    let both = Both::new().await;
    fs::write(
        both.temp.path().join("config.toml"),
        "[targets.codex]\nharness = \"codex\"\n",
    )
    .expect("write the configuration");
    let prompter = Arc::new(Answering {
        pick: Answer::Selected(vec![0]),
        keep: Answer::No,
        asked: Mutex::new(Vec::new()),
    });
    let events = Arc::new(Recorder::default());
    let cx = both.cx(Interaction::Terminal, Some(Arc::clone(&prompter)), &events);
    let outcome = run_in(
        &cx,
        RunRequest {
            target: Some("cdoex".to_owned()),
            ..request()
        },
        both.temp.path(),
    )
    .await;

    assert_eq!(outcome.exit_code(), 1);
    assert_eq!(
        *prompter.asked.lock().expect("not poisoned"),
        Vec::<String>::new(),
        "a harness was asked for"
    );
    // A rerun would name the same target, so the only step lists them.
    assert_eq!(
        preflight_failure(&events),
        Some((
            vec![IssueCode::TargetNotFound],
            vec!["pandra config target list".to_owned()],
        ))
    );
    let message = events
        .0
        .lock()
        .expect("not poisoned")
        .iter()
        .find_map(|event| match event {
            Event::Error(error) => error.issues.first().map(|issue| issue.message.clone()),
            _ => None,
        });
    assert_eq!(
        message.as_deref(),
        Some("--target cdoex names no target; the targets are: codex; did you mean `codex`?")
    );
}

#[tokio::test]
async fn the_saved_default_takes_the_next_free_name() {
    let both = Both::new().await;
    fs::write(
        both.temp.path().join("config.toml"),
        "[targets.codex]\nharness = \"claude-code\"\n",
    )
    .expect("write the configuration");

    // Codex, kept as the default.
    let (code, _) = both.run_answering(1, Answer::Yes).await;

    assert_eq!(code, 0);
    let config = both.config();
    assert!(
        config.contains("[targets.codex-default]\nharness = \"codex\"\n"),
        "{config}"
    );
    assert!(config.contains("target = \"codex-default\""), "{config}");
}
