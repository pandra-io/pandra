//! `pandra config add` and `pandra config remove`: each list key and scope, the agent's lists
//! that start from `[defaults]`, the value checks before anything is written, and the refusals.

use crate::config_common;
use crate::config_set::notifier_identity;

use config_common::{Setup, block_on};
use pandra_ops::{
    Context, ListRequest, OpError, Scope, SetRequest, SetValue, config_add, config_remove,
    config_set,
};
use pandra_protocol::{ConfigWriteDocument, ErrorCode, IssueCode, WriteAction};

const AGENT: &str = "ghcr.io/acme/notifier";

const TARGET: &str = "[targets.work]\nharness = \"claude-code\"\nargs = [\"--add-dir\", \"/a\"]\n";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Change {
    Add,
    Remove,
}

fn change(
    cx: &Context,
    (change, scope, key): (Change, Scope, &str),
    values: &[&str],
) -> Result<ConfigWriteDocument, OpError> {
    let request = ListRequest {
        scope,
        key: key.to_owned(),
        values: values.iter().map(|value| (*value).to_owned()).collect(),
    };
    block_on(async {
        match change {
            Change::Add => config_add(cx, request).await,
            Change::Remove => config_remove(cx, request).await,
        }
    })
}

fn agent() -> Scope {
    Scope::Agent(AGENT.to_owned())
}

fn target() -> Scope {
    Scope::Target("work".to_owned())
}

/// A key and the scope it is in.
type Key<'a> = (Scope, &'a str);

/// A row that writes: its name, the file before, the change, the values, the action reported,
/// and the file after.
type WriteRow<'a> = (
    &'a str,
    &'a str,
    (Change, Scope, &'a str),
    &'a [&'a str],
    WriteAction,
    String,
);

/// A row that is refused: its name, the file, the change, the values, and the error's code and
/// first issue's code.
type RefusedRow<'a> = (
    &'a str,
    &'a str,
    (Change, Scope, &'a str),
    &'a [&'a str],
    (ErrorCode, Option<IssueCode>),
);

/// A change that writes, the action it reports, and the file after it.
#[test]
#[expect(clippy::too_many_lines, reason = "one table of rows")]
fn changes_write_the_list() {
    use Change::{Add, Remove};
    let agent_table = "[agents.\"ghcr.io/acme/notifier\"]\n";
    let rows: Vec<WriteRow<'_>> = vec![
        (
            "add at the root",
            "",
            (Add, Scope::Root, "policy.allow-hosts"),
            &["a.test", "b.test:8443"],
            WriteAction::Set,
            "[policy]\nallow-hosts = [\"a.test\", \"b.test:8443\"]\n".to_owned(),
        ),
        (
            "add in an agent's table",
            "",
            (Add, agent(), "policy.allow-hosts"),
            &["a.test"],
            WriteAction::Set,
            format!("{agent_table}policy.allow-hosts = [\"a.test\"]\n"),
        ),
        (
            "add a port",
            "",
            (Add, Scope::Root, "vm.ports"),
            &["3000"],
            WriteAction::Set,
            "[vm]\nports = [\"3000\"]\n".to_owned(),
        ),
        (
            "add a host to an inline token",
            "[secrets.gh]\nenv = \"V\"\n\n[vm]\ntokens = { github = { secret = \"gh\", hosts = [\"github.com\"] } }\n",
            (Add, Scope::Root, "vm.tokens.github.hosts"),
            &["api.github.com"],
            WriteAction::Set,
            "[secrets.gh]\nenv = \"V\"\n\n[vm]\ntokens = { github = { secret = \"gh\", hosts = [\"github.com\", \"api.github.com\"] } }\n".to_owned(),
        ),
        (
            "add what is there",
            "[policy]\nallow-hosts = [\"a.test\"]\n",
            (Add, Scope::Root, "policy.allow-hosts"),
            &["a.test"],
            WriteAction::Unchanged,
            "[policy]\nallow-hosts = [\"a.test\"]\n".to_owned(),
        ),
        (
            "add one new of two",
            "[policy]\nallow-hosts = [\"a.test\"]\n",
            (Add, Scope::Root, "policy.allow-hosts"),
            &["a.test", "c.test"],
            WriteAction::Set,
            "[policy]\nallow-hosts = [\"a.test\", \"c.test\"]\n".to_owned(),
        ),
        (
            "add an argument the target has",
            TARGET,
            (Add, target(), "args"),
            &["--add-dir", "/b"],
            WriteAction::Set,
            TARGET.replace("\"/a\"]", "\"/a\", \"--add-dir\", \"/b\"]"),
        ),
        (
            "remove one of two",
            "[policy]\nallow-hosts = [\"a.test\", \"c.test\"]\n",
            (Remove, Scope::Root, "policy.allow-hosts"),
            &["a.test"],
            WriteAction::Set,
            "[policy]\nallow-hosts = [\"c.test\"]\n".to_owned(),
        ),
        (
            "remove the last",
            "[policy]\nallow-hosts = [\"c.test\"]\n",
            (Remove, Scope::Root, "policy.allow-hosts"),
            &["c.test"],
            WriteAction::Unset,
            String::new(),
        ),
        (
            "remove a value not there",
            "[policy]\nallow-hosts = [\"c.test\"]\n",
            (Remove, Scope::Root, "policy.allow-hosts"),
            &["d.test"],
            WriteAction::Unchanged,
            "[policy]\nallow-hosts = [\"c.test\"]\n".to_owned(),
        ),
        (
            "remove from a list not there",
            "",
            (Remove, Scope::Root, "policy.allow-hosts"),
            &["d.test"],
            WriteAction::Unchanged,
            String::new(),
        ),
        (
            "add a source to an agent's empty list",
            concat!(
                "[agents.\"ghcr.io/acme/notifier\"]\n",
                "skill-sources = []\n"
            ),
            (Add, agent(), "skill-sources"),
            &["pandra"],
            WriteAction::Set,
            format!("{agent_table}skill-sources = [\"pandra\"]\n"),
        ),
        (
            "remove the last source of [defaults]",
            "[defaults]\ninstruction-sources = [\"pandra\"]\n",
            (Remove, Scope::Root, "defaults.instruction-sources"),
            &["pandra"],
            WriteAction::Unset,
            String::new(),
        ),
        (
            "remove from what an agent inherits",
            "[defaults]\nskill-sources = [\"pandra\"]\n",
            (Remove, agent(), "skill-sources"),
            &["pandra"],
            WriteAction::Set,
            format!(
                "[defaults]\nskill-sources = [\"pandra\"]\n\n{agent_table}skill-sources = []\n"
            ),
        ),
        (
            "remove from an empty [defaults] list",
            "[defaults]\nskill-sources = []\n",
            (Remove, agent(), "skill-sources"),
            &["pandra"],
            WriteAction::Unchanged,
            "[defaults]\nskill-sources = []\n".to_owned(),
        ),
        (
            "remove for an agent with nothing to inherit",
            "",
            (Remove, agent(), "skill-sources"),
            &["pandra"],
            WriteAction::Unchanged,
            String::new(),
        ),
        (
            "remove an agent's last source",
            concat!(
                "[agents.\"ghcr.io/acme/notifier\"]\n",
                "skill-sources = [\"pandra\"]\n"
            ),
            (Remove, agent(), "skill-sources"),
            &["pandra"],
            WriteAction::Set,
            format!("{agent_table}skill-sources = []\n"),
        ),
        (
            "remove from [defaults] without the key",
            "",
            (Remove, Scope::Root, "defaults.skill-sources"),
            &["pandra"],
            WriteAction::Unchanged,
            String::new(),
        ),
        (
            "add to what an agent inherits",
            "[defaults]\nskill-sources = [\"pandra\"]\n",
            (Add, agent(), "skill-sources"),
            &["home"],
            WriteAction::Set,
            format!(
                "[defaults]\nskill-sources = [\"pandra\"]\n\n{agent_table}skill-sources = [\"pandra\", \"home\"]\n"
            ),
        ),
        (
            "add what an agent inherits",
            "[defaults]\nskill-sources = [\"pandra\"]\n",
            (Add, agent(), "skill-sources"),
            &["pandra"],
            WriteAction::Unchanged,
            "[defaults]\nskill-sources = [\"pandra\"]\n".to_owned(),
        ),
        (
            "remove an agent's last preload",
            concat!(
                "[agents.\"ghcr.io/acme/notifier\"]\n",
                "preload-skills = [\"review\"]\n"
            ),
            (Remove, agent(), "preload-skills"),
            &["review"],
            WriteAction::Set,
            format!("{agent_table}preload-skills = []\n"),
        ),
        (
            "remove from the preloads an agent inherits",
            "[defaults]\npreload-skills = [\"review\"]\n",
            (Remove, agent(), "preload-skills"),
            &["review"],
            WriteAction::Set,
            format!(
                "[defaults]\npreload-skills = [\"review\"]\n\n{agent_table}preload-skills = []\n"
            ),
        ),
        (
            "add to the preloads an agent inherits",
            "[defaults]\npreload-skills = [\"review\"]\n",
            (Add, agent(), "preload-skills"),
            &["acme:simplify"],
            WriteAction::Set,
            format!(
                "[defaults]\npreload-skills = [\"review\"]\n\n{agent_table}preload-skills = [\"review\", \"acme:simplify\"]\n"
            ),
        ),
    ];
    for (name, before, request, values, action, after) in rows {
        let setup = Setup::new(before);
        setup.hold(&[notifier_identity()]);

        let document = change(&setup.cx(), request, values).expect(name);

        assert_eq!(document.action, action, "{name}");
        assert_eq!(setup.text(), after, "{name}");
    }
}

/// A value the key's rule refuses, and a key that holds no list, change nothing; a removal's
/// values are checked as an addition's.
#[test]
#[expect(clippy::too_many_lines, reason = "one table of rows")]
fn refusals_write_nothing() {
    use Change::{Add, Remove};
    let rows: Vec<RefusedRow<'_>> = vec![
        (
            "a broad wildcard",
            "",
            (Add, Scope::Root, "policy.allow-hosts"),
            &["*.com"],
            (
                ErrorCode::ConfigurationInvalid,
                Some(IssueCode::ValueInvalid),
            ),
        ),
        (
            "a token's host with a port",
            "[secrets.gh]\nenv = \"V\"\n\n[vm]\ntokens = { github = { secret = \"gh\", hosts = [\"github.com\"] } }\n",
            (Add, Scope::Root, "vm.tokens.github.hosts"),
            &["github.com:8443"],
            (
                ErrorCode::ConfigurationInvalid,
                Some(IssueCode::ValueInvalid),
            ),
        ),
        (
            "port 0",
            "",
            (Add, Scope::Root, "vm.ports"),
            &["0"],
            (
                ErrorCode::ConfigurationInvalid,
                Some(IssueCode::ValueInvalid),
            ),
        ),
        (
            "a feature the harness lacks",
            TARGET,
            (Add, target(), "harness-features"),
            &["telepathy"],
            (
                ErrorCode::ConfigurationInvalid,
                Some(IssueCode::ValueInvalid),
            ),
        ),
        (
            "a misspelled source",
            "",
            (Add, agent(), "skill-sources"),
            &["pandras"],
            (
                ErrorCode::ConfigurationInvalid,
                Some(IssueCode::ValueInvalid),
            ),
        ),
        (
            "the removal of a misspelled source",
            "",
            (Remove, agent(), "skill-sources"),
            &["pandras"],
            (
                ErrorCode::ConfigurationInvalid,
                Some(IssueCode::ValueInvalid),
            ),
        ),
        (
            "the removal of none",
            "",
            (Remove, Scope::Root, "defaults.skill-sources"),
            &["none"],
            (
                ErrorCode::ConfigurationInvalid,
                Some(IssueCode::ValueInvalid),
            ),
        ),
        (
            "a preload with two namespaces",
            "",
            (Add, agent(), "preload-skills"),
            &["a:b:c"],
            (
                ErrorCode::ConfigurationInvalid,
                Some(IssueCode::ValueInvalid),
            ),
        ),
        (
            "the removal of a feature the harness lacks",
            TARGET,
            (Remove, target(), "harness-features"),
            &["telepathy"],
            (
                ErrorCode::ConfigurationInvalid,
                Some(IssueCode::ValueInvalid),
            ),
        ),
        (
            "the removal of an argument the adapter owns",
            TARGET,
            (Remove, target(), "args"),
            &["--model"],
            (
                ErrorCode::ConfigurationInvalid,
                Some(IssueCode::ValueInvalid),
            ),
        ),
        (
            "the removal of a broad wildcard",
            "[policy]\nallow-hosts = [\"a.test\"]\n",
            (Remove, Scope::Root, "policy.allow-hosts"),
            &["*.com"],
            (
                ErrorCode::ConfigurationInvalid,
                Some(IssueCode::ValueInvalid),
            ),
        ),
        (
            "an agent's list that holds a number",
            concat!(
                "[agents.\"ghcr.io/acme/notifier\"]\n",
                "skill-sources = [1]\n"
            ),
            (Add, agent(), "skill-sources"),
            &["pandra"],
            (ErrorCode::ConfigurationInvalid, None),
        ),
        (
            "a target's args that hold a number",
            "[targets.work]\nharness = \"claude-code\"\nargs = [1]\n",
            (Add, target(), "args"),
            &["/b"],
            (ErrorCode::ConfigurationInvalid, None),
        ),
        (
            "a key of one value",
            "",
            (Add, Scope::Root, "defaults.permission-mode"),
            &["auto"],
            (ErrorCode::UsageError, None),
        ),
        (
            "a harness setting",
            "",
            (Add, Scope::Root, "harnesses.claude-code.settings.x"),
            &["a"],
            (ErrorCode::UsageError, None),
        ),
        (
            "a replacement's arguments",
            "",
            (Add, Scope::Root, "mcp.x.args"),
            &["a"],
            (ErrorCode::UsageError, None),
        ),
        (
            "an unknown key",
            "",
            (Add, Scope::Root, "policy.allow-host"),
            &["a.test"],
            (ErrorCode::UsageError, Some(IssueCode::KeyUnknown)),
        ),
        (
            "a server record",
            "",
            (Add, Scope::Root, "allowed-servers"),
            &["a"],
            (ErrorCode::UsageError, None),
        ),
    ];
    for (name, before, request, values, (code, issue)) in rows {
        let setup = Setup::new(before);
        setup.hold(&[notifier_identity()]);

        let error = change(&setup.cx(), request, values)
            .expect_err(name)
            .to_error_object();

        assert_eq!(
            (error.code, error.issues.first().map(|issue| issue.code)),
            (code, issue),
            "{name}: {}",
            error.message
        );
        assert_eq!(setup.text(), before, "{name}");
    }
}

/// The steps of the usage errors: `config set` for a key of one value, with the request's scope,
/// and `config set` with a whole list for a harness setting.
#[test]
fn a_key_that_holds_no_list_names_config_set() {
    let setup = Setup::new("");
    setup.hold(&[notifier_identity()]);
    let cx = setup.cx();
    let rows: [(&str, Key<'_>, &[&str], &str); 3] = [
        (
            "a root key",
            (Scope::Root, "defaults.permission-mode"),
            &["auto"],
            "pandra config set defaults.permission-mode auto",
        ),
        (
            "an agent's key",
            (agent(), "target"),
            &["-w"],
            "pandra config set --agent ghcr.io/acme/notifier target -- -w",
        ),
        (
            "a harness setting",
            (Scope::Root, "harnesses.claude-code.settings.x"),
            &["a"],
            "pandra config set harnesses.claude-code.settings.x '[...]'",
        ),
    ];
    for (name, (scope, key), values, step) in rows {
        let error = change(&cx, (Change::Add, scope, key), values)
            .expect_err(name)
            .to_error_object();

        let steps: Vec<String> = error
            .remediation
            .iter()
            .map(|step| step.command.clone().unwrap_or_default())
            .collect();
        assert!(
            steps.iter().any(|command| command.ends_with(step)),
            "{name}: {steps:?}"
        );
    }
}

/// A row of `a_tokens_table_names_its_hosts`: its name, the file before, the change, the values,
/// and the step's command and `needs_user`.
type HostsRow<'a> = (
    &'a str,
    &'a str,
    Change,
    &'a [&'a str],
    Option<(&'a str, bool)>,
);

/// `config add` or `config remove` on a token's table itself names the same change of its
/// `hosts`, or for an addition to a table the file does not have the `config set` of the whole
/// table, and for a removal of every host the `config unset` of the token; a value that is no
/// token's host gets no step.
#[test]
fn a_tokens_table_names_its_hosts() {
    use Change::{Add, Remove};
    let bare = "[secrets.gh]\nenv = \"V\"\n";
    let token = "[secrets.gh]\nenv = \"V\"\n\n[vm.tokens.github]\nsecret = \"gh\"\nhosts = [\"github.com\"]\n";
    let rows: [HostsRow<'_>; 6] = [
        (
            "an addition to a table the file lacks",
            bare,
            Add,
            &["a.test", "b.test"],
            Some((
                r#"pandra config set vm.tokens.github '{ secret = "SECRET", hosts = ["a.test", "b.test"] }'"#,
                true,
            )),
        ),
        (
            "an addition to the file's table",
            token,
            Add,
            &["a.test", "b.test"],
            Some((
                "pandra config add vm.tokens.github.hosts a.test b.test",
                false,
            )),
        ),
        (
            "a removal",
            bare,
            Remove,
            &["a.test"],
            Some(("pandra config remove vm.tokens.github.hosts a.test", false)),
        ),
        (
            "a removal of every host the table has",
            token,
            Remove,
            &["github.com"],
            Some(("pandra config unset vm.tokens.github", false)),
        ),
        ("a value with a port", bare, Add, &["a.test:443"], None),
        (
            "a table whose hosts are no list",
            "[secrets.gh]\nenv = \"V\"\n\n[vm.tokens.github]\nsecret = \"gh\"\nhosts = \"a.test\"\n",
            Add,
            &["b.test"],
            None,
        ),
    ];
    for (row, before, verb, values, step) in rows {
        let setup = Setup::new(before);

        let error = change(&setup.cx(), (verb, Scope::Root, "vm.tokens.github"), values)
            .expect_err(row)
            .to_error_object();

        assert_eq!(error.code, ErrorCode::UsageError, "{row}");
        let steps: Vec<(&str, bool)> = error
            .remediation
            .iter()
            .map(|step| (step.command.as_deref().unwrap_or_default(), step.needs_user))
            .collect();
        assert_eq!(steps, Vec::from_iter(step), "{row}");
        assert_eq!(setup.text(), before, "{row}");
    }
}

/// `config set` of plain text on a list key is refused with the `config add` step of the same
/// scope, key, and text when the list takes the text; text it does not take gets no step.
#[test]
fn config_set_of_one_value_names_config_add() {
    let setup = Setup::new(TARGET);
    setup.hold(&[notifier_identity()]);
    let cx = setup.cx();
    let rows: [(&str, Key<'_>, &str, Option<&str>); 5] = [
        (
            "a destination",
            (Scope::Root, "policy.allow-hosts"),
            "example.com",
            Some("pandra config add policy.allow-hosts example.com"),
        ),
        (
            "a target's argument",
            (target(), "args"),
            "/b",
            Some("pandra config add --target work args /b"),
        ),
        (
            "an argument that starts with -",
            (target(), "args"),
            "--add-dir",
            Some("pandra config add --target work args -- --add-dir"),
        ),
        (
            "an agent's source",
            (agent(), "skill-sources"),
            "pandra",
            Some("pandra config add --agent ghcr.io/acme/notifier skill-sources pandra"),
        ),
        (
            "a source the list does not take",
            (agent(), "skill-sources"),
            "nope",
            None,
        ),
    ];
    for (name, (scope, key), text, step) in rows {
        let error = block_on(config_set(
            &cx,
            SetRequest {
                scope,
                key: key.to_owned(),
                value: SetValue::Text(text.to_owned()),
            },
        ))
        .expect_err(name)
        .to_error_object();

        assert_eq!(error.code, ErrorCode::ConfigurationInvalid, "{name}");
        let steps: Vec<String> = error
            .remediation
            .iter()
            .filter_map(|step| step.command.clone())
            .collect();
        match step {
            Some(step) => assert!(
                steps.len() == 1 && steps[0].ends_with(step),
                "{name}: {steps:?}"
            ),
            None => assert_eq!(steps, Vec::<String>::new(), "{name}"),
        }
        assert_eq!(setup.text(), TARGET, "{name}");
    }
}

/// `config set` with a whole TOML list on `policy.allow-hosts` writes it.
#[test]
fn config_set_takes_a_whole_destination_list() {
    let setup = Setup::new("");
    block_on(config_set(
        &setup.cx(),
        SetRequest {
            scope: Scope::Root,
            key: "policy.allow-hosts".to_owned(),
            value: SetValue::Text(r#"["a.test", "b.test:8443"]"#.to_owned()),
        },
    ))
    .expect("the list");

    assert_eq!(
        setup.text(),
        "[policy]\nallow-hosts = [\"a.test\", \"b.test:8443\"]\n"
    );
}
