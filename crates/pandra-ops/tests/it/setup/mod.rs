//! `pandra config setup AGENT` on a terminal through the public operation: a saved configuration
//! or new values for each server, the variables, the target, and what is written at the end.

use crate::scripted_prompter;
use crate::setup_common;

use std::fs;
use std::sync::Arc;

use pandra_ops::{
    Answer, ChangeGroup, Confirmations, Framing, Interaction, ItemFraming, ItemKind, Question,
    config_setup,
};
use pandra_protocol::{ErrorCode, IssueCode};
use pandra_secrets::SecretValue;
use pandra_test_support::{FakeTool, ToolAnswer, ToolScenario};
use scripted_prompter::ScriptedPrompter;
use setup_common::Fixture;

pub(super) const SAVED: &str = "[secrets.slack-token]\nenv = \"SLACK_TOKEN\"\n\n[mcp.slack-work]\ninputs.token = { secret = \"slack-token\" }\ninputs.tenant-id = \"T0123\"\n";

const VARIABLE: &str = "\n[env.SLACK_CHANNEL]\ndescription = \"channel to post to\"\n\n[env.API_KEY]\nrequired = true\nsecret = true\n";

/// Each group of a preview as its heading, `KIND NAME MARK`, and the names of its fields.
fn headed(groups: &[ChangeGroup]) -> Vec<(String, Vec<&str>)> {
    groups
        .iter()
        .map(|group| {
            let heading = [group.kind, &group.name, group.mark.as_deref().unwrap_or("")]
                .into_iter()
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
                .join(" ");
            let fields = group
                .fields
                .iter()
                .map(|field| field.field.as_str())
                .collect();
            (heading, fields)
        })
        .collect()
}

fn select(index: usize) -> Answer {
    Answer::Selected(vec![index])
}

fn text(value: &str) -> Answer {
    Answer::Text(value.to_owned())
}

#[tokio::test]
async fn setup_uses_a_saved_configuration_and_sets_variables() {
    let fixture = Fixture::new(VARIABLE).await;
    fixture.configure(SAVED);
    let prompter = Arc::new(ScriptedPrompter::new(
        vec![select(0), Answer::Yes, text("alerts"), select(0)],
        Vec::new(),
    ));

    let document = config_setup(
        &fixture.terminal(&prompter, &[("SLACK_TOKEN", "tok")]),
        "notifier".to_owned(),
    )
    .await
    .expect("set up");

    // The first question shows the server, its URL, and the inputs it needs.
    let first = match &prompter.asked()[0] {
        Question::Select { message, .. } => message.clone(),
        other => panic!("a choice first: {other:?}"),
    };
    let lines: Vec<&str> = first.lines().collect();
    assert_eq!(lines[0], "MCP server \"slack\" of notifier", "{first}");
    assert_eq!(
        lines[1], "  Server:    com.slack/slack-mcp 1.0.0",
        "{first}"
    );
    assert!(
        lines[2].starts_with("  Registry:  MCP Registry, "),
        "{first}"
    );
    assert_eq!(
        lines[3..],
        [
            "  URL:       https://mcp.slack.com/mcp",
            "  Input:     tenant-id: Slack workspace ID",
            "  Input:     token (secret): Slack bot token",
            "Which values does it use?",
        ],
        "{first}"
    );

    // The variable's question names the variable and what it is apart from the question.
    assert_eq!(
        prompter.framings()[2],
        Some(Framing {
            part: None,
            item: Some(ItemFraming {
                kind: ItemKind::Variable,
                name: "SLACK_CHANNEL".to_owned(),
                hint: Some("channel to post to · optional".to_owned()),
                key: "SLACK_CHANNEL".to_owned(),
            }),
            question: "Value".to_owned(),
            refused: None,
            allowance: None,
            placeholder: Some("keep it".to_owned()),
        })
    );

    assert_eq!(document.servers_allowed, ["slack"]);
    // A secret variable is never asked; the user is told it is still unset.
    let warned: Vec<IssueCode> = document.warnings.iter().map(|issue| issue.code).collect();
    assert_eq!(warned, [IssueCode::EnvMissing]);
    let text = fixture.text();
    assert!(
        text.starts_with(SAVED),
        "the saved parts are unchanged: {text}"
    );
    assert!(
        text.contains(
            "[agents.\"notifier\"]\nmcp.slack = \"slack-work\"\nenv.SLACK_CHANNEL = \"alerts\"\n"
        ),
        "{text}"
    );
    assert!(
        text.contains("[allowed-servers.\"notifier\".slack]"),
        "{text}"
    );
}

#[tokio::test]
async fn a_variables_framing_holds_no_value() {
    let fixture = Fixture::new(VARIABLE).await;
    fixture.configure(&format!(
        "{SAVED}\n[agents.\"notifier\"]\nenv.SLACK_CHANNEL = \"old-channel\"\n"
    ));
    let prompter = Arc::new(ScriptedPrompter::new(
        vec![select(0), Answer::Yes, text(""), select(0)],
        Vec::new(),
    ));

    config_setup(
        &fixture.terminal(&prompter, &[("SLACK_TOKEN", "tok")]),
        "notifier".to_owned(),
    )
    .await
    .expect("set up");

    let Question::Text { message, .. } = &prompter.asked()[2] else {
        panic!("the variable's value: {:?}", prompter.asked());
    };
    assert!(
        message.ends_with("\nValue (now \"old-channel\"; empty keeps it)"),
        "the command line still shows the value: {message}"
    );
    let framing = prompter.framings()[2].clone().expect("a framing");
    assert_eq!(framing.question, "Value");
    assert!(
        !format!("{framing:?}").contains("old-channel"),
        "{framing:?}"
    );
}

// `--yes` never allows a server to receive values: the guided setup still shows what the server
// would receive and asks, and a no writes nothing.
#[tokio::test]
async fn yes_still_asks_before_allowing_a_server() {
    let fixture = Fixture::new(VARIABLE).await;
    fixture.configure(SAVED);
    let prompter = Arc::new(ScriptedPrompter::new(
        vec![select(0), Answer::No],
        Vec::new(),
    ));

    let error = config_setup(
        &fixture.cx_with(
            Interaction::Terminal,
            Confirmations::AssumeYes,
            Some(Arc::<ScriptedPrompter>::clone(&prompter)),
            &[("SLACK_TOKEN", "tok")],
        ),
        "notifier".to_owned(),
    )
    .await
    .expect_err("a no allows nothing");

    assert_eq!(error.code(), ErrorCode::Interrupted, "{error:?}");
    match &prompter.asked()[1] {
        Question::Confirm { message, .. } => assert!(
            message.contains("would receive:\n  Server:    com.slack/slack-mcp 1.0.0\n  Registry:  MCP Registry, ")
                && message.contains(
                    "\n  URL:       https://mcp.slack.com/mcp\n  Inputs:    tenant-id  <- \"T0123\"\n             token      <- secret slack-token"
                )
                && message.ends_with("Allow it?"),
            "{message}"
        ),
        other => panic!("the allowance is asked: {other:?}"),
    }
    assert_eq!(fixture.text(), SAVED, "nothing is written");
}

// The question before `Allow it?` shows the URL the answers make, which is the one the record
// allows, not the package's template.
#[tokio::test]
async fn setup_saves_new_values_for_a_local_project() {
    let fixture = Fixture::new("").await;
    fixture.configure("");
    let marker = fixture.temp().path().join("read-count");
    let command = format!("echo read >> '{}'; printf x", marker.display());
    // New values: tenant-id typed; token from a command (no keychain here, so no typed value),
    // sent as it is; then allowed.
    let prompter = Arc::new(ScriptedPrompter::new(
        vec![
            select(0),
            text("T0123"),
            select(0),
            select(3),
            text(&command),
            select(0),
            text(""),
            Answer::Yes,
            // The target question: the default.
            select(0),
        ],
        Vec::new(),
    ));

    let document = config_setup(&fixture.terminal(&prompter, &[]), ".".to_owned())
        .await
        .expect("set up");

    let identity = fs::canonicalize(fixture.project())
        .expect("the project")
        .display()
        .to_string();
    assert_eq!(document.agent, identity);
    assert_eq!(document.configurations_written, ["notifier-slack"]);
    assert_eq!(document.secrets_written, ["notifier-slack-token"]);
    assert_eq!(
        fs::read_to_string(&marker).expect("read"),
        "read\n",
        "read once"
    );
    let text = fixture.text();
    assert!(
        text.contains("[mcp.notifier-slack]\ninputs.tenant-id = \"T0123\"\ninputs.token = { secret = \"notifier-slack-token\" }\n"),
        "{text}"
    );
    assert!(
        text.contains("[secrets.notifier-slack-token]\ncommand = "),
        "{text}"
    );
    assert!(
        text.contains(&format!(
            "[agents.\"{identity}\"]\nmcp.slack = \"notifier-slack\"\n"
        )),
        "{text}"
    );
    assert!(text.contains("[allowed-servers."), "{text}");
}

#[tokio::test]
async fn setup_needs_a_terminal() {
    let fixture = Fixture::new("").await;
    let error = config_setup(
        &fixture.cx(Interaction::NonInteractive, Confirmations::Ask, None),
        "notifier".to_owned(),
    )
    .await
    .expect_err("no terminal")
    .to_error_object();
    assert_eq!(error.code, ErrorCode::UsageError);
    assert_eq!(
        error.message,
        "`config setup` asks questions, and none can be asked here; use `pandra config show --agent`, `pandra config secret set`, `pandra config mcp set`, or `pandra config set`"
    );
    let steps: Vec<(&str, bool, &str)> = error
        .remediation
        .iter()
        .map(|step| {
            (
                step.command.as_deref().unwrap_or_default(),
                step.needs_user,
                step.description.as_str(),
            )
        })
        .collect();
    assert_eq!(
        steps,
        [(
            "pandra config show --agent notifier",
            false,
            "see what the agent needs and the commands that configure it"
        )]
    );

    let missing = config_setup(
        &fixture.cx(Interaction::NonInteractive, Confirmations::Ask, None),
        "missing".to_owned(),
    )
    .await
    .expect_err("no terminal")
    .to_error_object();
    assert_eq!(missing.code, ErrorCode::UsageError);
    assert!(
        missing.remediation.is_empty(),
        "no inspection step when the agent cannot be inspected: {:?}",
        missing.remediation
    );
}

#[tokio::test]
async fn setup_without_terminal_does_not_build_or_fetch_local_project() {
    let f = crate::common::Fixture::new();
    f.define(&f.tdd_skill("tag = \"v1\""));
    let cx = f.context(pandra_fs::NetworkMode::Online);
    f.lock(pandra_project::LockMode::Sync)
        .await
        .expect("lock pinned dependency");
    let clear_home = || {
        for dir in [cx.dirs().cache_dir(), cx.dirs().data_dir()] {
            if dir.exists() {
                fs::remove_dir_all(dir).expect("clear cached state");
            }
        }
    };

    // Prove direct inspection (`config show --agent .`) fetches the uncached pinned dependency.
    clear_home();
    let before_show = f.server.requests().len();
    pandra_ops::config_show_agent(&cx, ".".to_owned())
        .await
        .expect("direct inspection succeeds");
    assert!(
        f.server.requests().len() > before_show,
        "direct inspection must fetch the uncached dependency"
    );

    // From the same fresh cache state, non-interactive `config setup .` must refuse without
    // fetching or populating the cache.
    clear_home();
    let before_setup = f.server.requests().len();
    let error = config_setup(&cx, ".".to_owned())
        .await
        .expect_err("no terminal")
        .to_error_object();
    assert_eq!(error.code, ErrorCode::UsageError);
    assert_eq!(
        f.server.requests().len(),
        before_setup,
        "non-interactive setup refusal must not fetch pinned dependencies"
    );
    assert!(
        !cx.dirs().cache_dir().exists(),
        "non-interactive setup refusal must not populate the cache"
    );
    assert!(
        error.remediation.is_empty(),
        "local project omits checked inspection step to avoid building/fetching: {:?}",
        error.remediation
    );
}

#[tokio::test]
async fn setup_asks_a_whole_header_its_template_and_optional_inputs_last() {
    // The registry's `Authorization` header is the input itself, and `X-Region` is optional.
    let mut server = pandra_test_support::slack_server("1.0.0");
    let headers = &mut server["remotes"][0]["headers"];
    headers[0] = serde_json::json!({
        "name": "Authorization",
        "description": "Slack token",
        "isRequired": true,
        "isSecret": true,
    });
    headers
        .as_array_mut()
        .expect("headers")
        .push(serde_json::json!({
            "name": "X-Region",
            "value": "{region}",
            "variables": {"region": {"description": "Region"}},
        }));
    let fixture = Fixture::serving(server, "").await;
    fixture.configure("");
    // New values; Authorization from a command, sent as Bearer; tenant-id typed; region, asked
    // last, left unset; allowed.
    let prompter = Arc::new(ScriptedPrompter::new(
        vec![
            select(0),
            select(0),
            select(3),
            text("printf x"),
            select(1),
            text(""),
            text("T0123"),
            select(0),
            Answer::Yes,
            // The target question: the default.
            select(0),
        ],
        Vec::new(),
    ));

    config_setup(&fixture.terminal(&prompter, &[]), "notifier".to_owned())
        .await
        .expect("set up");

    let text = fixture.text();
    assert!(
        text.contains(
            "inputs.Authorization = { secret = \"notifier-slack-authorization\", format = \"Bearer {}\" }"
        ),
        "{text}"
    );
    assert!(
        !text.contains("region"),
        "an optional input left unset is not written: {text}"
    );
    let asked = prompter.asked();
    // The server's questions, then the target question.
    assert_eq!(asked.len(), 10, "{asked:?}");
    let Some(Question::Select {
        message, choices, ..
    }) = asked.get(7)
    else {
        panic!("the optional input is asked after the required ones: {asked:?}");
    };
    assert_eq!(message, "region: Set it?");
    assert_eq!(choices[0].cells, ["Leave it unset"], "{choices:?}");
    // The template is part of what the user allows, so the question shows it.
    let Some(Question::Confirm { message, .. }) = asked.get(8) else {
        panic!("the question before the target allows the server: {asked:?}");
    };
    let header = message
        .lines()
        .find(|line| line.starts_with("  Inputs:    Authorization"))
        .unwrap_or_else(|| panic!("the header's line: {message}"));
    assert!(header.ends_with(" as \"Bearer {}\""), "{header}");
}

#[tokio::test]
async fn setup_asks_an_optional_secret_header_after_the_required_inputs() {
    // As the registry's GitHub entry declares its token: a whole header, secret but optional.
    let mut server = pandra_test_support::slack_server("1.0.0");
    server["remotes"][0]["headers"][0] = serde_json::json!({
        "name": "Authorization",
        "description": "Slack token",
        "isSecret": true,
    });
    let fixture = Fixture::serving(server, "").await;
    fixture.configure("");
    // New values; tenant-id typed; Authorization, after "Leave it unset", from a command, sent
    // as Bearer; allowed.
    let prompter = Arc::new(ScriptedPrompter::new(
        vec![
            select(0),
            text("T0123"),
            select(1),
            select(3),
            text("printf x"),
            select(1),
            text(""),
            Answer::Yes,
            // The target question: the default.
            select(0),
        ],
        Vec::new(),
    ));

    config_setup(&fixture.terminal(&prompter, &[]), "notifier".to_owned())
        .await
        .expect("set up");

    let text = fixture.text();
    assert!(
        text.contains(
            "inputs.Authorization = { secret = \"notifier-slack-authorization\", format = \"Bearer {}\" }"
        ),
        "{text}"
    );
    assert!(text.contains("inputs.tenant-id = \"T0123\""), "{text}");
    // The first question lists the optional input after the required one.
    let Some(Question::Select { message, .. }) = prompter.asked().first().cloned() else {
        panic!("a choice first");
    };
    let inputs: Vec<&str> = message
        .lines()
        .filter(|line| line.starts_with("  Input:"))
        .collect();
    assert_eq!(
        inputs,
        [
            "  Input:     tenant-id: Slack workspace ID",
            "  Input:     Authorization (optional, secret): Slack token",
        ],
        "{message}"
    );
}

#[tokio::test]
async fn setup_leaves_an_optional_input_unset_without_allowing_the_server() {
    // The GitHub entry's shape: the only input is an optional secret whole header.
    let mut server = pandra_test_support::slack_server("1.0.0");
    server["remotes"][0]["headers"] = serde_json::json!([{
        "name": "Authorization",
        "description": "Slack token",
        "isSecret": true,
    }]);
    let fixture = Fixture::serving(server, "").await;
    fixture.configure("");
    // New values; Authorization left unset.
    let prompter = Arc::new(ScriptedPrompter::new(
        vec![select(0), select(0), select(0)],
        Vec::new(),
    ));

    let document = config_setup(&fixture.terminal(&prompter, &[]), "notifier".to_owned())
        .await
        .expect("set up");

    // Only the target question follows, nothing is allowed, and nothing is written.
    let asked = prompter.asked();
    assert_eq!(asked.len(), 3, "{asked:?}");
    assert!(document.servers_allowed.is_empty(), "{document:?}");
    assert!(document.configurations_written.is_empty(), "{document:?}");
    assert_eq!(fixture.text(), "");
}

#[tokio::test]
async fn setup_offers_to_leave_an_optional_input_with_choices_unset() {
    // Two optional inputs with declared choices: one is left unset, the other takes its last
    // choice, which `Leave it unset` moves one row down.
    let mut server = pandra_test_support::slack_server("1.0.0");
    let headers = server["remotes"][0]["headers"]
        .as_array_mut()
        .expect("headers");
    headers.push(serde_json::json!({
        "name": "X-Region",
        "value": "{region}",
        "variables": {"region": {"description": "Region", "choices": ["us", "eu"]}},
    }));
    headers.push(serde_json::json!({
        "name": "X-Tier",
        "value": "{tier}",
        "variables": {"tier": {"description": "Tier", "choices": ["free", "paid"]}},
    }));
    let fixture = Fixture::serving(server, "").await;
    fixture.configure("");
    // New values; tenant-id typed; token from a command, sent as it is; region left unset;
    // tier `paid`; allowed.
    let prompter = Arc::new(ScriptedPrompter::new(
        vec![
            select(0),
            text("T0123"),
            select(0),
            select(3),
            text("printf x"),
            select(0),
            text(""),
            select(0),
            select(2),
            Answer::Yes,
            // The target question: the default.
            select(0),
        ],
        Vec::new(),
    ));

    config_setup(&fixture.terminal(&prompter, &[]), "notifier".to_owned())
        .await
        .expect("set up");

    let text = fixture.text();
    assert!(text.contains("inputs.tier = \"paid\""), "{text}");
    assert!(
        !text.contains("inputs.region"),
        "an optional input left unset is not written: {text}"
    );
    let Some(Question::Select { choices, .. }) = prompter.asked().get(7).cloned() else {
        panic!("the region question");
    };
    let rows: Vec<Vec<String>> = choices.into_iter().map(|choice| choice.cells).collect();
    assert_eq!(rows, [["Leave it unset"], ["us"], ["eu"]]);
}

const TWO_TARGETS: &str = "\n[targets.a]\nharness = \"claude-code\"\n\n[targets.b]\nharness = \"codex\"\nmodel = \"gpt-6.1-sol\"\n\n[defaults]\ntarget = \"a\"\n";

/// A local server `bridge`, before `slack` in the manifest, whose secret input `token` goes to
/// its environment.
const BRIDGE: &str = "\n[mcp-servers.bridge]\npackage = \"npm\"\nname = \"mcp-remote\"\nversion = \"0.1.0\"\nenv.API_TOKEN = \"{token}\"\n\n[mcp-servers.bridge.inputs.token]\nsecret = true\nrequired = true\n";

/// The fake `security` in a directory of `fixture`'s own, holding no item.
fn keychain(fixture: &Fixture) -> FakeTool {
    let dir = fixture.temp().path().join("keychain");
    fs::create_dir_all(&dir).expect("the keychain's directory");
    FakeTool::install(
        &dir,
        "security",
        &ToolScenario::new([
            ToolAnswer::fail(&["find-generic-password"], "security: not found\n", 44),
            ToolAnswer::ok(&["-i"], ""),
        ]),
    )
}

/// The message of every typed question asked, in order.
fn typed_messages(prompter: &ScriptedPrompter) -> Vec<String> {
    prompter
        .asked()
        .into_iter()
        .filter_map(|question| match question {
            Question::Text { message, .. } => Some(message),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn going_back_in_setup_writes_nothing_until_the_end() {
    // New values with a typed token, allowed; Escape at the target goes back to Allow it?.
    let script = |last: Vec<Answer>| {
        let mut answers = vec![
            select(0),
            text("T0123"),
            select(0),
            select(0),
            text(""),
            Answer::Yes,
            Answer::Back,
        ];
        answers.extend(last);
        answers
    };

    let fixture = Fixture::new("").await;
    fixture.configure(TWO_TARGETS);
    let security = keychain(&fixture);
    let prompter = Arc::new(ScriptedPrompter::new(
        script(vec![Answer::No]),
        vec![SecretValue::new("v1".to_owned())],
    ));
    let error = config_setup(
        &fixture.cx_keychain(prompter, &security.path),
        "notifier".to_owned(),
    )
    .await
    .expect_err("no at Allow it?")
    .to_error_object();
    assert_eq!(
        (error.code, error.message.as_str()),
        (ErrorCode::Interrupted, "nothing was written")
    );
    assert_eq!(fixture.text(), TWO_TARGETS);
    assert_eq!(security.calls().len(), 0, "the keychain was not used");

    // Yes again, then a target: the keychain holds the value, and the file the server and the
    // target.
    let fixture = Fixture::new("").await;
    fixture.configure(TWO_TARGETS);
    let security = keychain(&fixture);
    let prompter = Arc::new(ScriptedPrompter::new(
        script(vec![Answer::Yes, select(1)]),
        vec![SecretValue::new("v1".to_owned())],
    ));
    config_setup(
        &fixture.cx_keychain(prompter, &security.path),
        "notifier".to_owned(),
    )
    .await
    .expect("set up");
    let added: Vec<String> = security
        .calls()
        .into_iter()
        .filter(|call| call.argv.get(1).map(String::as_str) == Some("-i"))
        .map(|call| call.stdin)
        .collect();
    assert_eq!(
        added,
        ["add-generic-password -s \"pandra\" -a \"notifier-slack-token\" -X 7631\n"]
    );
    let text = fixture.text();
    assert!(text.contains("[mcp.notifier-slack]"), "{text}");
    assert!(text.contains("target = \"a\""), "{text}");
}

#[tokio::test]
async fn two_servers_cannot_take_one_name() {
    let fixture = Fixture::new(BRIDGE).await;
    fixture.configure("");
    // bridge's token from a command, named `tok`; slack's token from a command, named `tok`,
    // refused, then its default.
    let prompter = Arc::new(ScriptedPrompter::new(
        vec![
            select(0),
            select(0),
            select(3),
            text("printf a"),
            text("tok"),
            Answer::Yes,
            select(0),
            text("T0123"),
            select(0),
            select(3),
            text("printf b"),
            select(0),
            text("tok"),
            text(""),
            Answer::Yes,
            // The target question: the default.
            select(0),
        ],
        Vec::new(),
    ));

    config_setup(&fixture.terminal(&prompter, &[]), "notifier".to_owned())
        .await
        .expect("set up");

    let messages = typed_messages(&prompter);
    assert_eq!(
        messages[messages.len() - 2..],
        [
            "token: Secret name",
            "another input of this command uses secret tok\ntoken: Secret name",
        ]
    );
    let text = fixture.text();
    assert!(
        text.contains("[secrets.tok]\ncommand = \"printf a\""),
        "{text}"
    );
    assert!(
        text.contains("[secrets.notifier-slack-token]\ncommand = \"printf b\""),
        "{text}"
    );
}

#[tokio::test]
async fn a_later_servers_proposed_name_is_reserved() {
    let fixture = Fixture::new(BRIDGE).await;
    fixture.configure("");
    // bridge's token named with slack's proposal, refused, then its own default; slack's token
    // takes its default.
    let prompter = Arc::new(ScriptedPrompter::new(
        vec![
            select(0),
            select(0),
            select(3),
            text("printf a"),
            text("notifier-slack-token"),
            text(""),
            Answer::Yes,
            select(0),
            text("T0123"),
            select(0),
            select(3),
            text("printf b"),
            select(0),
            text(""),
            Answer::Yes,
            // The target question: the default.
            select(0),
        ],
        Vec::new(),
    ));

    config_setup(&fixture.terminal(&prompter, &[]), "notifier".to_owned())
        .await
        .expect("set up");

    assert!(
        typed_messages(&prompter).contains(
            &"another input of this command uses secret notifier-slack-token\ntoken: Secret name"
                .to_owned()
        ),
        "{:?}",
        typed_messages(&prompter)
    );
    let text = fixture.text();
    assert!(
        text.contains("[secrets.notifier-bridge-token]\ncommand = \"printf a\""),
        "{text}"
    );
    assert!(
        text.contains("[secrets.notifier-slack-token]\ncommand = \"printf b\""),
        "{text}"
    );
}

#[tokio::test]
async fn setup_asks_the_name_of_a_typed_value() {
    let fixture = Fixture::new("").await;
    fixture.configure("");
    let security = keychain(&fixture);
    let prompter = Arc::new(ScriptedPrompter::new(
        vec![
            select(0),
            text("T0123"),
            select(0),
            select(0),
            text("my-token"),
            Answer::Yes,
            // The target question: the default.
            select(0),
        ],
        vec![SecretValue::new("v1".to_owned())],
    ));

    config_setup(
        &fixture.cx_keychain(Arc::<ScriptedPrompter>::clone(&prompter), &security.path),
        "notifier".to_owned(),
    )
    .await
    .expect("set up");

    assert_eq!(
        prompter.secret_messages(),
        ["token: Value to store in the OS keychain"]
    );
    let calls: Vec<String> = security
        .calls()
        .into_iter()
        .map(|call| format!("{} {}", call.argv[1..].join(" "), call.stdin))
        .collect();
    // The name's look-up when it is asked, and again when the save registers it, each without
    // `-w`, so no value is read; then the one write.
    assert_eq!(
        calls,
        [
            "find-generic-password -s pandra -a my-token ".to_owned(),
            "find-generic-password -s pandra -a my-token ".to_owned(),
            "-i add-generic-password -s \"pandra\" -a \"my-token\" -X 7631\n".to_owned(),
        ]
    );
    let text = fixture.text();
    assert!(
        text.contains("inputs.token = { secret = \"my-token\" }"),
        "{text}"
    );
}

mod failed_read;
mod models;
mod new_target;
mod not_here;
mod review;
mod scope;
mod server_rows;
mod target;
mod target_install;
mod target_question;
