//! Pandra's own keychain items: `config secret remove` deletes the item a removed secret names
//! after the file is written, unless another secret names it, and a `keychain` source under
//! another program's service is refused with the `command` source that reads it.

use pandra_protocol::{RemediationStep, RemovedValue};

use super::*;

/// `[secrets.NAME]` read from Pandra's keychain item of `account`.
fn kc(name: &str, account: &str) -> String {
    format!("[secrets.{name}]\nkeychain = {{ service = \"pandra\", account = \"{account}\" }}\n\n")
}

/// `security delete-generic-password` of Pandra's item of `account`.
fn delete_args(account: &str) -> Vec<String> {
    ["delete-generic-password", "-s", "pandra", "-a", account]
        .map(str::to_owned)
        .to_vec()
}

#[test]
fn removing_a_secret_deletes_its_keychain_item_unless_another_secret_names_it() {
    struct Row {
        name: &'static str,
        file: String,
        removed: &'static str,
        force: Force,
        /// What `security delete-generic-password` answers: its exit code.
        delete_exit: i32,
        value: RemovedValue,
        calls: Vec<Vec<String>>,
        /// What the file holds after the removal.
        after: String,
    }
    let target =
        "[targets.work]\nharness = \"claude-code\"\nenv.ANTHROPIC_API_KEY = { secret = \"kc\" }\n";
    let rows = [
        Row {
            name: "without --force",
            file: format!("{}{}", kc("kc", "kc"), kc("other", "other")),
            removed: "kc",
            force: Force::No,
            delete_exit: 0,
            value: RemovedValue::Deleted,
            calls: vec![delete_args("kc")],
            after: kc("other", "other"),
        },
        Row {
            name: "with --force, a secret in use",
            file: format!("{}{target}", kc("kc", "kc")),
            removed: "kc",
            force: Force::Yes,
            delete_exit: 0,
            value: RemovedValue::Deleted,
            calls: vec![delete_args("kc")],
            after: "[targets.work]\nharness = \"claude-code\"\n".to_owned(),
        },
        Row {
            // The first other secret by name, not in the file's order.
            name: "other secrets name the item",
            file: format!("{}{}{}", kc("m", "x"), kc("z", "x"), kc("b", "x")),
            removed: "m",
            force: Force::No,
            delete_exit: 0,
            value: RemovedValue::KeptFor("b".to_owned()),
            calls: Vec::new(),
            after: format!("{}{}", kc("z", "x"), kc("b", "x")),
        },
        Row {
            name: "the item is already gone",
            file: kc("kc", "kc"),
            removed: "kc",
            force: Force::No,
            delete_exit: 44,
            value: RemovedValue::Untouched,
            calls: vec![delete_args("kc")],
            after: String::new(),
        },
        Row {
            name: "another store",
            file: "[secrets.e]\nenv = \"E\"\n".to_owned(),
            removed: "e",
            force: Force::No,
            delete_exit: 0,
            value: RemovedValue::Untouched,
            calls: Vec::new(),
            after: String::new(),
        },
    ];
    for row in rows {
        let inputs = Inputs::new(&ToolScenario::default());
        let answer = match row.delete_exit {
            0 => ToolAnswer::ok(&["delete-generic-password"], ""),
            code => ToolAnswer::fail(&["delete-generic-password"], KEYCHAIN_NOT_FOUND, code),
        };
        let setup = Setup::new(&format!("{}\n{}", inputs.config(), row.file));
        let mut scenario = ToolScenario::new([answer]);
        // What the file held when the keychain ran, so the test sees the deletion follow the
        // write.
        scenario.observe = Some(setup.file());
        let security = security(&inputs, &scenario);
        let cx = keychain_cx(&setup, &inputs, &security);

        let document = block_on(config_secret_rm(&cx, name(row.removed), row.force))
            .unwrap_or_else(|error| panic!("{}: {error:?}", row.name));

        assert_eq!(document.value, row.value, "{}", row.name);
        assert_eq!(document.warnings, [], "{}", row.name);
        let calls: Vec<(Vec<String>, Option<String>)> = security
            .calls()
            .into_iter()
            .map(|call| (call.argv[1..].to_vec(), call.observed))
            .collect();
        let expected: Vec<(Vec<String>, Option<String>)> = row
            .calls
            .into_iter()
            .map(|call| (call, Some(setup.text())))
            .collect();
        assert_eq!(calls, expected, "{}", row.name);
        assert_eq!(
            setup.text().trim_end(),
            format!("{}\n{}", inputs.config(), row.after).trim_end(),
            "{}",
            row.name
        );
    }
}

#[test]
fn a_refused_removal_deletes_nothing() {
    let inputs = Inputs::new(&ToolScenario::default());
    let security = security(
        &inputs,
        &ToolScenario::new([ToolAnswer::ok(&["delete-generic-password"], "")]),
    );
    let file = format!(
        "{}{}[targets.work]\nharness = \"claude-code\"\nenv.ANTHROPIC_API_KEY = {{ secret = \"kc\" }}\n",
        inputs.config(),
        kc("kc", "kc")
    );
    let setup = Setup::new(&file);
    let cx = keychain_cx(&setup, &inputs, &security);

    let error = block_on(config_secret_rm(&cx, name("kc"), Force::No))
        .expect_err("the secret is in use")
        .to_error_object();

    assert_eq!(error.code, ErrorCode::ConfigurationInvalid);
    assert!(security.calls().is_empty(), "security ran");
    assert_eq!(setup.text(), file);
}

#[test]
fn a_failed_deletion_warns_with_the_step_that_deletes_the_item() {
    // Each row: the item's account, then the step's command on Linux and on macOS.
    let rows = [
        (
            "my kc",
            "secret-tool clear service pandra account 'my kc'",
            "security delete-generic-password -s pandra -a 'my kc'",
        ),
        // `secret-tool` would take the account for an option.
        (
            "-kc",
            "secret-tool clear -- service pandra account -kc",
            "security delete-generic-password -s pandra -a -kc",
        ),
    ];
    for (account, linux, macos) in rows {
        let inputs = Inputs::new(&ToolScenario::default());
        let security = security(
            &inputs,
            &ToolScenario::new([ToolAnswer::fail(
                &["delete-generic-password"],
                "security: denied\n",
                51,
            )]),
        );
        let setup = Setup::new(&format!("{}{}", inputs.config(), kc("kc", account)));
        let cx = keychain_cx(&setup, &inputs, &security);

        let document = block_on(config_secret_rm(&cx, name("kc"), Force::No)).expect("removed");

        assert_eq!(document.value, RemovedValue::Untouched, "{account}");
        assert_eq!(
            setup.text().trim_end(),
            inputs.config().trim_end(),
            "{account}"
        );
        let [warning] = &document.warnings[..] else {
            panic!("{account}: one warning: {:?}", document.warnings);
        };
        assert_eq!(warning.code, IssueCode::SecretUnreadable, "{account}");
        assert!(
            warning
                .message
                .ends_with("; its value stays in the OS keychain"),
            "{account}: {}",
            warning.message
        );
        let steps: Vec<RemediationStep> = serde_json::from_value(
            warning.details.as_ref().expect("details")["remediation"].clone(),
        )
        .expect("steps");
        let command = if cfg!(target_os = "macos") {
            macos
        } else {
            linux
        };
        assert_eq!(
            steps,
            [RemediationStep {
                command: Some(command.to_owned()),
                needs_user: true,
                description: "delete it from the keychain".to_owned(),
            }],
            "{account}"
        );
    }
}

#[test]
fn a_keychain_source_of_another_service_is_refused_with_the_command_source_that_reads_it() {
    // Each row: the item's service and account as the file's TOML writes them, then the command
    // the replacement source holds on Linux and on macOS.
    let rows = [
        (
            // A quote, a backslash, and U+FE0F, which TOML writes only as `\uFE0F`.
            "gh:github.com",
            r#""o\"k\\ me\uFE0F""#,
            "secret-tool lookup service gh:github.com account 'o\"k\\ me\u{fe0f}'",
            "security find-generic-password -s gh:github.com -a 'o\"k\\ me\u{fe0f}' -w",
        ),
        // `secret-tool` would take the service for an option.
        (
            "-gh",
            r#""o""#,
            "secret-tool lookup -- service -gh account o",
            "security find-generic-password -s -gh -a o -w",
        ),
    ];
    for (service, account, linux, macos) in rows {
        let setup = Setup::new(&format!(
            "[secrets.gh]\nkeychain = {{ service = \"{service}\", account = {account} }}\n"
        ));

        let error = block_on(config_secret_ls(&setup.cx()))
            .expect_err("another program's item")
            .to_error_object();

        assert_eq!(error.code, ErrorCode::ConfigurationInvalid, "{service}");
        let [issue] = &error.issues[..] else {
            panic!("{service}: one issue: {:?}", error.issues);
        };
        assert_eq!(
            issue.message,
            format!(
                "config.toml:2: \"secrets.gh.keychain\" names a keychain item of service \"{service}\"; Pandra reads only its own keychain items, under service \"pandra\""
            )
        );
        let [step] = &error.remediation[..] else {
            panic!("{service}: one step: {:?}", error.remediation);
        };
        assert!(
            step.command.is_none(),
            "{service}: a step that is not one command"
        );
        // The replacement reads back, as TOML, as the command that reads the item.
        let replacement = step
            .description
            .strip_prefix("Read the item with the OS's own tool instead: replace the source with ")
            .unwrap_or_else(|| panic!("{service}: {}", step.description));
        let replaced: toml_edit::DocumentMut = replacement
            .parse()
            .unwrap_or_else(|error| panic!("{service}: {replacement}: {error}"));
        let command = if cfg!(target_os = "macos") {
            macos
        } else {
            linux
        };
        assert_eq!(replaced["command"].as_str(), Some(command), "{service}");
    }
}
