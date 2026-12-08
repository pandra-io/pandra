use std::path::Path;

use pandra_config::parse_text;
use pandra_fs::EnvVars;
use pandra_mcp::NativeInput;
use pandra_protocol::{HarnessKind, Identity, IssueCode};
use pandra_test_support::TempDir;

use super::{codes, manifest, plan_on, search, settings, with_npx};
use crate::Interaction;
use crate::agent::AgentFacts;
use crate::harness::adapter_for;
use crate::run::mcp::plan_servers;

fn required_value() -> NativeInput {
    NativeInput {
        required: true,
        ..NativeInput::default()
    }
}

fn required_secret() -> NativeInput {
    NativeInput {
        required: true,
        secret: true,
        ..NativeInput::default()
    }
}

#[test]
fn reuses_assigned_configuration_and_attaches_steps_once_per_server() {
    let temp = TempDir::new();
    let env = with_npx(&temp);
    let (_, server) = search(
        &[
            ("Authorization", "Bearer {-token}"),
            ("X-Tenant", "{tenant}"),
            ("X-Region", "{region}"),
        ],
        &[
            ("-token", required_secret()),
            ("tenant", required_value()),
            ("region", required_value()),
        ],
    );
    let manifest_multi = manifest([("search".parse().expect("valid"), server)]);
    let config = parse_text(
        Path::new("config.toml"),
        "[mcp.custom-search]\ninputs.region = \"eu\"\n\n[agents.\"/work/demo\"]\nmcp.search = \"custom-search\"\n",
        Path::new("/home/u"),
    )
    .expect("valid configuration");

    let plan = plan_on(
        &manifest_multi,
        Some(&config),
        &env,
        Interaction::NonInteractive,
    );
    assert_eq!(
        codes(&plan),
        [IssueCode::InputMissing, IssueCode::InputMissing]
    );
    let first_cmds: Vec<String> = plan.problems[0]
        .1
        .iter()
        .map(|step| step.command.args().join(" "))
        .collect();
    assert_eq!(
        first_cmds,
        [
            "pandra config secret set NAME --env VAR",
            "pandra config mcp set custom-search --agent demo@sha256:1 --server search --secret=-token=NAME --value tenant=VALUE",
        ]
    );
    assert!(
        plan.problems[1].1.is_empty(),
        "combined remediation is attached once per server"
    );

    // On a terminal, both missing inputs retain the interactive `config setup` step.
    let terminal_plan = plan_on(&manifest_multi, Some(&config), &env, Interaction::Terminal);
    assert_eq!(
        codes(&terminal_plan),
        [IssueCode::InputMissing, IssueCode::InputMissing]
    );
    for (index, (_, steps)) in terminal_plan.problems.iter().enumerate() {
        let cmds: Vec<String> = steps.iter().map(|s| s.command.args().join(" ")).collect();
        assert_eq!(
            cmds,
            ["pandra config setup demo@sha256:1"],
            "terminal issue {index} keeps interactive setup step"
        );
    }
}

#[test]
fn colliding_servers_resumed_digest_and_no_config_steps() {
    let temp = TempDir::new();
    let env = with_npx(&temp);
    let dirs = pandra_fs::Dirs::from_env(&EnvVars::from_vars([("HOME".into(), "/home/u".into())]))
        .expect("HOME is set");
    let adapter = adapter_for(HarnessKind::ClaudeCode).expect("the Claude Code adapter");
    let identity = Identity::LocalPath("/work/demo".to_owned());

    let (_, s1) = search(&[("X-A", "{a}")], &[("a", required_value())]);
    let (_, s2) = search(&[("X-B", "{b}")], &[("b", required_value())]);
    let manifest_two = manifest([
        ("a-b".parse().expect("valid"), s1),
        ("a_b".parse().expect("valid"), s2),
    ]);

    // Two servers normalizing to the same base propose distinct MCP configuration names.
    let plan_two = plan_on(&manifest_two, None, &env, Interaction::NonInteractive);
    let two_cmds: Vec<String> = plan_two
        .problems
        .iter()
        .flat_map(|(_, steps)| steps.iter().map(|s| s.command.args().join(" ")))
        .collect();
    assert_eq!(
        two_cmds,
        [
            "pandra config mcp set demo-a-b --agent demo@sha256:1 --server a-b --value a=VALUE",
            "pandra config mcp set demo-a-b-2 --agent demo@sha256:1 --server a_b --value b=VALUE",
        ]
    );

    // A resumed local session's bare digest uses `config_reference` for `--agent`.
    let run_settings = settings();
    let resumed_plan = plan_servers(
        &manifest_two,
        &run_settings,
        None,
        &env,
        &dirs,
        adapter,
        &AgentFacts {
            name: "./demo",
            identity: &identity,
            config_reference: "/work/demo",
            reference: "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
            approval: None,
            manifest: Some(&manifest_two),
            interaction: Interaction::NonInteractive,
            config_disabled: false,
            pandra: vec!["pandra".to_owned()],
            member: crate::agent::MemberLayers::default(),
            code: crate::agent::CodeCompared::No,
        },
    );
    let resumed_cmd = resumed_plan.problems[0].1[0].command.args().join(" ");
    assert_eq!(
        resumed_cmd,
        "pandra config mcp set demo-a-b --agent /work/demo --server a-b --value a=VALUE"
    );

    // With configuration disabled (--no-config / PANDRA_NO_CONFIG), write steps are omitted
    // and the issue message explains how to proceed.
    let no_config_plan = plan_servers(
        &manifest_two,
        &run_settings,
        None,
        &env,
        &dirs,
        adapter,
        &AgentFacts {
            name: "./demo",
            identity: &identity,
            config_reference: "/work/demo",
            reference: ".",
            approval: None,
            manifest: Some(&manifest_two),
            interaction: Interaction::NonInteractive,
            config_disabled: true,
            pandra: vec!["pandra".to_owned()],
            member: crate::agent::MemberLayers::default(),
            code: crate::agent::CodeCompared::No,
        },
    );
    assert!(
        no_config_plan.problems[0].1.is_empty(),
        "no write steps when configuration is disabled"
    );
    assert!(
        no_config_plan.problems[0].0.message.contains("--no-config"),
        "{}",
        no_config_plan.problems[0].0.message
    );
}
