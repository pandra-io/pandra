//! `pandra harness login`: the harness's own sign-in, started after every check and question,
//! with the installation a run would use.

use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use pandra_ops::testing::ContextBuilder;
use pandra_ops::{
    Answer, Context, ContextOptions, HarnessLoginOutcome, HarnessLoginRequest, Interaction,
    OpError, Question, harness_login,
};
use pandra_protocol::{ErrorCode, Event, HarnessKind, IssueCode};
use pandra_test_support::{
    FakeRelease, FakeReleaseServer, HarnessFixture, Scenario, Step, TempDir, hermetic_env,
};

use crate::common::Recorder;
use crate::scripted_prompter::ScriptedPrompter;

/// What the fake `claude` prints for `--version`.
const CLAUDE_VERSION: &str = "2.1.285 (Claude Code)";

/// The newest release the fake bucket offers.
const NEWEST: &str = "2.1.311";

/// A sign-in that ends with `steps`, as the fake `claude` plays it.
fn claude_signs_in(steps: Vec<Step>) -> Scenario {
    Scenario {
        version: CLAUDE_VERSION.to_owned(),
        steps,
    }
}

/// A release whose program prints its version and writes the arguments of any other start to
/// `login-args` in the home, so a test sees that the installed program signed in.
fn recording_release(version: &str) -> FakeRelease {
    let script = format!(
        "#!/bin/sh\ncase \"$1\" in --version) echo \"{version} (Claude Code)\";; *) echo \"$@\" > \"$HOME/login-args\";; esac\n"
    );
    FakeRelease::everywhere(version, script.into_bytes())
}

/// A home, a `bin` for `PATH`, a working directory, a configuration file, a fake release bucket,
/// and the events every context records.
struct Login {
    temp: TempDir,
    server: FakeReleaseServer,
    events: Arc<Recorder>,
}

impl Login {
    fn new() -> Self {
        let temp = TempDir::new();
        fs::create_dir(temp.path().join("bin")).expect("create bin");
        fs::create_dir(temp.path().join("work")).expect("create the working directory");
        fs::write(temp.path().join("config.toml"), "").expect("write the configuration");
        let server = FakeReleaseServer::start(NEWEST, vec![recording_release(NEWEST)]);
        Self {
            temp,
            server,
            events: Arc::default(),
        }
    }

    fn bin(&self) -> PathBuf {
        self.temp.path().join("bin")
    }

    fn work(&self) -> PathBuf {
        self.temp.path().join("work")
    }

    fn config_file(&self) -> PathBuf {
        self.temp.path().join("config.toml")
    }

    fn config(&self, text: &str) {
        fs::write(self.config_file(), text).expect("write the configuration");
    }

    fn data(&self) -> PathBuf {
        self.temp.path().join("home/.local/share/pandra")
    }

    /// A context off a terminal, with `extra` variables.
    fn cx(&self, interaction: Interaction, extra: &[(&str, &str)]) -> Context {
        ContextBuilder::new(self.work())
            .vars(hermetic_env(self.temp.path()))
            .var("PATH", self.bin())
            .var("SSL_CERT_FILE", self.server.ca_file())
            .vars(
                extra
                    .iter()
                    .map(|&(name, value)| (OsString::from(name), OsString::from(value))),
            )
            .options(ContextOptions {
                config_file: Some(self.config_file()),
                harness_releases_base: Some(self.server.base_url()),
                interaction,
                ..ContextOptions::default()
            })
            .build()
            .expect("HOME is set")
            .with_events(Arc::<Recorder>::clone(&self.events))
    }

    fn off_terminal(&self) -> Context {
        self.cx(Interaction::NonInteractive, &[])
    }

    /// A terminal whose questions `prompter` answers.
    fn terminal(&self, prompter: &Arc<ScriptedPrompter>) -> Context {
        self.cx(Interaction::Terminal, &[])
            .with_prompter(Arc::<ScriptedPrompter>::clone(prompter))
    }

    /// The fake harness on `PATH` as `program`.
    fn on_path(&self, program: &str, scenario: &Scenario) -> HarnessFixture {
        HarnessFixture::install_as(&self.bin(), program, scenario)
    }

    /// The fake harness as a managed Claude Code of `version`.
    fn managed(&self, version: &str) -> HarnessFixture {
        let dir = self.data().join("harnesses/claude-code").join(version);
        fs::create_dir_all(&dir).expect("create the version directory");
        HarnessFixture::install_managed(
            &dir,
            &Scenario {
                version: format!("{version} (Claude Code)"),
                steps: vec![Step::Exit(0)],
            },
        )
    }

    /// The lines of each notice, in order.
    fn notices(&self) -> Vec<Vec<String>> {
        self.events
            .events()
            .into_iter()
            .filter_map(|event| match event {
                Event::Notice(lines) => Some(lines),
                _ => None,
            })
            .collect()
    }

    /// Every path under the data directory, relative to it.
    fn listing(&self) -> Vec<PathBuf> {
        let mut found = Vec::new();
        walk(&self.data(), &self.data(), &mut found);
        found.sort();
        found
    }
}

fn walk(root: &Path, dir: &Path, found: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries {
        let path = entry.expect("an entry").path();
        found.push(path.strip_prefix(root).expect("under the root").to_owned());
        if path.is_dir() && !path.is_symlink() {
            walk(root, &path, found);
        }
    }
}

fn request(harness: HarnessKind, provider: Option<&str>, args: &[&str]) -> HarnessLoginRequest {
    HarnessLoginRequest {
        harness,
        provider: provider.map(str::to_owned),
        args: args.iter().map(Into::into).collect(),
    }
}

fn claude(args: &[&str]) -> HarnessLoginRequest {
    request(HarnessKind::ClaudeCode, None, args)
}

/// The fake's starts other than its `--version` probe, each as its arguments after the program.
fn sign_ins(harness: &HarnessFixture) -> Vec<Vec<String>> {
    harness
        .invocations()
        .into_iter()
        .map(|invocation| invocation.argv[1..].to_vec())
        .filter(|args| args != &["--version"])
        .collect()
}

/// The first column of each choice of the one question asked.
fn choices(prompter: &ScriptedPrompter) -> Vec<String> {
    let asked = prompter.asked();
    let Some(Question::Select { choices, .. }) = asked.first() else {
        panic!("a choice of ways: {asked:?}");
    };
    choices
        .iter()
        .map(|choice| choice.cells[0].clone())
        .collect()
}

fn issue_codes(error: &OpError) -> Vec<IssueCode> {
    error
        .to_error_object()
        .issues
        .iter()
        .map(|issue| issue.code)
        .collect()
}

#[tokio::test]
async fn off_a_terminal_the_default_way_starts_and_its_exit_code_is_kept() {
    let f = Login::new();
    let harness = f.on_path("claude", &claude_signs_in(vec![Step::Exit(3)]));

    let outcome = harness_login(&f.off_terminal(), &claude(&[]))
        .await
        .expect("signed in");

    assert_eq!(outcome, HarnessLoginOutcome { exit_code: 3 });
    assert_eq!(sign_ins(&harness), [["auth", "login"]]);
    assert_eq!(
        f.notices(),
        [[
            "Signing in with claude-code 2.1.285 on PATH".to_owned(),
            format!("  {}/claude auth login", f.bin().display()),
        ]]
    );
    let events = f.events.events();
    assert_eq!(
        events.last(),
        Some(&Event::HarnessTakesTerminal),
        "{events:?}"
    );
}

#[tokio::test]
async fn arguments_after_the_separator_are_passed_and_nothing_is_asked() {
    let f = Login::new();
    let harness = f.on_path("claude", &claude_signs_in(vec![Step::Exit(0)]));
    let prompter = Arc::new(ScriptedPrompter::default());

    harness_login(&f.terminal(&prompter), &claude(&["--sso"]))
        .await
        .expect("signed in");

    assert_eq!(sign_ins(&harness), [["auth", "login", "--sso"]]);
    assert_eq!(prompter.asked(), Vec::<Question>::new());
}

#[tokio::test]
async fn the_chosen_way_adds_its_option() {
    let f = Login::new();
    let harness = f.on_path("claude", &claude_signs_in(vec![Step::Exit(0)]));
    let prompter = Arc::new(ScriptedPrompter::new(
        vec![Answer::Selected(vec![1])],
        vec![],
    ));

    harness_login(&f.terminal(&prompter), &claude(&[]))
        .await
        .expect("signed in");

    assert_eq!(sign_ins(&harness), [["auth", "login", "--console"]]);
    assert_eq!(
        choices(&prompter),
        [
            "Claude subscription",
            "Anthropic Console account (API usage billing)"
        ]
    );
    let asked = prompter.asked();
    let Some(Question::Select { message, .. }) = asked.first() else {
        panic!("a choice of ways: {asked:?}");
    };
    assert_eq!(message, "How do you sign in to claude-code?");
}

#[tokio::test]
async fn a_cancelled_question_starts_and_writes_nothing() {
    let f = Login::new();
    let harness = f.on_path("claude", &claude_signs_in(vec![Step::Exit(0)]));
    let prompter = Arc::new(ScriptedPrompter::new(vec![Answer::Cancelled], vec![]));
    let before = f.listing();

    let error = harness_login(&f.terminal(&prompter), &claude(&[]))
        .await
        .expect_err("cancelled");

    assert_eq!(error.code(), ErrorCode::Interrupted);
    assert_eq!(harness.invocations().len(), 0, "not even --version");
    assert_eq!(f.listing(), before);
}

#[tokio::test]
async fn pi_signs_in_to_the_provider_given() {
    let f = Login::new();
    let pi = Scenario {
        version: "1.5.2".to_owned(),
        steps: vec![Step::Exit(0)],
    };
    let harness = f.on_path("pi", &pi);
    let prompter = Arc::new(ScriptedPrompter::new(
        vec![Answer::Selected(vec![1])],
        vec![],
    ));

    harness_login(
        &f.terminal(&prompter),
        &request(HarnessKind::Pi, Some("anthropic"), &[]),
    )
    .await
    .expect("signed in");

    assert_eq!(
        sign_ins(&harness),
        [["auth", "login", "anthropic", "--api-key"]]
    );
    assert_eq!(
        choices(&prompter),
        ["anthropic account", "anthropic API key"]
    );
}

#[tokio::test]
async fn a_harness_with_one_way_starts_it_without_a_question() {
    let f = Login::new();
    let agy = Scenario {
        version: "1.5.24".to_owned(),
        steps: vec![Step::Exit(0)],
    };
    let harness = f.on_path("agy", &agy);
    let prompter = Arc::new(ScriptedPrompter::default());

    harness_login(
        &f.terminal(&prompter),
        &request(HarnessKind::Antigravity, None, &[]),
    )
    .await
    .expect("signed in");

    assert_eq!(sign_ins(&harness), [Vec::<String>::new()]);
    assert_eq!(prompter.asked(), Vec::<Question>::new());
    assert_eq!(
        f.notices(),
        [[
            "Signing in with antigravity 1.5.24 on PATH".to_owned(),
            format!("  {}/agy", f.bin().display()),
        ]]
    );
}

#[tokio::test]
async fn the_antigravity_sign_in_turns_off_its_self_update_as_runs_do() {
    let f = Login::new();
    let agy = Scenario {
        version: "1.5.24".to_owned(),
        steps: vec![Step::Exit(0)],
    };
    let harness = f.on_path("agy", &agy);
    let cx = f.cx(
        Interaction::NonInteractive,
        &[("AGY_CLI_DISABLE_AUTO_UPDATE", "false")],
    );

    harness_login(&cx, &request(HarnessKind::Antigravity, None, &[]))
        .await
        .expect("signed in");

    let invocations = harness.invocations();
    let start = invocations.last().expect("the sign-in");
    assert_eq!(
        start
            .env
            .get("AGY_CLI_DISABLE_AUTO_UPDATE")
            .map(String::as_str),
        Some("true")
    );
}

#[tokio::test]
async fn a_provider_is_required_for_pi_and_refused_for_the_others() {
    let f = Login::new();
    let claude = f.on_path("claude", &claude_signs_in(vec![Step::Exit(0)]));
    let pi = f.on_path(
        "pi",
        &Scenario {
            version: "1.5.2".to_owned(),
            steps: vec![Step::Exit(0)],
        },
    );
    let rows = [
        (
            "pi without a provider",
            request(HarnessKind::Pi, None, &[]),
            "`harness login pi` needs --provider PROVIDER",
        ),
        (
            "claude-code with one",
            request(HarnessKind::ClaudeCode, Some("anthropic"), &[]),
            "`harness login claude-code` takes no --provider",
        ),
    ];
    for (row, request, message) in rows {
        let error = harness_login(&f.off_terminal(), &request)
            .await
            .expect_err(row);

        assert_eq!(
            (error.code(), error.to_error_object().message.as_str()),
            (ErrorCode::UsageError, message),
            "{row}"
        );
    }
    assert_eq!(claude.invocations().len() + pi.invocations().len(), 0);
}

#[tokio::test]
async fn a_nested_invocation_is_refused() {
    let f = Login::new();
    let harness = f.on_path("claude", &claude_signs_in(vec![Step::Exit(0)]));
    let cx = f.cx(
        Interaction::NonInteractive,
        &[("PANDRA_RUN_ID", "01961b2a-0f4e-7cc4-9b1f-6a4d1f0c8e2a")],
    );

    let error = harness_login(&cx, &claude(&[])).await.expect_err("nested");

    assert_eq!(error.code(), ErrorCode::NestedRefused);
    assert_eq!(harness.invocations().len(), 0);
}

#[tokio::test]
async fn the_preamble_says_why_the_installation_was_chosen() {
    let rows: [(&str, &str, &str); 3] = [
        ("a version pin", "version = \"2.1.300\"", "(pinned)"),
        ("a path pin", "path = \"PATH_PIN\"", "(pinned)"),
        ("the newest managed", "", "(managed)"),
    ];
    for (row, setting, reason) in rows {
        let f = Login::new();
        let managed = f.managed("2.1.300");
        let pinned_dir = f.temp.path().join("pinned");
        fs::create_dir(&pinned_dir).expect("create the pinned program's directory");
        let pinned = HarnessFixture::install(&pinned_dir, &claude_signs_in(vec![Step::Exit(0)]));
        let setting = setting.replace("PATH_PIN", &pinned_dir.join("claude").display().to_string());
        f.config(&format!("[harnesses.claude-code]\n{setting}\n"));

        harness_login(&f.off_terminal(), &claude(&[]))
            .await
            .expect(row);

        let (started, version) = if row == "a path pin" {
            (&pinned, "2.1.285")
        } else {
            (&managed, "2.1.300")
        };
        assert_eq!(sign_ins(started), [["auth", "login"]], "{row}");
        assert_eq!(
            f.notices()[0][0],
            format!("Signing in with claude-code {version} {reason}"),
            "{row}"
        );
    }
}

#[tokio::test]
async fn the_users_environment_and_directory_reach_the_sign_in() {
    let f = Login::new();
    let harness = f.on_path("claude", &claude_signs_in(vec![Step::Exit(0)]));
    let cx = f.cx(Interaction::NonInteractive, &[("SIGN_IN_PROBE", "kept")]);

    harness_login(&cx, &claude(&[])).await.expect("signed in");

    let invocations = harness.invocations();
    let start = invocations.last().expect("the sign-in");
    assert_eq!(
        (
            start.env.get("SIGN_IN_PROBE").map(String::as_str),
            start.env.get("CLAUDE_CONFIG_DIR"),
            &start.cwd,
        ),
        (Some("kept"), None, &f.work())
    );
}

#[tokio::test]
async fn off_a_terminal_a_missing_harness_names_its_install() {
    let f = Login::new();

    let error = harness_login(&f.off_terminal(), &claude(&[]))
        .await
        .expect_err("not installed");

    assert_eq!(error.code(), ErrorCode::PreflightFailed);
    assert_eq!(issue_codes(&error), [IssueCode::HarnessNotFound]);
    let object = error.to_error_object();
    assert!(
        object.remediation.iter().any(|step| step
            .command
            .as_deref()
            .is_some_and(|command| command.ends_with("harness install claude-code"))),
        "{object:?}"
    );
    assert_eq!(f.server.requests(), Vec::<String>::new());
}

#[tokio::test]
async fn on_a_terminal_the_newest_is_installed_and_signs_in() {
    let f = Login::new();
    let prompter = Arc::new(ScriptedPrompter::new(
        vec![Answer::Selected(vec![0]), Answer::Yes],
        vec![],
    ));

    let outcome = harness_login(&f.terminal(&prompter), &claude(&[]))
        .await
        .expect("installed and signed in");

    assert_eq!(outcome, HarnessLoginOutcome { exit_code: 0 });
    let dir = f.data().join("harnesses/claude-code").join(NEWEST);
    assert_eq!(
        fs::read_to_string(f.temp.path().join("home/login-args")).expect("the program's arguments"),
        "auth login\n"
    );
    let mode = fs::metadata(dir.join("claude"))
        .expect("the program")
        .permissions()
        .mode();
    assert_eq!(mode & 0o111, 0o111);
}

#[tokio::test]
async fn a_declined_install_downloads_starts_and_writes_nothing() {
    let f = Login::new();
    let prompter = Arc::new(ScriptedPrompter::new(
        vec![Answer::Selected(vec![0]), Answer::No],
        vec![],
    ));
    let before = f.listing();

    let error = harness_login(&f.terminal(&prompter), &claude(&[]))
        .await
        .expect_err("declined");

    assert_eq!(error.code(), ErrorCode::PreflightFailed);
    let object = error.to_error_object();
    assert_eq!(object.issues[0].code, IssueCode::HarnessNotFound);
    assert!(
        object.issues[0].message.contains("installation declined"),
        "{}",
        object.issues[0].message
    );
    assert!(
        f.server
            .requests()
            .iter()
            .all(|request| !request.ends_with("/claude")),
        "{:?}",
        f.server.requests()
    );
    assert_eq!(f.listing(), before);
}

#[tokio::test]
async fn a_signal_gives_128_plus_its_number() {
    let f = Login::new();
    f.on_path("claude", &claude_signs_in(vec![Step::KillSelf(15)]));

    let outcome = harness_login(&f.off_terminal(), &claude(&[]))
        .await
        .expect("ended");

    assert_eq!(outcome, HarnessLoginOutcome { exit_code: 143 });
}
