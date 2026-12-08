//! The variables that reach the harness: nested runs, the host login, configured variables, and a shared environment.

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;

use pandra_ops::session::{ResumePrompt, ResumeRequest, SessionChoice};
use pandra_ops::testing::ContextBuilder;
use pandra_ops::{GuildOptions, MemberRunRequest, member_run};
use pandra_protocol::{InteractionMode, Outcome};
use pandra_state::home_dir;
use pandra_test_support::{HarnessFixture, Invocation, Scenario, workspace_bin};
use serde_json::json;

use super::{ANSWER, entries, session_of};
use crate::common::runs::{RunFixture, request};

/// A variable that must never reach the harness, with a value to look for.
const CANARY: (&str, &str) = ("PANDRA_SECRET_TOKEN", "canary-7f3a9c");

#[tokio::test]
async fn nested_variables_reach_the_harness() {
    let f = RunFixture::builder()
        .scenario(&Scenario::answer(ANSWER))
        .vars(&[CANARY])
        .build()
        .await;

    let without = f.run(request()).await;
    let config = f
        .context(&[])
        .config_path()
        .expect("a configuration file")
        .path()
        .to_path_buf();
    fs::create_dir_all(config.parent().expect("a directory")).expect("create the directory");
    fs::write(&config, "").expect("write the configuration");
    let with = f.run(request()).await;

    // A run its agent starts: its environment names the first run as `PANDRA_RUN_ID`.
    let first_run = f.record(&session_of(&without)).runs[0].run_id;
    let nested_cx = f.context(&[("PANDRA_RUN_ID", first_run.to_string())]);
    let nested = f.run_in(&nested_cx, request()).await;

    let [first, second, third] = f.conversations().try_into().expect("three conversations");
    for (outcome, invocation, parent) in [
        (&without, &first, None),
        (&with, &second, None),
        (&nested, &third, Some(first_run.to_string())),
    ] {
        let record = f.record(&session_of(outcome));
        let env = &invocation.env;
        assert_eq!(
            env.get("PANDRA_RUN_ID"),
            Some(&record.runs[0].run_id.to_string())
        );
        assert_eq!(env.get("PANDRA_PARENT_RUN_ID"), parent.as_ref());
        assert_eq!(
            env.get("PANDRA_AGENT"),
            Some(&record.agent.identity.to_string())
        );
        assert_eq!(
            env.get("PANDRA_AGENT_DIGEST"),
            Some(&record.agent.package_digest.to_string())
        );
        assert_eq!(
            env.get("PANDRA_HARNESS").map(String::as_str),
            Some("claude-code")
        );
        assert_eq!(
            env.get("PANDRA_BIN").map(PathBuf::from),
            Some(workspace_bin("pandra"))
        );
        let leaked: BTreeMap<&String, &String> = env
            .iter()
            .filter(|(name, value)| name.starts_with("PANDRA_SECRET_") || value.contains(CANARY.1))
            .collect();
        assert!(leaked.is_empty(), "{leaked:?}");
    }
    assert_eq!(first.env.get("PANDRA_CONFIG_FILE"), None);
    assert_eq!(
        second.env.get("PANDRA_CONFIG_FILE").map(PathBuf::from),
        Some(config)
    );
}

/// An agent that runs Pandra again starts it with the parent run's `CLAUDE_CONFIG_DIR`, which
/// names the parent's harness home; the nested run must still take the user's login from where
/// the host keeps it.
#[tokio::test]
async fn nested_runs_find_the_host_login() {
    let f = RunFixture::with_scenario(&Scenario::answer(ANSWER)).await;
    let host_dir = f.temp.path().join("home").join(".claude");
    fs::create_dir_all(&host_dir).expect("create the host configuration directory");
    fs::write(
        host_dir.join("settings.json"),
        r#"{"env":{"ANTHROPIC_MODEL":"host-model"}}"#,
    )
    .expect("write the host settings");

    let parent = f.run(request()).await;
    let [parent_invocation] = f.conversations().try_into().expect("one conversation");
    // The nested Pandra's snapshot is the environment the parent gave its harness.
    let nested_cx = ContextBuilder::new(f.temp.path().join("reviewer"))
        .vars(
            parent_invocation
                .env
                .iter()
                .map(|(name, value)| (name.as_str(), value.as_str())),
        )
        .pandra_bin(workspace_bin("pandra"))
        .build()
        .expect("HOME is set");
    let nested = f.run_in(&nested_cx, request()).await;

    assert_eq!(nested.result.outcome, Outcome::Completed);
    let parent_run = f.record(&session_of(&parent)).runs[0].run_id;
    let nested_session = session_of(&nested);
    assert_eq!(
        f.record(&nested_session)
            .ancestry
            .map(|ancestry| ancestry.parent_run),
        Some(parent_run),
        "a nested invocation"
    );
    let [_, nested_invocation] = f.conversations().try_into().expect("two conversations");
    let env = &nested_invocation.env;
    assert_eq!(
        env.get("CLAUDE_CONFIG_DIR").map(PathBuf::from),
        Some(home_dir(&f.data_dir(), &nested_session)),
        "its own home"
    );
    assert_eq!(
        env.get("CLAUDE_SECURESTORAGE_CONFIG_DIR")
            .map(String::as_str),
        Some(""),
        "the host's default login, not the parent's home"
    );
    assert_eq!(
        env.get("ANTHROPIC_MODEL").map(String::as_str),
        Some("host-model"),
        "the host settings are read from the host"
    );
    assert_eq!(
        env.get("PANDRA_HOST_CLAUDE_CONFIG_DIR").map(String::as_str),
        Some(""),
        "passed on to a third level"
    );
}

/// The host settings' variables are imported only to reuse the login: a variable the
/// configuration sets is the configuration's, as the dry run shows it.
#[tokio::test]
async fn configured_variables_win_over_the_host_login() {
    let f = RunFixture::with_scenario(&Scenario::answer(ANSWER)).await;
    let host_dir = f.temp.path().join("home").join(".claude");
    fs::create_dir_all(&host_dir).expect("create the host configuration directory");
    fs::write(
        host_dir.join("settings.json"),
        r#"{"env":{"ANTHROPIC_BASE_URL":"https://host.example","ANTHROPIC_MODEL":"host-model"}}"#,
    )
    .expect("write the host settings");
    f.configure(
        "[defaults]\ntarget = \"w\"\n\n[targets.w]\nharness = \"claude-code\"\nenv.ANTHROPIC_BASE_URL = \"https://gw.example\"\n",
    );

    let outcome = f.run(request()).await;

    assert_eq!(
        outcome.result.outcome,
        Outcome::Completed,
        "{:?}",
        f.errors()
    );
    let [start] = f.conversations().try_into().expect("one conversation");
    assert_eq!(
        start.env.get("ANTHROPIC_BASE_URL").map(String::as_str),
        Some("https://gw.example")
    );
    assert_eq!(
        start.env.get("ANTHROPIC_MODEL").map(String::as_str),
        Some("host-model"),
        "an imported variable the configuration does not set stays"
    );
}

#[tokio::test]
async fn concurrent_runs_share_one_environment() {
    let f = RunFixture::with_scenario(&Scenario::answer(ANSWER)).await;

    let (first, second) = tokio::join!(f.run(request()), f.run(request()));

    assert_eq!(first.result.outcome, Outcome::Completed);
    assert_eq!(second.result.outcome, Outcome::Completed);
    assert_ne!(session_of(&first), session_of(&second));
    let [environment] = entries(&f, "environments/agents")
        .try_into()
        .expect("one environment");
    let generations = entries(
        &f,
        &format!("environments/agents/{environment}/generations"),
    );
    assert_eq!(generations.len(), 1, "{generations:?}");
    assert_eq!(entries(&f, "environments/homes").len(), 2);
    let record = f.record(&session_of(&first));
    assert_eq!(record.environment.as_deref(), Some(environment.as_str()));
    assert_eq!(
        json!(record.generation),
        json!(format!("sha256:{}", generations[0]))
    );
}

/// A run a guild profile applied to passes the profile's name to the runs its agent starts, in
/// place of the one it inherited.
#[tokio::test]
async fn a_labeled_run_passes_its_profile_to_its_harness() {
    let f = RunFixture::builder()
        .scenario(&Scenario::answer(ANSWER))
        .vars(&[("PANDRA_GUILD_PROFILE", "old")])
        .build()
        .await;
    let mut label = crate::common::guild_label();
    label.guild.profile = Some("cross-review".parse().expect("a profile name"));
    let mut labeled = request();
    labeled.options.guild = Some(label);

    let outcome = f.run(labeled).await;

    assert_eq!(outcome.result.outcome, Outcome::Completed);
    let [invocation] = f.conversations().try_into().expect("one conversation");
    assert_eq!(
        invocation
            .env
            .get("PANDRA_GUILD_PROFILE")
            .map(String::as_str),
        Some("cross-review")
    );
}

/// A run no profile applied to removes the variable, so a profile exported in the user's shell
/// reaches no guild command the agent runs.
#[tokio::test]
async fn a_run_without_a_profile_removes_the_variable() {
    let f = RunFixture::builder()
        .scenario(&Scenario::answer(ANSWER))
        .vars(&[("PANDRA_GUILD_PROFILE", "cross-review")])
        .build()
        .await;

    let outcome = f.run(request()).await;

    assert_eq!(outcome.result.outcome, Outcome::Completed);
    let [invocation] = f.conversations().try_into().expect("one conversation");
    assert_eq!(invocation.env.get("PANDRA_GUILD_PROFILE"), None);
}

/// A guild whose only member is the fixture's project, with a profile that sets its model and
/// effort on Claude Code.
const PROFILED_GUILD: &str = r#"[members.reviewer]
path = "."

[profiles.cross-review.members.reviewer]
harness = "claude-code"
model = "profile-model"
effort = "high"
"#;

/// A session a profile's model and effort reached, resumed with `pandra resume`, gets the model
/// of its target and no effort: those applied to the invocation that ran the profile. Nor does
/// the resume pass `PANDRA_GUILD_PROFILE` on, though the shell exports it.
#[tokio::test]
async fn a_plain_resume_of_a_profiled_session_passes_none() {
    let f = RunFixture::with_scenario(&Scenario::answer(ANSWER).with_effort(Some("high"))).await;
    f.configure(
        "[defaults]\ntarget = \"t\"\n\n[targets.t]\nharness = \"claude-code\"\nmodel = \"target-model\"\n",
    );
    fs::write(
        f.temp.path().join("reviewer/pandra-guild.toml"),
        PROFILED_GUILD,
    )
    .expect("write the guild file");
    let member = member_run(
        &f.context(&[]),
        &MemberRunRequest {
            name: "reviewer".to_owned(),
            guild: GuildOptions {
                profile: Some("cross-review".to_owned()),
            },
            target: None,
            harness: None,
            provider: None,
            backend: None,
            vm: pandra_ops::VmOptions::default(),
            interaction: pandra_protocol::InteractionMode::Headless,
        },
    )
    .await
    .expect("the member");
    let mut run = request();
    run.reference = member.reference;
    run.options.guild = Some(member.label);
    run.options.profile = member.profile;
    let created = f.run(run).await;
    // Only the scenario changes: installing again would write through the link to the binary.
    f.play(&Scenario::answer(ANSWER));

    let resumed = f
        .resume_in(
            &f.context(&[("PANDRA_GUILD_PROFILE", "cross-review".to_owned())]),
            ResumeRequest {
                session: SessionChoice::Named(session_of(&created).to_string()),
                prompt: ResumePrompt::Text("again".to_owned()),
                output_schema: None,
                interaction: InteractionMode::Headless,
                options: pandra_ops::RunOptions::default(),
            },
        )
        .await;

    assert_eq!(resumed.result.outcome, Outcome::Completed);
    let [first, second] = f.conversations().try_into().expect("two conversations");
    let has = |invocation: &Invocation, args: &[&str]| {
        invocation
            .argv
            .windows(args.len())
            .any(|window| window == args)
    };
    assert!(has(&first, &["--model=profile-model"]), "{:?}", first.argv);
    assert!(has(&first, &["--effort", "high"]), "{:?}", first.argv);
    assert!(has(&second, &["--model=target-model"]), "{:?}", second.argv);
    assert!(
        !second.argv.iter().any(|arg| arg == "--effort"),
        "{:?}",
        second.argv
    );
    assert_eq!(second.env.get("PANDRA_GUILD_PROFILE"), None);
}

/// A harness installed as a script that `env` starts with an interpreter on `PATH`, as npm installs
/// Claude Code (`#!/usr/bin/env node`), runs: its version is read in the environment the harness
/// gets, which keeps `PATH`, so `env` finds the interpreter.
#[tokio::test]
async fn a_harness_whose_interpreter_is_on_path_runs() {
    let f = RunFixture::builder().without_harness().build().await;
    let real = f.temp.path().join("real");
    fs::create_dir(&real).expect("create the harness directory");
    let harness = HarnessFixture::install(&real, &Scenario::answer(ANSWER));
    let bin = f.bin();
    // The interpreter exists only on the run's `PATH`, so `env` finds it nowhere else.
    std::os::unix::fs::symlink("/bin/sh", bin.join("standin-node")).expect("link the interpreter");
    let program = bin.join("claude");
    fs::write(
        &program,
        format!(
            "#!/usr/bin/env standin-node\nexec '{}' \"$@\"\n",
            real.join("claude").display()
        ),
    )
    .expect("write the harness script");
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).expect("make it executable");

    let outcome = f.run(request()).await;

    assert_eq!(
        outcome.result.outcome,
        Outcome::Completed,
        "{:?}",
        f.errors()
    );
    let conversations = harness
        .invocations()
        .into_iter()
        .filter(|invocation| !invocation.argv.iter().any(|arg| arg == "--version"))
        .count();
    assert_eq!(conversations, 1, "the harness ran the conversation");
}
