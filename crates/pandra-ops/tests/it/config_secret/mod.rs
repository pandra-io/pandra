//! `pandra config secret set`, `list`, and `remove`: references registered after one read, never a value
//! in the file or the data directory. The stores are fakes; no test reaches a real keychain.

use crate::config_common;

use std::path::PathBuf;

use config_common::{EXAMPLE, Setup, block_on, force_step, steps};
use std::sync::Arc;

use pandra_ops::{
    Answer, Context, ContextOptions, Force, Interaction, OpError, Question, Replace, SecretInput,
    SecretSetRequest, StoreChoice, config_secret_check, config_secret_ls, config_secret_rm,
    config_secret_set,
};
use pandra_secrets::SecretValue;

use crate::scripted_prompter::ScriptedPrompter;
use pandra_protocol::{ErrorCode, IssueCode, SecretName, SecretSetDocument, StoredValue};
use pandra_test_support::{FakeTool, TempDir, ToolAnswer, ToolScenario, assert_secret_absent};
use zeroize::Zeroizing;

/// The value the fakes hold, which must never reach Pandra's files.
const CANARY: &str = "tok-7f3a";

/// The inputs a test hands Pandra, kept apart from Pandra's own directories: the fake fnox, `op`,
/// and `bw`, and files a `file` source names.
struct Inputs {
    dir: TempDir,
    fnox: FakeTool,
}

impl Inputs {
    fn new(fnox: &ToolScenario) -> Self {
        let dir = TempDir::new();
        let bin = dir.path().join("bin");
        std::fs::create_dir_all(&bin).expect("mkdir");
        let fnox = FakeTool::install(&bin, "fnox", fnox);
        FakeTool::install(&bin, "op", &ToolScenario::default());
        FakeTool::install(&bin, "bw", &ToolScenario::default());
        Self { dir, fnox }
    }

    fn bin(&self) -> PathBuf {
        self.dir.path().join("bin")
    }

    /// The configuration that names the fake fnox.
    fn config(&self) -> String {
        format!("[fnox]\npath = \"{}\"\n", self.bin().join("fnox").display())
    }
}

/// A context whose `PATH` is the inputs' `bin`, with `extra` variables.
fn cx(setup: &Setup, inputs: &Inputs, extra: &[(&str, &str)]) -> Context {
    let path = inputs.bin().to_string_lossy().into_owned();
    let mut vars = vec![("PATH", path.as_str())];
    vars.extend_from_slice(extra);
    setup.cx_with(&vars, ContextOptions::default())
}

fn name(text: &str) -> SecretName {
    SecretName::try_new(text).expect("a name")
}

fn stdin(bytes: &[u8]) -> SecretInput {
    SecretInput::Stdin(Zeroizing::new(bytes.to_vec()))
}

fn secret_set(
    cx: &Context,
    secret: &str,
    store: StoreChoice,
    input: SecretInput,
) -> Result<SecretSetDocument, OpError> {
    block_on(config_secret_set(
        cx,
        SecretSetRequest {
            name: name(secret),
            store: Some(store),
            replace: Replace::No,
            input,
        },
    ))
}

/// The canary is in none of Pandra's own files.
fn assert_clean(setup: &Setup) {
    assert_secret_absent(setup.temp.path(), CANARY);
}

fn one_password(account: Option<&str>) -> StoreChoice {
    StoreChoice::OnePassword {
        reference: "op://Work/Slack/token".to_owned(),
        account: account.map(str::to_owned),
    }
}

/// The fake fnox: its version, then `answer` to every read.
fn fnox(answer: ToolAnswer) -> ToolScenario {
    ToolScenario::new([ToolAnswer::ok(&["--version"], "fnox 1.48.0\n"), answer])
}

fn answers(stdout: &str) -> ToolScenario {
    fnox(ToolAnswer::ok(&["get", "PANDRA_VALUE"], stdout))
}

#[test]
fn read_only_stores_register_references() {
    let inputs = Inputs::new(&answers(&format!("{CANARY}\n")));
    let setup = Setup::new(&inputs.config());
    let cx = cx(&setup, &inputs, &[("BW_SESSION", "s")]);

    let error = secret_set(&cx, "slack", one_password(None), stdin(b"v"))
        .expect_err("1Password is read only")
        .to_error_object();
    assert_eq!(error.code, ErrorCode::SecretStoreReadOnly);
    assert_eq!(error.message, "Pandra does not write to 1Password");
    assert_eq!(
        error.remediation[0].description,
        "save the token in 1Password first, then run this command without input"
    );
    assert_eq!(setup.text(), inputs.config());
    assert!(inputs.fnox.calls().is_empty(), "no store was read");

    let document = secret_set(&cx, "slack", one_password(None), stdin(b"")).expect("registered");
    assert_eq!(document.read_length, Some(8));
    assert!(
        setup
            .text()
            .ends_with("[secrets.slack]\n1password = \"op://Work/Slack/token\"\n"),
        "{}",
        setup.text()
    );
    secret_set(&cx, "slack", one_password(Some("a")), stdin(b"")).expect("with an account");
    assert!(setup.text().ends_with(
        "[secrets.slack]\n1password = { reference = \"op://Work/Slack/token\", account = \"a\" }\n"
    ));
    secret_set(
        &cx,
        "b",
        StoreChoice::Bitwarden {
            item: "Deploy/token".to_owned(),
        },
        stdin(b""),
    )
    .expect("bitwarden");
    assert!(
        setup
            .text()
            .ends_with("[secrets.b]\nbitwarden = \"Deploy/token\"\n")
    );

    let error = secret_set(
        &cx,
        "a",
        StoreChoice::AwsSecretsManager {
            reference: "arn:aws:secretsmanager:r:1:secret:n".to_owned(),
            json_key: None,
            region: None,
            profile: None,
        },
        stdin(b"v"),
    )
    .expect_err("AWS is read only")
    .to_error_object();
    assert_eq!(
        error.message,
        "Pandra does not write to AWS Secrets Manager"
    );

    inputs.fnox.set_scenario(&fnox(ToolAnswer::fail(
        &["get", "PANDRA_VALUE"],
        "fnox::provider::secret_not_found\n  x secret not found",
        1,
    )));
    let before = setup.text();
    let error = secret_set(&cx, "missing", one_password(None), stdin(b""))
        .expect_err("not found")
        .to_error_object();
    assert_eq!(error.code, ErrorCode::SecretMissing, "{}", error.message);
    assert!(
        error.message.contains("secret \"missing\""),
        "{}",
        error.message
    );
    assert_eq!(setup.text(), before);
    assert_clean(&setup);
}

#[test]
fn a_named_file_that_does_not_exist_yet_is_created() {
    let inputs = Inputs::new(&ToolScenario::default());
    let setup = Setup::new("");
    let named = setup.temp.path().join("named.toml");
    let named_text = named.to_string_lossy().into_owned();
    let cx = cx(
        &setup,
        &inputs,
        &[("PANDRA_CONFIG_FILE", named_text.as_str())],
    );
    secret_set(
        &cx,
        "gh",
        StoreChoice::Env {
            var: "GH_TOKEN".to_owned(),
        },
        stdin(b""),
    )
    .expect("registered");
    assert!(
        std::fs::read_to_string(&named)
            .expect("created")
            .ends_with("[secrets.gh]\nenv = \"GH_TOKEN\"\n")
    );
}

#[test]
fn command_env_and_file() {
    let inputs = Inputs::new(&ToolScenario::default());
    let setup = Setup::new(&inputs.config());
    let cx = cx(&setup, &inputs, &[]);

    let document = secret_set(
        &cx,
        "gh",
        StoreChoice::Command {
            command: format!("printf {CANARY}"),
        },
        stdin(b""),
    )
    .expect("a command");
    assert_eq!(document.read_length, Some(8));
    assert!(
        setup
            .text()
            .ends_with(&format!("command = \"printf {CANARY}\"\n"))
    );

    let error = secret_set(
        &cx,
        "gh2",
        StoreChoice::Command {
            command: "echo 'gh: no oauth token found for github.com' >&2; exit 1".to_owned(),
        },
        stdin(b""),
    )
    .expect_err("a failing command")
    .to_error_object();
    assert_eq!(error.code, ErrorCode::SecretUnreadable);
    assert_eq!(
        error.message,
        "`echo 'gh: no oauth token found for github.com' >&2; exit 1` failed (exit 1), so secret \"gh2\" could not be read\n  gh: no oauth token found for github.com"
    );
    assert_eq!(error.remediation, []);

    let document = secret_set(
        &cx,
        "e",
        StoreChoice::Env {
            var: "CI_TOKEN".to_owned(),
        },
        stdin(b""),
    )
    .expect("an unset variable registers");
    let codes: Vec<IssueCode> = document.warnings.iter().map(|issue| issue.code).collect();
    assert_eq!(codes, [IssueCode::SecretMissing]);

    let document = secret_set(
        &cx,
        "f",
        StoreChoice::File {
            path: PathBuf::from("/nonexistent"),
        },
        stdin(b""),
    )
    .expect("a missing file registers");
    assert_eq!(document.warnings.len(), 1);

    let error = secret_set(
        &cx,
        "e2",
        StoreChoice::Env {
            var: "bad name".to_owned(),
        },
        stdin(b""),
    )
    .expect_err("not a variable")
    .to_error_object();
    assert_eq!(error.code, ErrorCode::UsageError);
    // The command's output is a value: it reaches nothing Pandra keeps.
    assert_secret_absent(setup.temp.path(), &format!("{CANARY}\n"));
}

fn aws(
    reference: &str,
    json_key: Option<&str>,
    region: Option<&str>,
    profile: Option<&str>,
) -> StoreChoice {
    StoreChoice::AwsSecretsManager {
        reference: reference.to_owned(),
        json_key: json_key.map(str::to_owned),
        region: region.map(str::to_owned),
        profile: profile.map(str::to_owned),
    }
}

#[test]
fn aws_forms() {
    const ARN: &str = "arn:aws:secretsmanager:r:1:secret:n";
    let inputs = Inputs::new(&answers("v\n"));
    let setup = Setup::new(&inputs.config());
    let cx = cx(&setup, &inputs, &[]);
    let rows = [
        (
            aws(ARN, None, None, None),
            format!("[secrets.a]\naws-secrets-manager = \"{ARN}\"\n"),
        ),
        (
            aws(ARN, Some("pw"), None, None),
            format!("[secrets.a]\naws-secrets-manager = \"{ARN}\"\njson-key = \"pw\"\n"),
        ),
        (
            aws("prod/db", None, Some("ap-northeast-1"), None),
            "[secrets.a]\naws-secrets-manager = { name = \"prod/db\", region = \"ap-northeast-1\" }\n"
                .to_owned(),
        ),
        (
            aws("prod/db", None, Some("ap-northeast-1"), Some("p")),
            "[secrets.a]\naws-secrets-manager = { name = \"prod/db\", region = \"ap-northeast-1\" }\nprofile = \"p\"\n"
                .to_owned(),
        ),
        (
            aws(ARN, Some("pw"), None, Some("p")),
            format!("[secrets.a]\naws-secrets-manager = \"{ARN}\"\nprofile = \"p\"\njson-key = \"pw\"\n"),
        ),
    ];
    for (store, expected) in rows {
        // A JSON key reads one key of the secret's JSON object.
        let json = matches!(
            &store,
            StoreChoice::AwsSecretsManager {
                json_key: Some(_),
                ..
            }
        );
        inputs
            .fnox
            .set_scenario(&answers(if json { "{\"pw\": \"v\"}\n" } else { "v\n" }));
        let document = secret_set(&cx, "a", store, stdin(b"")).expect("registered");
        assert_eq!(document.read_length, Some(1));
        assert!(setup.text().ends_with(&expected), "{}", setup.text());
    }

    // The last row's text reads back as the same source, profile, and JSON key.
    let read = pandra_config::read(cx.config_source(), cx.dirs().home()).expect("read");
    let config = read.configuration().expect("a configuration");
    assert_eq!(
        config.secret(&name("a")).expect("a").value.source,
        pandra_secrets::ValueSource::AwsSecretsManager {
            secret: pandra_secrets::AwsSecret::Arn(ARN.to_owned()),
            json_key: Some("pw".to_owned()),
            profile: Some("p".to_owned()),
        }
    );

    let error = secret_set(&cx, "a", aws("prod/db", None, None, None), stdin(b""))
        .expect_err("no region")
        .to_error_object();
    assert_eq!(error.code, ErrorCode::UsageError);
    assert!(
        error.message.contains("--region") && error.message.contains("ARN"),
        "{}",
        error.message
    );
    let error = secret_set(
        &cx,
        "a",
        aws("arn:aws:secretsmanager:r:1:secret:n:pw::", None, None, None),
        stdin(b""),
    )
    .expect_err("a version suffix")
    .to_error_object();
    assert_eq!(
        error.code,
        ErrorCode::ConfigurationInvalid,
        "{}",
        error.message
    );
}

#[test]
fn ls_and_rm() {
    let inputs = Inputs::new(&ToolScenario::default());
    let setup = Setup::new(EXAMPLE);
    let cx = cx(&setup, &inputs, &[("PANDRA_SECRET_SLACK_TOKEN", "x")]);
    let listed = block_on(config_secret_ls(&cx)).expect("ls");
    let rows: Vec<(&str, &str, bool)> = listed
        .secrets
        .iter()
        .map(|listed| {
            (
                listed.secret.name.as_str(),
                listed.secret.store.as_str(),
                listed.secret.override_set,
            )
        })
        .collect();
    assert_eq!(
        rows,
        [
            ("claude-work-token", "keychain", false),
            ("slack-token", "1password", true)
        ]
    );

    let error = block_on(config_secret_rm(&cx, name("claude-work-token"), Force::No))
        .expect_err("still used")
        .to_error_object();
    assert_eq!(error.code, ErrorCode::ConfigurationInvalid);
    assert_eq!(
        error.message,
        "secret \"claude-work-token\" is still used, so it was not removed"
    );
    assert_eq!(
        steps(&error),
        force_step("pandra config secret remove claude-work-token --force")
    );
    assert_eq!(
        error.issues[0].message,
        "config.toml:13: \"targets.claude-work.env.CLAUDE_CODE_OAUTH_TOKEN\" names secret \"claude-work-token\""
    );
    let details = error.issues[0].details.as_ref().expect("details");
    assert_eq!(
        (details["key"].as_str(), details["line"].as_u64()),
        (
            Some("targets.claude-work.env.CLAUDE_CODE_OAUTH_TOKEN"),
            Some(13)
        )
    );
    assert_eq!(setup.text(), EXAMPLE);

    // An MCP configuration's input counts as a use too.
    let error = block_on(config_secret_rm(&cx, name("slack-token"), Force::No))
        .expect_err("still used by an MCP input")
        .to_error_object();
    assert_eq!(error.code, ErrorCode::ConfigurationInvalid);
    let keys: Vec<Option<&str>> = error
        .issues
        .iter()
        .map(|issue| issue.details.as_ref().and_then(|d| d["key"].as_str()))
        .collect();
    assert!(
        keys.contains(&Some("mcp.slack-work.inputs.token")),
        "{keys:?}"
    );
    assert_eq!(
        error.message,
        "secret \"slack-token\" is still used, so it was not removed"
    );
    assert_eq!(
        steps(&error),
        force_step("pandra config secret remove slack-token --force")
    );
    assert_eq!(setup.text(), EXAMPLE);

    // So does an agent's variable.
    let used_by_agent = format!(
        "{EXAMPLE}\n[secrets.agent-token]\nenv = \"A\"\n\n[agents.\"ghcr.io/acme/watcher\"]\nenv.TOKEN = {{ secret = \"agent-token\" }}\n"
    );
    let setup = Setup::new(&used_by_agent);
    let error = block_on(config_secret_rm(
        &setup.cx(),
        name("agent-token"),
        Force::No,
    ))
    .expect_err("still used by an agent")
    .to_error_object();
    assert_eq!(
        error.message,
        "secret \"agent-token\" is still used, so it was not removed"
    );
    assert_eq!(
        steps(&error),
        force_step("pandra config secret remove agent-token --force")
    );
    let details = error.issues[0].details.as_ref().expect("details");
    assert_eq!(
        details["key"].as_str(),
        Some("agents.\"ghcr.io/acme/watcher\".env.TOKEN")
    );
    assert_eq!(setup.text(), used_by_agent);

    let setup = Setup::new(&format!(
        "{EXAMPLE}\n# unused\n[secrets.unused]\nenv = \"U\"\n"
    ));
    block_on(config_secret_rm(&setup.cx(), name("unused"), Force::No)).expect("removed");
    assert_eq!(setup.text(), EXAMPLE);
}

#[test]
fn rm_force_removes_what_names_it() {
    const SECRET: &str = "\n[secrets.tok]\nenv = \"TOK\"\n";
    // Each row: the file before the secret, the keys removed, and the file after.
    let rows: [(&str, &str, &[&str], &str); 3] = [
        (
            "every kind of user",
            "[targets.w]\nharness = \"claude-code\"\nenv.ANTHROPIC_API_KEY = { secret = \"tok\" }\n\n[agents.a]\nenv.TOKEN = { secret = \"tok\" }\n\n[mcp.m]\ninputs.token = { secret = \"tok\" }\ninputs.team = \"t\"\n",
            &[
                "targets.w.env.ANTHROPIC_API_KEY",
                "agents.a.env.TOKEN",
                "mcp.m.inputs.token",
            ],
            "[targets.w]\nharness = \"claude-code\"\n\n[mcp.m]\ninputs.team = \"t\"\n",
        ),
        (
            "an MCP configuration's last inputs",
            "# slack\n[mcp.m]\ninputs.token = { secret = \"tok\" }\ninputs.user-token = { secret = \"tok\" }\n\n[mcp.n]\ninputs.x = \"y\"\n\n[agents.a]\nmcp.s = \"m\"\n",
            &["mcp.m.inputs.token", "mcp.m.inputs.user-token"],
            "# slack\n[mcp.m]\n\n[mcp.n]\ninputs.x = \"y\"\n\n[agents.a]\nmcp.s = \"m\"\n",
        ),
        ("nothing names it", "", &[], ""),
    ];
    for (label, text, unset, expected) in rows {
        let setup = Setup::new(&format!("{text}{SECRET}"));
        let removed =
            block_on(config_secret_rm(&setup.cx(), name("tok"), Force::Yes)).expect(label);
        assert_eq!(removed.unset, unset, "{label}");
        assert_eq!(setup.text(), expected, "{label}");
    }
}

/// A forced removal that would break another rule, a harness's rule included, is refused with that
/// rule's error, and the refusal without `--force` offers no step that would fail so.
#[test]
fn rm_force_that_breaks_another_rule_is_refused() {
    const SECRETS: &str = "\n[secrets.tok]\nenv = \"TOK\"\n\n[secrets.gw]\nenv = \"GW\"\n";
    // Each row: the file before the secrets, and the issue of the forced removal as
    // `(code, key)`.
    let rows = [
        (
            "a template that uses the input",
            "[mcp.m]\nurl = \"https://m.example/mcp\"\nheaders.Authorization = \"{token}\"\ninputs.token = { secret = \"tok\" }\n",
            (IssueCode::ValueInvalid, "mcp.m.headers.Authorization"),
        ),
        (
            "a gateway's base URL",
            "[targets.w]\nharness = \"claude-code\"\nenv.ANTHROPIC_BASE_URL = { secret = \"tok\" }\nenv.ANTHROPIC_AUTH_TOKEN = { secret = \"gw\" }\n",
            (
                IssueCode::ValueInvalid,
                "targets.w.env.ANTHROPIC_AUTH_TOKEN",
            ),
        ),
    ];
    for (label, text, issue) in rows {
        let text = format!("{text}{SECRETS}");
        let setup = Setup::new(&text);
        let refused = block_on(config_secret_rm(&setup.cx(), name("tok"), Force::No))
            .expect_err(label)
            .to_error_object();
        assert_eq!(steps(&refused), [], "{label}");
        let error = block_on(config_secret_rm(&setup.cx(), name("tok"), Force::Yes))
            .expect_err(label)
            .to_error_object();
        assert_eq!(error.code, ErrorCode::ConfigurationInvalid, "{label}");
        let issues: Vec<(IssueCode, Option<&str>)> = error
            .issues
            .iter()
            .map(|issue| {
                (
                    issue.code,
                    issue.details.as_ref().and_then(|d| d["key"].as_str()),
                )
            })
            .collect();
        assert_eq!(issues, [(issue.0, Some(issue.1))], "{label}");
        assert_eq!(setup.text(), text, "{label}");
    }
}

#[test]
fn changing_a_used_secret_replaces_its_table() {
    let inputs = Inputs::new(&ToolScenario::default());
    let setup = Setup::new(EXAMPLE);
    let cx = cx(&setup, &inputs, &[("TOKEN", "t")]);
    secret_set(
        &cx,
        "claude-work-token",
        StoreChoice::Env {
            var: "TOKEN".to_owned(),
        },
        stdin(b""),
    )
    .expect("replaced");
    // The table keeps its place in the file; only its source changes.
    assert_eq!(
        setup.text(),
        EXAMPLE.replace(
            "[secrets.claude-work-token]\nkeychain = { service = \"pandra\", account = \"claude-work-token\" }\n",
            "[secrets.claude-work-token]\nenv = \"TOKEN\"\n"
        )
    );
}

#[test]
fn a_command_that_prints_nothing_registers_nothing() {
    let inputs = Inputs::new(&ToolScenario::default());
    let setup = Setup::new(&inputs.config());
    let cx = cx(&setup, &inputs, &[]);
    let error = secret_set(
        &cx,
        "empty",
        StoreChoice::Command {
            command: "true".to_owned(),
        },
        stdin(b""),
    )
    .expect_err("no value")
    .to_error_object();
    assert_eq!(error.code, ErrorCode::SecretUnreadable);
    assert_eq!(
        error.message,
        "secret \"empty\" (command true): the command printed nothing"
    );
    assert_eq!(setup.text(), inputs.config());
}

#[test]
fn a_value_offered_to_a_file_is_refused() {
    let inputs = Inputs::new(&ToolScenario::default());
    let setup = Setup::new(&inputs.config());
    let cx = cx(&setup, &inputs, &[]);
    // The file exists, so only the offered value stops the registration.
    let token = inputs.dir.path().join("token");
    std::fs::write(&token, format!("{CANARY}\n")).expect("write the token");
    let error = secret_set(&cx, "f", StoreChoice::File { path: token }, stdin(b"x"))
        .expect_err("a file is read only")
        .to_error_object();
    assert_eq!(error.code, ErrorCode::SecretStoreReadOnly);
    assert_eq!(error.message, "Pandra does not write to a file");
    assert_eq!(
        error.remediation[0].description,
        "save the value in a file first, then run this command without input"
    );
    assert_eq!(setup.text(), inputs.config());
}

/// What `security` prints when the keychain has no such item, with its exit code 44.
const KEYCHAIN_NOT_FOUND: &str =
    "security: SecKeychainSearchCopyNext: The specified item could not be found in the keychain.\n";
/// The canary as `security -i`'s `-X` reads it: its bytes in hex.
const CANARY_HEX: &str = "746f6b2d37663361";
/// The `find-generic-password` arguments of the keychain item of secret `kc`.
const FIND_KC: &[&str] = &["find-generic-password", "-s", "pandra", "-a", "kc"];

/// The table that registers secret `kc` in the keychain, as the file ends with it.
const KC_TABLE: &str = "[secrets.kc]\nkeychain = { service = \"pandra\", account = \"kc\" }\n";

/// The fake `security` in the inputs' `bin`, answering `scenario`.
fn security(inputs: &Inputs, scenario: &ToolScenario) -> FakeTool {
    FakeTool::install(&inputs.bin(), "security", scenario)
}

/// A context whose keychain is the fake `security`.
fn keychain_cx(setup: &Setup, inputs: &Inputs, security: &FakeTool) -> Context {
    let path = inputs.bin().to_string_lossy().into_owned();
    setup.cx_with(
        &[("PATH", path.as_str())],
        ContextOptions {
            keychain_program: Some(security.path.clone()),
            ..ContextOptions::default()
        },
    )
}

/// The subcommand of each call to `security`, oldest first.
fn security_commands(security: &FakeTool) -> Vec<String> {
    security
        .calls()
        .iter()
        .map(|call| call.argv[1].clone())
        .collect()
}

#[test]
fn an_empty_keychain_entry_stores_standard_input_through_security_stdin() {
    let inputs = Inputs::new(&ToolScenario::default());
    let security = security(
        &inputs,
        &ToolScenario::new([
            ToolAnswer::fail(FIND_KC, KEYCHAIN_NOT_FOUND, 44),
            ToolAnswer::ok(&["-i"], ""),
        ]),
    );
    let setup = Setup::new(&inputs.config());
    let cx = keychain_cx(&setup, &inputs, &security);

    let document = secret_set(
        &cx,
        "kc",
        StoreChoice::Keychain,
        stdin(format!("{CANARY}\n").as_bytes()),
    )
    .expect("stored");
    assert_eq!(
        document.stored,
        Some(StoredValue {
            store: "keychain".to_owned(),
            length_chars: 8,
        })
    );
    assert_eq!(document.read_length, None);
    assert_eq!(
        security_commands(&security),
        ["find-generic-password", "-i"]
    );
    let calls = security.calls();
    assert_eq!(
        calls[1].stdin,
        format!("add-generic-password -s \"pandra\" -a \"kc\" -X {CANARY_HEX}\n")
    );
    for call in &calls {
        assert!(
            !call
                .argv
                .iter()
                .any(|arg| arg.contains(CANARY) || arg.contains(CANARY_HEX)),
            "the value is in the arguments: {:?}",
            call.argv
        );
    }
    assert!(setup.text().ends_with(KC_TABLE), "{}", setup.text());
    assert_clean(&setup);
}

#[test]
fn a_keychain_entry_with_a_value_is_registered_replaced_and_removed() {
    let inputs = Inputs::new(&ToolScenario::default());
    let security = security(
        &inputs,
        &ToolScenario::new([
            ToolAnswer::ok(FIND_KC, "kept\n"),
            ToolAnswer::ok(&["-i"], ""),
            ToolAnswer::ok(&["delete-generic-password"], ""),
        ]),
    );
    let setup = Setup::new(&inputs.config());
    let cx = keychain_cx(&setup, &inputs, &security);

    // Without `replace`, a value on standard input is refused rather than dropped: the entry
    // keeps its value and the file is not written.
    let error = secret_set(&cx, "kc", StoreChoice::Keychain, stdin(CANARY.as_bytes()))
        .expect_err("a value it would not store")
        .to_error_object();
    assert_eq!(error.code, ErrorCode::UsageError);
    assert_eq!(
        error.message,
        "the keychain already holds a value for secret \"kc\", so the value on standard input was not stored"
    );
    assert_eq!(
        error
            .remediation
            .iter()
            .map(|step| step.command.as_deref().unwrap_or_default())
            .collect::<Vec<_>>(),
        ["pandra config secret set kc --keychain --replace"]
    );
    assert_eq!(setup.text(), inputs.config());
    assert_eq!(security_commands(&security), ["find-generic-password"]);

    // With no input, the entry is only registered.
    let document = secret_set(&cx, "kc", StoreChoice::Keychain, stdin(b"")).expect("registered");
    assert_eq!(document.stored, None);
    assert_eq!(document.read_length, Some(4));
    assert_eq!(
        security_commands(&security),
        ["find-generic-password", "find-generic-password"]
    );
    assert!(setup.text().ends_with(KC_TABLE), "{}", setup.text());

    let document = block_on(config_secret_set(
        &cx,
        SecretSetRequest {
            name: name("kc"),
            store: Some(StoreChoice::Keychain),
            replace: Replace::Yes,
            input: stdin(CANARY.as_bytes()),
        },
    ))
    .expect("replaced");
    assert_eq!(
        document.stored,
        Some(StoredValue {
            store: "keychain".to_owned(),
            length_chars: 8,
        })
    );
    let calls = security.calls();
    assert_eq!(
        calls.last().expect("a call").stdin,
        format!("add-generic-password -U -s \"pandra\" -a \"kc\" -X {CANARY_HEX}\n")
    );

    // Removing the secret deletes the stored value.
    block_on(config_secret_rm(&cx, name("kc"), Force::No)).expect("removed");
    assert_eq!(
        security_commands(&security).last().map(String::as_str),
        Some("delete-generic-password")
    );
    assert_eq!(setup.text(), inputs.config());
    assert_clean(&setup);
}

#[test]
fn secret_list_names_each_direct_user_once() {
    // The walk meets the target before the MCP configuration, which the list names first.
    let setup = Setup::new(
        "[secrets.tok]\nenv = \"TOK\"\n\n[secrets.free]\nenv = \"FREE\"\n\n\
         [targets.work]\nharness = \"claude-code\"\nenv.ANTHROPIC_API_KEY = { secret = \"tok\" }\n\n\
         [mcp.slack]\ninputs.a = { secret = \"tok\" }\ninputs.b = { secret = \"tok\" }\n\n\
         [agents.\"ghcr.io/acme/n\"]\nenv.X = { secret = \"tok\" }\n",
    );
    let listed = block_on(config_secret_ls(&setup.cx())).expect("ls");
    let used_by: Vec<(&str, Vec<&str>)> = listed
        .secrets
        .iter()
        .map(|listed| {
            (
                listed.secret.name.as_str(),
                listed.used_by.iter().map(String::as_str).collect(),
            )
        })
        .collect();
    assert_eq!(
        used_by,
        [
            ("free", vec![]),
            (
                "tok",
                vec!["mcp slack", "target work", "agent ghcr.io/acme/n"]
            ),
        ]
    );
}

mod ask;
mod check;
mod keychain;
