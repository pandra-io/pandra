//! `pandra config show --agent REF` through the public operation: each server's grant state, the
//! declared variables, and the commands that fill each gap.

use crate::setup_common;

use std::fs;

use pandra_ops::{
    Confirmations, Interaction, McpSetRequest, Scope, SetRequest, SetValue, agent_targets,
    config_mcp_set, config_set, config_show_agent,
};
use pandra_protocol::{
    Backend, ChangeDocument, ChangeValue, ConfigShowAgentDocument, GrantStateDocument,
    InstructionsMode, IssueCode, PlannedVar, SecretName, TargetSelection, ValueOriginKind,
};
use setup_common::Fixture;

/// The variables the agent declares besides its server `slack` (a secret `token` and a plain
/// `tenant-id`): `API_KEY` required and secret, `REGION` required, and `SLACK_CHANNEL` optional.
const VARIABLES: &str = r#"
[env.API_KEY]
required = true
secret = true

[env.REGION]
required = true

[env.SLACK_CHANNEL]
description = "channel to post to"
"#;

const SECRETS: &str =
    "[secrets.slack-token]\nenv = \"SLACK_TOKEN\"\n\n[secrets.api-key]\ncommand = \"printf k\"\n";

async fn show(fixture: &Fixture) -> ConfigShowAgentDocument {
    config_show_agent(
        &fixture.cx(Interaction::NonInteractive, Confirmations::Ask, None),
        "notifier".to_owned(),
    )
    .await
    .expect("show")
}

fn gap_commands(document: &ConfigShowAgentDocument) -> Vec<&str> {
    document
        .gaps
        .iter()
        .map(|gap| gap.command.as_deref().unwrap_or_default())
        .collect()
}

#[tokio::test]
async fn show_agent_reports_states_and_gaps() {
    let fixture = Fixture::new(VARIABLES).await;

    // Nothing assigned: the server gets only what its package gives, and both gaps are named.
    fixture.configure(SECRETS);
    let unassigned = show(&fixture).await;
    assert_eq!(unassigned.agent, "notifier");
    assert_eq!(unassigned.servers.len(), 1);
    assert_eq!(unassigned.servers[0].state, GrantStateDocument::NotAssigned);
    assert_eq!(unassigned.servers[0].server.configuration, None);
    assert_eq!(
        gap_commands(&unassigned),
        [
            "pandra config mcp set notifier-slack --agent notifier --server slack --value tenant-id=VALUE --secret token=NAME",
            "pandra config set --agent notifier --secret NAME env.API_KEY",
            "pandra config set --agent notifier env.REGION VALUE",
        ]
    );
    // The step that allows the server is the user's; a variable's is not.
    assert_eq!(
        unassigned
            .gaps
            .iter()
            .map(|gap| gap.needs_user)
            .collect::<Vec<_>>(),
        [true, false, false]
    );
    assert!(
        unassigned.package.starts_with("sha256:"),
        "{}",
        unassigned.package
    );
    let region = &unassigned.variables[1];
    assert_eq!(
        (region.name.as_str(), region.required, region.set),
        ("REGION", true, false)
    );
    assert!(!unassigned.complete);

    // Assigned by hand, without a record: not allowed yet, which its first run records, so no gap.
    fixture.configure(&format!(
        "{SECRETS}\n[mcp.slack-work]\ninputs.token = {{ secret = \"slack-token\" }}\ninputs.tenant-id = \"T0123\"\n\n[agents.notifier]\nmcp.slack = \"slack-work\"\nenv.REGION = \"eu\"\nenv.API_KEY = {{ secret = \"api-key\" }}\n"
    ));
    let not_allowed = show(&fixture).await;
    assert_eq!(not_allowed.servers[0].state, GrantStateDocument::NotAllowed);
    assert_eq!(
        not_allowed.servers[0].server.configuration.as_deref(),
        Some("slack-work")
    );
    assert_eq!(gap_commands(&not_allowed), Vec::<&str>::new());
    let region = &not_allowed.variables[1];
    assert!(region.set);
    let codes: Vec<IssueCode> = not_allowed
        .problems
        .iter()
        .map(|issue| issue.code)
        .collect();
    assert_eq!(codes, []);
    assert!(not_allowed.complete);

    // Allowed: complete.
    config_mcp_set(
        &fixture.cx(Interaction::NonInteractive, Confirmations::AssumeYes, None),
        McpSetRequest {
            name: "slack-work".to_owned(),
            agent: "notifier".to_owned(),
            server: "slack".to_owned(),
            secrets: vec![(
                "token".to_owned(),
                SecretName::try_new("slack-token").expect("a name"),
            )],
            formats: Vec::new(),
            values: vec![("tenant-id".to_owned(), "T0123".to_owned())],
            change: None,
        },
    )
    .await
    .expect("set");
    let allowed = show(&fixture).await;
    assert_eq!(allowed.servers[0].state, GrantStateDocument::Allowed);
    assert_eq!(gap_commands(&allowed), Vec::<&str>::new());
    assert!(allowed.complete);

    // A literal changed by hand since it was allowed: what changed, and the command that allows it.
    let edited = fs::read_to_string(fixture.file())
        .expect("read the configuration")
        .replace(
            "inputs.tenant-id = \"T0123\"",
            "inputs.tenant-id = \"T9999\"",
        );
    fixture.configure(&edited);
    let changed = show(&fixture).await;
    assert_eq!(changed.servers[0].state, GrantStateDocument::Changed);
    assert_eq!(
        changed.servers[0].changes,
        [ChangeDocument {
            field: "inputs.tenant-id".to_owned(),
            allowed: Some(ChangeValue::Text("\"T0123\"".to_owned())),
            current: Some(ChangeValue::Text("\"T9999\"".to_owned())),
        }]
    );
    assert_eq!(
        gap_commands(&changed),
        ["pandra config mcp use slack-work --agent notifier --server slack"]
    );
    assert!(!changed.complete);
}

#[tokio::test]
async fn config_show_agent_reports_the_instructions_mode() {
    let fixture = Fixture::new("").await;
    fixture.configure("");

    let appended = show(&fixture)
        .await
        .instructions
        .expect("the package has instructions");
    assert_eq!(appended.value, InstructionsMode::Append);
    assert_eq!(appended.origin.kind, ValueOriginKind::Default);

    let cx = fixture.cx(Interaction::NonInteractive, Confirmations::Ask, None);
    config_set(
        &cx,
        SetRequest {
            scope: Scope::Agent("notifier".to_owned()),
            key: "instructions-mode".to_owned(),
            value: SetValue::Text("replace".to_owned()),
        },
    )
    .await
    .expect("the key is set");
    let replaced = show(&fixture)
        .await
        .instructions
        .expect("the package has instructions");
    assert_eq!(replaced.value, InstructionsMode::Replace);
    assert_eq!(replaced.origin.kind, ValueOriginKind::Agent);
    assert_eq!(
        replaced.origin.file.as_deref(),
        Some(fixture.file().to_str().expect("UTF-8"))
    );
    let line = usize::try_from(replaced.origin.line.expect("a line")).expect("a line");
    assert_eq!(
        fixture.text().lines().nth(line - 1),
        Some("instructions-mode = \"replace\"")
    );

    // A project without instructions shows no mode.
    let definition = fixture.project().join("pandra.toml");
    let text = fs::read_to_string(&definition).expect("read pandra.toml");
    fs::write(
        &definition,
        text.replace("[[instructions]]\npath = \"instructions.md\"\n", ""),
    )
    .expect("write pandra.toml");
    let project = config_show_agent(&cx, ".".to_owned()).await.expect("show");
    assert_eq!(project.instructions, None);

    // `replace` for an agent without instructions is the problem every run of it reports.
    config_set(
        &cx,
        SetRequest {
            scope: Scope::Agent(".".to_owned()),
            key: "instructions-mode".to_owned(),
            value: SetValue::Text("replace".to_owned()),
        },
    )
    .await
    .expect("the key is set");
    let blocked = config_show_agent(&cx, ".".to_owned()).await.expect("show");
    assert_eq!(blocked.instructions, None);
    assert!(!blocked.complete);
    let codes: Vec<IssueCode> = blocked.problems.iter().map(|issue| issue.code).collect();
    assert_eq!(codes, [IssueCode::InstructionsMissing]);
    let step = gap_commands(&blocked).pop().expect("a step");
    assert!(
        step.starts_with("pandra config unset --agent ") && step.ends_with(" instructions-mode"),
        "{step}"
    );
}

#[tokio::test]
async fn config_show_agent_counts_the_pandra_level_instructions() {
    let fixture = Fixture::new("").await;
    let definition = fixture.project().join("pandra.toml");
    let text = fs::read_to_string(&definition).expect("read pandra.toml");
    fs::write(
        &definition,
        text.replace("[[instructions]]\npath = \"instructions.md\"\n", ""),
    )
    .expect("write pandra.toml");
    let project = fs::canonicalize(fixture.project()).expect("canonical");
    // Everything else is set, so `complete` turns on the instructions alone.
    fixture.configure(&format!(
        "{SECRETS}\n[mcp.slack-work]\ninputs.token = {{ secret = \"slack-token\" }}\ninputs.tenant-id = \"T0123\"\n\n[agents.\"{}\"]\nmcp.slack = \"slack-work\"\nenv.REGION = \"eu\"\nenv.API_KEY = {{ secret = \"api-key\" }}\ninstructions-mode = \"replace\"\ninstruction-sources = [\"pandra\"]\n",
        project.display()
    ));
    let cx = fixture.cx(Interaction::NonInteractive, Confirmations::Ask, None);
    let agents_md = fixture.file().with_file_name("AGENTS.md");
    let codes = async || -> (Vec<IssueCode>, bool) {
        let document = config_show_agent(&cx, ".".to_owned()).await.expect("show");
        let codes = document.problems.iter().map(|issue| issue.code).collect();
        (codes, document.complete)
    };

    assert_eq!(codes().await, (vec![IssueCode::InstructionsMissing], false));
    fs::write(&agents_md, "Be brief.\n").expect("write AGENTS.md");
    assert_eq!(codes().await, (Vec::new(), true));

    fs::write(&agents_md, b"Be brief.\n\xc3\x28\n").expect("write AGENTS.md");
    assert_eq!(
        codes().await,
        (vec![IssueCode::ConfigurationInvalid], false)
    );

    // The report knows no workspace and reads no harness's home, so a source it cannot read
    // leaves the check to the launch.
    fs::remove_file(&agents_md).expect("remove AGENTS.md");
    let text = fs::read_to_string(fixture.file()).expect("read the configuration");
    for source in ["home", "repo"] {
        fixture.configure(&text.replace(
            "instruction-sources = [\"pandra\"]",
            &format!("instruction-sources = [\"{source}\"]"),
        ));
        assert_eq!(codes().await, (Vec::new(), true), "{source}");
    }
}

#[tokio::test]
async fn show_agent_steps_name_the_agent_as_given() {
    let fixture = Fixture::new(VARIABLES).await;
    fixture.configure(SECRETS);
    let cx = fixture.cx(Interaction::NonInteractive, Confirmations::Ask, None);
    let digest = show(&fixture).await.package;

    // A stored package by the reference given, pinned as it was.
    let pinned = format!("notifier@{digest}");
    let document = config_show_agent(&cx, pinned.clone()).await.expect("show");
    assert_eq!(
        gap_commands(&document)[1],
        format!("pandra config set --agent {pinned} --secret NAME env.API_KEY")
    );

    // A project by its path, which works from any directory.
    let project = fixture.project().display().to_string();
    let document = config_show_agent(&cx, ".".to_owned()).await.expect("show");
    assert_eq!(
        gap_commands(&document)[1],
        format!("pandra config set --agent {project} --secret NAME env.API_KEY")
    );
}

#[tokio::test]
async fn show_agent_shows_what_each_variable_is_set_to() {
    let fixture = Fixture::new(VARIABLES).await;
    fixture.configure(&format!(
        "{SECRETS}\n[agents.notifier]\nenv.REGION = \"eu\"\nenv.API_KEY = {{ secret = \"api-key\" }}\n"
    ));

    let document = show(&fixture).await;

    // Each configured variable with what is set for it: the value, or the secret it names.
    let configured: Vec<(&str, String, ValueOriginKind)> = document
        .variables
        .iter()
        .filter_map(|variable| match variable.configured.as_ref()? {
            PlannedVar::Literal {
                name,
                value,
                origin,
            } => Some((name.as_str(), value.clone(), origin.kind)),
            PlannedVar::Secret {
                name,
                secret,
                origin,
            } => Some((
                name.as_str(),
                format!("secret {}", secret.name),
                origin.kind,
            )),
            PlannedVar::Inherited { .. } => None,
        })
        .collect();
    assert_eq!(
        configured,
        [
            (
                "API_KEY",
                "secret api-key".to_owned(),
                ValueOriginKind::Agent
            ),
            ("REGION", "eu".to_owned(), ValueOriginKind::Agent),
        ]
    );
}

/// A remote that an MCP configuration puts in the server's place is marked so for the human
/// layout, which its identity alone cannot say; the package's own server is not.
#[tokio::test]
async fn show_agent_marks_a_replaced_remote() {
    let fixture = Fixture::new("").await;
    fixture.configure(&format!(
        "{SECRETS}\n[mcp.slack-work]\ninputs.token = {{ secret = \"slack-token\" }}\ninputs.tenant-id = \"T0123\"\n\n[agents.notifier]\nmcp.slack = \"slack-work\"\n"
    ));
    let packaged = show(&fixture).await;
    fixture.configure(&format!(
        "{SECRETS}\n[mcp.slack-corp]\nurl = \"https://slack.corp.example/mcp\"\nheaders.Authorization = \"Bearer {{token}}\"\ninputs.token = {{ secret = \"slack-token\" }}\n\n[agents.notifier]\nmcp.slack = \"slack-corp\"\n"
    ));

    let replaced = show(&fixture).await;

    assert!(
        !packaged.servers[0].server.replaced,
        "{:?}",
        packaged.problems
    );
    assert_eq!(replaced.problems, [], "the replacement plans");
    assert!(replaced.servers[0].server.replaced, "{replaced:?}");
    assert_eq!(
        replaced.servers[0].server.destination.url.as_deref(),
        Some("https://slack.corp.example/mcp")
    );
}

#[tokio::test]
async fn show_agent_names_the_selected_target() {
    let fixture = Fixture::new("").await;
    let work = "[targets.work]\nharness = \"claude-code\"\nenv.ANTHROPIC_API_KEY = { secret = \"anthropic-work\" }\n\n\
                [targets.claude]\nharness = \"claude-code\"\n\n[secrets.anthropic-work]\nenv = \"W\"\n";
    // Each row: the configuration, then the target's name, `selected_by`, and the listed
    // target's `default`, `used_by`, and credential's secret, or `None` for a `null` target.
    let rows = [
        (
            "own",
            format!(
                "[defaults]\ntarget = \"claude\"\n\n{work}\n[agents.notifier]\ntarget = \"work\"\n"
            ),
            Some(serde_json::json!([
                "work",
                "agent",
                false,
                ["notifier"],
                "anthropic-work"
            ])),
        ),
        (
            "default",
            format!("[defaults]\ntarget = \"claude\"\n\n{work}"),
            Some(serde_json::json!([
                "claude",
                "default",
                true,
                ["default"],
                null
            ])),
        ),
        ("none", work.to_owned(), None),
    ];
    for (row, config, expected) in rows {
        fixture.configure(&config);
        let document = serde_json::to_value(show(&fixture).await).expect("json");
        let target = document.get("target").expect("a target field");
        let found = (!target.is_null()).then(|| {
            serde_json::json!([
                target["name"],
                target["selected_by"],
                target["target"]["default"],
                target["target"]["used_by"],
                target["target"]["credential"]
                    .get("secret")
                    .unwrap_or(&serde_json::Value::Null),
            ])
        });
        assert_eq!(found, expected, "{row}: {target}");
    }
}

#[tokio::test]
async fn agent_targets_reads_the_file_once_for_every_agent() {
    let fixture = Fixture::new("").await;
    let cx = fixture.cx(Interaction::NonInteractive, Confirmations::Ask, None);
    let identities = ["x".to_owned(), "y".to_owned()];
    let targets = "[targets.work]\nharness = \"claude-code\"\n\n[targets.claude]\nharness = \"claude-code\"\n\n[agents.\"x\"]\ntarget = \"work\"\n";

    fixture.configure(&format!("[defaults]\ntarget = \"claude\"\n\n{targets}"));
    let with_default = agent_targets(&cx, &identities).expect("read");
    fixture.configure(targets);
    let without = agent_targets(&cx, &identities).expect("read");

    assert_eq!(
        with_default,
        [
            Some(("work".to_owned(), TargetSelection::Agent)),
            Some(("claude".to_owned(), TargetSelection::Default)),
        ]
    );
    assert_eq!(
        without,
        [Some(("work".to_owned(), TargetSelection::Agent)), None]
    );
}

/// The backend and the `vm` values come with the key that sets each: the agent's table over
/// `[vm]` key by key, `[vm]`'s own kernel and guest, the ports of both with where each is set, and
/// the default backend when nothing sets one.
#[tokio::test]
async fn show_agent_shows_the_backend_and_the_vm_values() {
    let fixture = Fixture::new(VARIABLES).await;
    fixture.configure(SECRETS);
    let unset = show(&fixture).await;
    assert_eq!(
        (unset.backend.value, unset.backend.origin.kind),
        (Backend::Host, ValueOriginKind::Default)
    );
    assert_eq!(unset.vm.image, None);

    fixture.configure(&format!(
        "{SECRETS}\n[vm]\ncpus = 2\nmemory = \"8GiB\"\nkernel = \"/k/vmlinux\"\nguest = \"/g/pandra\"\nimage = \"ghcr.io/acme/base:1\"\nports = [\"8080\"]\n\n\
         [vm.tokens.github]\nsecret = \"slack-token\"\nhosts = [\"github.com\"]\n\n\
         [agents.notifier]\nbackend = \"vm\"\n\n[agents.notifier.vm]\n\
         image = \"ghcr.io/acme/dev:3\"\nports = [\"3000:80\"]\n"
    ));
    let document = show(&fixture).await;

    assert_eq!(
        (document.backend.value, document.backend.origin.kind),
        (Backend::Vm, ValueOriginKind::Agent)
    );
    let image = document.vm.image.expect("an image");
    assert_eq!(
        (image.value.as_str(), image.origin.kind),
        ("ghcr.io/acme/dev:3", ValueOriginKind::Agent)
    );
    let cpus = document.vm.cpus.expect("cpus");
    assert_eq!((cpus.value, cpus.origin.kind), (2, ValueOriginKind::File));
    let memory = document.vm.memory.expect("memory");
    assert_eq!(
        (memory.value.to_string(), memory.origin.kind),
        ("8GiB".to_owned(), ValueOriginKind::File)
    );
    let paths: Vec<(String, ValueOriginKind)> = [&document.vm.kernel, &document.vm.guest]
        .into_iter()
        .map(|path| {
            let path = path.as_ref().expect("a path");
            (path.value.clone(), path.origin.kind)
        })
        .collect();
    assert_eq!(
        paths,
        [
            ("/k/vmlinux".to_owned(), ValueOriginKind::File),
            ("/g/pandra".to_owned(), ValueOriginKind::File)
        ]
    );
    let ports: Vec<(&str, ValueOriginKind)> = document
        .vm
        .ports
        .iter()
        .map(|port| (port.value.as_str(), port.origin.kind))
        .collect();
    assert_eq!(
        ports,
        [
            ("8080:8080", ValueOriginKind::File),
            ("3000:80", ValueOriginKind::Agent)
        ]
    );
    let tokens: Vec<(&str, &[String])> = document
        .vm
        .tokens
        .iter()
        .map(|token| (token.name.as_str(), token.hosts.as_slice()))
        .collect();
    assert_eq!(tokens, [("github", &["github.com".to_owned()][..])]);
}

/// A stored package's bundled server, allowed by a record without the code's digest, as a run of
/// a project directory writes it, is shown changed, since a run of the package compares the code.
#[tokio::test]
async fn a_stored_bundle_compares_its_code() {
    let fixture = Fixture::new("").await;
    fixture
        .rebuild(&format!(
            "{}env.NOTES_TOKEN = \"{{token}}\"\n\n[mcp-servers.notes.inputs.token]\nsecret = true\nrequired = true\n",
            crate::common::bundle::notes(&fixture.project(), "binary")
        ))
        .await;
    fixture.configure("[secrets.notes-token]\nenv = \"NOTES_TOKEN\"\n\n[mcp.notes-work]\ninputs.token = { secret = \"notes-token\" }\n\n[agents.notifier]\nmcp.notes = \"notes-work\"\n\n[allowed-servers.notifier.notes]\ninputs = { token = { secret = \"notes-token\" } }\nmethod = \"bundle\"\nargs = [\"--root\", \"${SERVER_ROOT}\"]\n");

    let shown = show(&fixture).await;

    let notes = shown
        .servers
        .iter()
        .find(|server| server.server.name == "notes")
        .expect("the bundled server");
    assert_eq!(notes.state, GrantStateDocument::Changed, "{notes:?}");
}
