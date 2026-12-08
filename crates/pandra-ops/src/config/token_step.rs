//! The steps for tokens' tables that lack a required key: the `config set` of each whole table,
//! since a key set alone cannot create a table that needs two.

use pandra_config::{
    ConfigEditor, ConfigIssue, ConfigProblem, KeyPath, ProblemKind, Rule, token_env_reserved,
};
use pandra_protocol::{ErrorCode, HarnessRules, SecretName};
use toml_edit::{Array, InlineTable, Value};

use crate::config::secret::define_secret_step;
use crate::harness::registry::harness_rules;
use crate::remedy::config_command;
use crate::{Context, OpError, Remediation};

/// The required keys of a token's table.
const REQUIRED: [&str; 2] = ["secret", "hosts"];

/// `error` with the steps that set tokens' whole tables, when `error` refuses the file and every
/// problem of the file is in a token's table that lacks a required key: otherwise the steps'
/// writes would be refused too. A table the file already holds without a key comes first, since
/// the file must be valid before another write is saved; two such tables, or one that names a
/// secret the file does not define, are fixed in `config edit`, since no single write is saved
/// first. The file is validated
/// again here, only on this path, to read the problem's rules.
pub(crate) fn with_token_steps(cx: &Context, editor: &ConfigEditor, error: OpError) -> OpError {
    if error.code() != ErrorCode::ConfigurationInvalid {
        return error;
    }
    let Err(ConfigProblem {
        kind: ProblemKind::Invalid(issues),
        ..
    }) = editor.validate()
    else {
        return error;
    };
    let mut tables = incomplete_tokens(&issues);
    if !issues
        .iter()
        .all(|issue| tables.iter().any(|table| under(&issue.key, table)))
    {
        return error;
    }
    let on_disk = match editor.validate_original() {
        Err(ConfigProblem {
            kind: ProblemKind::Invalid(before),
            ..
        }) => incomplete_tokens(&before),
        _ => Vec::new(),
    };
    let edit = || Remediation {
        command: config_command(cx, ["edit"]),
        needs_user: true,
        description:
            "give each token its required keys, and define the secrets they name, in the file"
                .to_owned(),
    };
    if on_disk.len() > 1 {
        return error.with_remediation(edit());
    }
    tables.sort_by_key(|table| !on_disk.contains(table));
    let rules = harness_rules();
    let mut steps: Vec<Remediation> = Vec::new();
    for table in &tables {
        let table_steps = table_steps(cx, editor, (&issues, &rules), table);
        // A secret's step is not saved while the file holds this table without a required key,
        // and this table's step is not saved before the secret is defined.
        if on_disk.contains(table) && table_steps.len() > 1 {
            return error.with_remediation(edit());
        }
        for step in table_steps {
            if !steps.contains(&step) {
                steps.push(step);
            }
        }
    }
    error.with_remediations(steps)
}

/// The tables of the tokens that `issues` say lack a required key, each once, in order.
fn incomplete_tokens(issues: &[ConfigIssue]) -> Vec<KeyPath> {
    let mut tables: Vec<KeyPath> = Vec::new();
    for issue in issues.iter().filter(|issue| issue.rule == Rule::MissingKey) {
        if let Some(table) = incomplete_token(&issue.key)
            && !tables.contains(&table)
        {
            tables.push(table);
        }
    }
    tables
}

/// The step that sets `table` whole, after the step that defines its secret when the file does not
/// define it. The step keeps the values of the table that break no rule (`issues`), with a
/// placeholder for a required key it lacks; an `env` that breaks a rule, the adapters' `rules`
/// included, is left out.
fn table_steps(
    cx: &Context,
    editor: &ConfigEditor,
    (issues, rules): (&[ConfigIssue], &[HarnessRules]),
    table: &KeyPath,
) -> Vec<Remediation> {
    let held = |name: &str| {
        let key = table.join(&KeyPath::new([name]));
        if issues.iter().any(|issue| under(&issue.key, &key)) {
            return None;
        }
        editor.get(&key).and_then(|item| item.as_value()).cloned()
    };
    let secret = held("secret");
    // The reader checks a token's secret and its variable only once the table is whole, so the
    // step's write would still be refused for them.
    let undefined = secret
        .as_ref()
        .and_then(Value::as_str)
        .filter(|name| editor.get(&KeyPath::new(["secrets", name])).is_none())
        .and_then(|name| SecretName::try_new(name).ok());
    let env = held("env").filter(|env| {
        env.as_str()
            .is_some_and(|name| token_env_reserved(name, rules).is_none())
    });
    let mut whole = InlineTable::new();
    whole.insert("secret", secret.unwrap_or_else(|| Value::from("SECRET")));
    whole.insert(
        "hosts",
        held("hosts").unwrap_or_else(|| Value::Array(Array::from_iter(["HOST"]))),
    );
    if let Some(env) = env {
        whole.insert("env", env);
    }
    whole.fmt();
    let set = Remediation {
        command: config_command(cx, ["set".to_owned(), table.to_string(), whole.to_string()]),
        needs_user: true,
        description: "create the token's table with every required key".to_owned(),
    };
    undefined
        .iter()
        .map(|name| define_secret_step(cx, name))
        .chain([set])
        .collect()
}

/// The token's table of `key`, `vm.tokens.NAME.FIELD` in `[vm]` or in an agent's table, when
/// FIELD is a required key.
fn incomplete_token(key: &str) -> Option<KeyPath> {
    let key = KeyPath::parse(key).ok()?;
    let (field, table) = key.segments().split_last()?;
    let in_vm = matches!(table, [vm, tokens, _] | [_, _, vm, tokens, _]
        if vm == "vm" && tokens == "tokens");
    (in_vm && REQUIRED.contains(&field.as_str())).then(|| KeyPath::new(table))
}

/// Whether the issue's `key` is `table` or under it.
fn under(key: &str, table: &KeyPath) -> bool {
    KeyPath::parse(key).is_ok_and(|key| key.segments().starts_with(table.segments()))
}
