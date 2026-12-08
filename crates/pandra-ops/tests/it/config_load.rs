//! How commands read the configuration: one error with every problem of a file that breaks the
//! rules, no file at all with `--no-config`, and a named file that must exist.

use crate::common::config::ConfigFixture;
use crate::config_common::block_on;
use pandra_ops::{Context, ContextOptions, agent_ls, config_show};
use pandra_protocol::{ErrorCode, IssueCode};

/// A project `reviewer`, built into the store under that name, with `config` written when given.
fn stored_agent(config: Option<&str>) -> ConfigFixture {
    let base = ConfigFixture::new("reviewer");
    let cx = base.cx(ContextOptions::default(), &[], None);
    block_on(async {
        base.init_project(&cx, "").await;
        base.build_store(&cx, "reviewer").await;
    });
    if let Some(text) = config {
        base.write_config(text);
    }
    base
}

fn context(base: &ConfigFixture, options: ContextOptions) -> Context {
    base.cx(options, &[], None)
}

/// A file with three problems: an unknown key, a bad value, and an undefined target.
const THREE_PROBLEMS: &str =
    "[defaults]\npermision = \"auto\"\ntarget = \"nope\"\n[nested]\nmax-depth = 5000\n";

#[test]
fn every_problem_names_its_file_and_line() {
    let base = stored_agent(Some(THREE_PROBLEMS));
    let cx = context(&base, ContextOptions::default());

    let error = block_on(config_show(&cx))
        .expect_err("three problems")
        .to_error_object();

    let messages: Vec<&str> = error
        .issues
        .iter()
        .map(|issue| issue.message.as_str())
        .collect();
    assert_eq!(
        messages,
        [
            "config.toml:2: unknown key \"permision\" in [defaults]",
            "config.toml:3: \"defaults.target\" names target \"nope\", which is not defined",
            "config.toml:5: \"nested.max-depth\" must be 0 to 1000",
        ]
    );
}

#[test]
fn invalid_configuration_is_one_error_with_every_problem() {
    let base = stored_agent(Some(THREE_PROBLEMS));
    let cx = context(&base, ContextOptions::default());

    let agents = block_on(agent_ls(&cx, pandra_ops::ListScope::Held))
        .expect("list")
        .agents;
    let [agent] = agents.as_slice() else {
        panic!("one agent: {agents:?}");
    };
    assert!(!agent.ready);
    // No harness is installed here, so `harness_not_found` stands beside it.
    let configuration: Vec<_> = agent
        .blockers
        .iter()
        .filter(|issue| issue.code == IssueCode::ConfigurationInvalid)
        .collect();
    let [blocker] = configuration.as_slice() else {
        panic!("one configuration blocker: {:?}", agent.blockers);
    };
    let problems: Vec<(&str, u64)> = blocker.details.as_ref().expect("details")["problems"]
        .as_array()
        .expect("a list")
        .iter()
        .map(|problem| {
            (
                problem["key"].as_str().expect("a key"),
                problem["line"].as_u64().expect("a line"),
            )
        })
        .collect();
    assert_eq!(
        problems,
        [
            ("defaults.permision", 2),
            ("defaults.target", 3),
            ("nested.max-depth", 5)
        ]
    );
}

#[test]
fn no_config_reads_nothing_and_refuses_writes() {
    let base = stored_agent(Some(THREE_PROBLEMS));
    let options = ContextOptions {
        no_config: true,
        ..ContextOptions::default()
    };
    let cx = context(&base, options);

    let agents = block_on(agent_ls(&cx, pandra_ops::ListScope::Held))
        .expect("list")
        .agents;
    let [agent] = agents.as_slice() else {
        panic!("one agent: {agents:?}");
    };
    assert!(
        agent
            .blockers
            .iter()
            .all(|issue| issue.code != IssueCode::ConfigurationInvalid),
        "{:?}",
        agent.blockers
    );
    let error = cx.require_config_file().expect_err("no file to write");
    assert_eq!(error.code(), ErrorCode::UsageError);
    assert_eq!(
        error.to_string(),
        "--no-config cannot be combined with a command that writes the configuration"
    );
    // The variable is named when it chose no file.
    let cx = base.cx(
        ContextOptions::default(),
        &[("PANDRA_NO_CONFIG", "1")],
        None,
    );
    let error = cx.require_config_file().expect_err("no file to write");
    assert_eq!(
        error.to_string(),
        "PANDRA_NO_CONFIG cannot be combined with a command that writes the configuration"
    );
}

#[test]
fn named_missing_file_fails_reads_only() {
    let base = stored_agent(None);
    let options = ContextOptions {
        config_file: Some(base.path().join("none.toml")),
        ..ContextOptions::default()
    };
    let cx = context(&base, options);
    let error = block_on(agent_ls(&cx, pandra_ops::ListScope::Held))
        .expect_err("the named file is missing");
    assert_eq!(error.code(), ErrorCode::ConfigurationNotFound);
}
