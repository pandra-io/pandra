//! Logical secrets in an agent's variables, through the run: the values the harness starts with,
//! the `PANDRA_SECRET_<NAME>` override, a dry run that reads no store, the stores' credentials
//! kept from the harness, and a secret that cannot be read refused before a session exists.

use std::fs;
use std::path::{Path, PathBuf};

use pandra_ops::dry_run;
use pandra_protocol::{ErrorCode, IssueCode, Outcome, Phase, PlannedVar, SecretRef};
use pandra_test_support::{
    FakeTool, Invocation, ToolAnswer, ToolCall, ToolScenario, assert_secret_absent,
};

use crate::common::runs::{RunFixture, fnox, recorded_fnox, request};

/// The variables the agent declares: a required secret token and an optional note.
const VARIABLES: &str = r#"
[env.GREETER_TOKEN]
description = "API token the agent uses"
required = true
secret = true

[env.GREETER_NOTE]
description = "A note"
"#;

/// The value the fake fnox prints, before its newline, for every read.
const STORE_VALUE: &str = "dummy-store-value-11";

/// The project with the two variables declared, and a directory `work` for the test's inputs.
async fn greeter() -> RunFixture {
    let f = RunFixture::new().await;
    let definition = f.project().join("pandra.toml");
    let mut text = fs::read_to_string(&definition).expect("read the definition");
    text.push_str(VARIABLES);
    fs::write(&definition, text).expect("write the definition");
    fs::create_dir(work(&f)).expect("create the inputs directory");
    f
}

/// Where a test keeps its inputs: the files a secret reads and the command's marker.
fn work(f: &RunFixture) -> PathBuf {
    f.temp.path().join("work")
}

/// The agent's table, setting `GREETER_TOKEN` from secret `token` and `GREETER_NOTE` from `note`.
fn agent_env(f: &RunFixture, token: &str, note: &str) -> String {
    let identity = fs::canonicalize(f.project()).expect("canonical project");
    format!(
        "[agents.\"{}\"]\nenv.GREETER_TOKEN = {{ secret = \"{token}\" }}\n\
         env.GREETER_NOTE = {{ secret = \"{note}\" }}\n",
        identity.display()
    )
}

/// A `command` secret `greeter-cmd` that creates the returned marker and prints
/// `dummy-cmd-value-42`, and a `file` secret `greeter-file` that holds `dummy-file-value-7a1`,
/// their values written to `work`. The context's `PATH` holds only the fakes, so the command names
/// `cat` by its path.
fn host_secrets(f: &RunFixture) -> (String, PathBuf) {
    let marker = work(f).join("cmd-ran");
    let value_file = work(f).join("cmd-value");
    fs::write(&value_file, "dummy-cmd-value-42").expect("write the command's value");
    let file = work(f).join("token-file");
    fs::write(&file, "dummy-file-value-7a1\n").expect("write the file's value");
    let config = format!(
        "[secrets.greeter-cmd]\ncommand = \": > {}; /bin/cat {}\"\n\n[secrets.greeter-file]\nfile = \"{}\"\n\n",
        marker.display(),
        value_file.display(),
        file.display()
    );
    (config, marker)
}

/// The starts of the harness that ran a conversation, oldest first; `--version` probes excluded.
fn conversations(f: &RunFixture) -> Vec<Invocation> {
    f.harness()
        .invocations()
        .into_iter()
        .filter(|invocation| invocation.argv.iter().any(|arg| arg == "-p"))
        .collect()
}

/// The variables matching `matches` that any start of the harness received, probes included, each
/// with the index of its start.
fn harness_vars(f: &RunFixture, matches: fn(&str) -> bool) -> Vec<(usize, String)> {
    f.harness()
        .invocations()
        .into_iter()
        .enumerate()
        .flat_map(|(start, invocation)| {
            invocation
                .env
                .into_keys()
                .filter(|name| matches(name))
                .map(move |name| (start, name))
        })
        .collect()
}

/// The last conversation's value of each of the agent's variables.
fn greeter_vars(f: &RunFixture) -> (Option<String>, Option<String>) {
    let start = conversations(f).pop().expect("a conversation");
    (
        start.env.get("GREETER_TOKEN").cloned(),
        start.env.get("GREETER_NOTE").cloned(),
    )
}

/// The entries of `dir` under the data directory; none when it does not exist.
fn entries(f: &RunFixture, dir: &str) -> Vec<String> {
    match fs::read_dir(f.data_dir().join(dir)) {
        Ok(entries) => entries
            .map(|entry| {
                entry
                    .expect("an entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(error) => panic!("read {dir}: {error}"),
    }
}

/// The run records and sessions under the data directory, which a refused run leaves empty.
fn sessions_and_runs(f: &RunFixture) -> (Vec<String>, Vec<String>) {
    let records = entries(f, "run")
        .into_iter()
        .filter(|name| {
            Path::new(name)
                .extension()
                .is_some_and(|extension| extension == "json")
        })
        .collect();
    (entries(f, "sessions"), records)
}

/// Pandra's state directory under the home.
fn state_dir(f: &RunFixture) -> PathBuf {
    f.temp.path().join("home/.local/state/pandra")
}

/// Checks that `value` is in no file of the data and state directories.
fn assert_kept_off_disk(f: &RunFixture, value: &str) {
    for dir in [f.data_dir(), state_dir(f)] {
        if dir.exists() {
            assert_secret_absent(&dir, value);
        }
    }
}

/// A fake fnox that prints [`STORE_VALUE`] for every read.
fn fnox_printing_store_value() -> ToolScenario {
    fnox(vec![ToolAnswer::ok(
        &["get", "PANDRA_VALUE"],
        &format!("{STORE_VALUE}\n"),
    )])
}

/// The fake fnox, with `op` and `bw` on `PATH` for fnox to find, and the configuration naming it
/// with secrets in 1Password and Bitwarden.
fn store_tools(f: &RunFixture, scenario: &ToolScenario) -> (FakeTool, String) {
    let fnox = FakeTool::install(&f.bin(), "fnox", scenario);
    FakeTool::install(&f.bin(), "op", &ToolScenario::default());
    FakeTool::install(&f.bin(), "bw", &ToolScenario::default());
    let config = format!(
        "[fnox]\npath = \"{}\"\n\n[secrets.greeter-op]\n1password = \"op://Work/Greeter/token\"\n\n\
         [secrets.greeter-bw]\nbitwarden = \"Greeter\"\n\n",
        fnox.path.display()
    );
    (fnox, config)
}

/// The reads the fake fnox answered, `--version` checks excluded.
fn reads(fnox: &FakeTool) -> Vec<ToolCall> {
    fnox.calls()
        .into_iter()
        .filter(|call| !call.argv.iter().any(|arg| arg == "--version"))
        .collect()
}

/// The store a fnox read was configured for.
fn store_of(call: &ToolCall) -> &'static str {
    let config = call.config.as_deref().expect("fnox reads a configuration");
    if config.contains("type = \"1password\"") {
        "1password"
    } else if config.contains("type = \"bitwarden\"") {
        "bitwarden"
    } else {
        panic!("an unexpected store: {config}")
    }
}

#[tokio::test]
async fn an_agents_secrets_reach_the_harness() {
    let f = greeter().await;
    let (host, marker) = host_secrets(&f);
    f.configure(&format!(
        "{host}{}",
        agent_env(&f, "greeter-cmd", "greeter-file")
    ));

    let outcome = f.run(request()).await;

    assert_eq!(outcome.result.outcome, Outcome::Completed, "{}", f.events());
    assert_eq!(
        greeter_vars(&f),
        (
            Some("dummy-cmd-value-42".to_owned()),
            // The file's one trailing newline is removed.
            Some("dummy-file-value-7a1".to_owned())
        )
    );
    assert!(marker.exists(), "the command ran when the run started");
    assert_kept_off_disk(&f, "dummy-cmd-value-42");
    assert_kept_off_disk(&f, "dummy-file-value-7a1");
}

#[tokio::test]
async fn an_override_replaces_the_store_and_reaches_no_child() {
    let f = greeter().await;
    let (host, marker) = host_secrets(&f);
    f.configure(&format!(
        "{host}{}",
        agent_env(&f, "greeter-cmd", "greeter-file")
    ));

    for (row, value) in [("a value", "dummy-override-9"), ("empty", "")] {
        let cx = f.context(&[("PANDRA_SECRET_GREETER_CMD", value.to_owned())]);
        let outcome = f.run_in(&cx, request()).await;

        assert_eq!(
            outcome.result.outcome,
            Outcome::Completed,
            "{row}: {}",
            f.events()
        );
        assert_eq!(
            greeter_vars(&f).0.as_deref(),
            Some(value),
            "{row}: GREETER_TOKEN"
        );
        assert!(!marker.exists(), "{row}: the command ran under an override");
    }
    // The probes included: no start of the harness receives an override.
    let leaked = harness_vars(&f, |name| name.starts_with("PANDRA_SECRET_"));
    assert_eq!(leaked, Vec::<(usize, String)>::new());
    assert_kept_off_disk(&f, "dummy-override-9");
}

#[tokio::test]
async fn a_dry_run_reads_no_store() {
    let f = greeter().await;
    let (host, marker) = host_secrets(&f);
    let (fnox, stores) = store_tools(&f, &fnox_printing_store_value());
    let cx = f.context(&[("BW_SESSION", "dummy-session".to_owned())]);

    let mut planned = Vec::new();
    for (token, note) in [
        ("greeter-cmd", "greeter-file"),
        ("greeter-op", "greeter-bw"),
    ] {
        f.configure(&format!("{stores}{host}{}", agent_env(&f, token, note)));
        let document = dry_run(&cx, request()).await.expect("a plan");
        assert_eq!(document.problems, [], "{token}");
        planned.extend(document.plan.environment.into_iter().map(|var| match var {
            PlannedVar::Secret { name, secret, .. } => (name, secret),
            PlannedVar::Literal { name, .. } => panic!("{name} is planned as a literal"),
            PlannedVar::Inherited { name, .. } => panic!("{name} is planned as inherited"),
        }));
    }

    let secret = |name: &str, store: &str| SecretRef {
        name: name.to_owned(),
        store: store.to_owned(),
    };
    assert_eq!(
        planned,
        [
            ("GREETER_NOTE".to_owned(), secret("greeter-file", "file")),
            ("GREETER_TOKEN".to_owned(), secret("greeter-cmd", "command")),
            ("GREETER_NOTE".to_owned(), secret("greeter-bw", "bitwarden")),
            (
                "GREETER_TOKEN".to_owned(),
                secret("greeter-op", "1password")
            ),
        ]
    );
    assert!(!marker.exists(), "the command ran");
    assert_eq!(reads(&fnox).len(), 0, "a store was read through fnox");
    assert_eq!(conversations(&f), [], "the harness ran a conversation");
}

#[tokio::test]
async fn an_unreadable_secret_leaves_no_session() {
    let f = greeter().await;
    let (host, _) = host_secrets(&f);
    let missing = work(&f).join("later-file");
    let failing = format!(
        "{host}[secrets.failing-cmd]\ncommand = \"echo 'greeter: no token for you' >&2; exit 3\"\n\n\
         [secrets.later-file]\nfile = \"{}\"\n\n",
        missing.display()
    );

    for (row, token, note, code, message) in [
        (
            "a failing command",
            "failing-cmd",
            "greeter-file",
            ErrorCode::SecretUnreadable,
            "`echo 'greeter: no token for you' >&2; exit 3` failed (exit 3), so secret \
             \"failing-cmd\" could not be read\n  greeter: no token for you"
                .to_owned(),
        ),
        (
            "a missing file",
            "greeter-cmd",
            "later-file",
            ErrorCode::SecretMissing,
            format!(
                "secret \"later-file\" (file {}): no value there",
                missing.display()
            ),
        ),
    ] {
        f.configure(&format!("{failing}{}", agent_env(&f, token, note)));

        let outcome = f.run(request()).await;

        assert_eq!(outcome.result.session_id, None, "{row}");
        let error = f.last_error();
        assert_eq!(error.code, code, "{row}");
        assert_eq!(error.message, message, "{row}");
        assert_eq!(
            conversations(&f),
            [],
            "{row}: the harness ran a conversation"
        );
        assert_eq!(
            sessions_and_runs(&f),
            (Vec::new(), Vec::new()),
            "{row}: sessions and run records"
        );
    }
}

#[tokio::test]
async fn store_secrets_reach_the_harness_without_the_stores_credentials() {
    let f = greeter().await;
    let (fnox, stores) = store_tools(&f, &fnox_printing_store_value());
    f.configure(&format!(
        "{stores}{}",
        agent_env(&f, "greeter-op", "greeter-bw")
    ));
    let cx = f.context(&[
        ("BW_SESSION", "dummy-session".to_owned()),
        ("OP_SERVICE_ACCOUNT_TOKEN", "ops_dummy".to_owned()),
    ]);

    let outcome = f.run_in(&cx, request()).await;

    assert_eq!(outcome.result.outcome, Outcome::Completed, "{}", f.events());
    assert_eq!(
        greeter_vars(&f),
        (Some(STORE_VALUE.to_owned()), Some(STORE_VALUE.to_owned()))
    );
    // The probes included: no start of the harness receives a store's credential.
    let kept = harness_vars(&f, |name| {
        name == "BW_SESSION" || name == "OP_SERVICE_ACCOUNT_TOKEN"
    });
    assert_eq!(kept, Vec::<(usize, String)>::new());
    // Each store's read gets that store's own credential.
    let mut credentials: Vec<(&str, Option<String>, Option<String>)> = reads(&fnox)
        .iter()
        .map(|call| {
            (
                store_of(call),
                call.env.get("BW_SESSION").cloned(),
                call.env.get("OP_SERVICE_ACCOUNT_TOKEN").cloned(),
            )
        })
        .collect();
    credentials.sort();
    assert_eq!(
        credentials,
        [
            ("1password", None, Some("ops_dummy".to_owned())),
            ("bitwarden", Some("dummy-session".to_owned()), None),
        ]
    );
    assert_kept_off_disk(&f, STORE_VALUE);
}

#[tokio::test]
async fn a_store_failure_leaves_no_session() {
    let f = greeter().await;
    let (host, _) = host_secrets(&f);
    let (fnox_tool, stores) = store_tools(&f, &ToolScenario::default());
    let cx = f.context(&[("BW_SESSION", "dummy-session".to_owned())]);

    // The token comes from the command, so the one store's report is the run's only failure.
    for (report, note, code, issue, message) in [
        (
            "bitwarden-not-found",
            "greeter-bw",
            ErrorCode::SecretMissing,
            IssueCode::SecretMissing,
            "secret \"greeter-bw\" (Bitwarden Greeter): no value there",
        ),
        (
            "onepassword-item-missing",
            "greeter-op",
            ErrorCode::SecretUnreadable,
            IssueCode::SecretUnreadable,
            "secret \"greeter-op\" (1Password op://Work/Greeter/token): the tool that reads \
             1Password failed: 1Password: command failed: \\\"GitHub\\\" isn't an item in the \
             \\\"Private\\\" vault. Specify the item with its UUID, name, or domain.",
        ),
        (
            "bitwarden-not-logged-in",
            "greeter-bw",
            ErrorCode::SecretStoreUnavailable,
            IssueCode::SecretStoreUnavailable,
            "secret \"greeter-bw\" (Bitwarden Greeter): Bitwarden is not signed in",
        ),
    ] {
        fnox_tool.set_scenario(&fnox(recorded_fnox(report)));
        f.configure(&format!(
            "{stores}{host}{}",
            agent_env(&f, "greeter-cmd", note)
        ));

        let outcome = f.run_in(&cx, request()).await;

        assert_eq!(outcome.result.session_id, None, "{report}");
        let error = f.last_error();
        assert_eq!(error.code, code, "{report}");
        let issues: Vec<IssueCode> = error.issues.iter().map(|issue| issue.code).collect();
        assert_eq!(issues, [issue], "{report}");
        assert_eq!(error.message, message, "{report}");
        assert_eq!(
            conversations(&f),
            [],
            "{report}: the harness ran a conversation"
        );
        assert_eq!(
            sessions_and_runs(&f),
            (Vec::new(), Vec::new()),
            "{report}: sessions and run records"
        );
    }
}

#[tokio::test]
async fn a_run_its_checks_refuse_has_left_the_build() {
    let f = greeter().await;
    let cx = f.context(&[]);
    let outcome = f.run_in(&cx, request()).await;
    assert_eq!(outcome.result.session_id, None);
    assert_eq!(f.last_error().issues[0].code, IssueCode::EnvMissing);
    // The build succeeded, so the failure belongs to the next phase, which a terminal marks.
    assert_eq!(
        f.phases(),
        [Phase::Building, Phase::Preparing],
        "{}",
        f.events()
    );
    // Each description is shown as "To <description>:", so each reads on its own.
    let steps: Vec<String> = f
        .last_error()
        .remediation
        .iter()
        .map(|step| step.description.clone())
        .collect();
    assert_eq!(
        steps[..3],
        [
            "store the value under a logical secret",
            "give it to the agent",
            "set the environment variable GREETER_TOKEN for the run instead, from your secret manager",
        ],
        "{steps:?}"
    );
}
