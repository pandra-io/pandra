//! Reading the configuration for a command, and the issues of a file that breaks a rule: one
//! text per rule, as runs, `agent list`, and the writers show them.

use std::path::Path;

use pandra_config::{
    ConfigEditor, ConfigIssue, ConfigProblem, ConfigRead, Configuration, KeyPath, ProblemKind,
    Rule, check_rules, read,
};
use pandra_package::{Escaped, Untrusted};
use pandra_protocol::{ErrorCode, HarnessFeature, HarnessKind, Issue, IssueCode};
use serde_json::{Map, Value, json};

use super::secret_keychain::foreign_item_step;
use super::users::Reference;
use super::write::trial;
use crate::error::Remediation;
use crate::harness::{credential_method, harness_defaults, harness_rules};
use crate::remedy::config_command;
use crate::store::problem_reason;
use crate::{Context, OpError};

/// Reads the configuration for a command that only reads.
///
/// # Errors
///
/// `configuration_not_found` for a missing named file, `configuration_invalid` with one issue per
/// problem for a file that cannot be used, and `io_error` when reading fails.
pub(crate) fn load(cx: &Context) -> Result<ConfigRead, OpError> {
    match load_lenient(cx)? {
        ConfigRead::Unreadable(problem) => Err(problem_error(cx, &problem)),
        read => Ok(read),
    }
}

/// Reads the configuration for a command that writes it: [`load`], with a named file that does
/// not exist read as [`ConfigRead::Missing`], since the write creates it.
///
/// # Errors
///
/// As [`load`], except `configuration_not_found`.
pub(crate) fn load_for_write(cx: &Context) -> Result<ConfigRead, OpError> {
    match load(cx) {
        Err(error) if error.code() == ErrorCode::ConfigurationNotFound => Ok(ConfigRead::Missing),
        read => read,
    }
}

/// Reads the configuration as [`load`] does, but returns a file that cannot be used, so that
/// `agent list` and `build` report it instead of failing.
///
/// # Errors
///
/// `configuration_not_found` for a missing named file, and `io_error` when reading fails.
pub(crate) fn load_lenient(cx: &Context) -> Result<ConfigRead, OpError> {
    Ok(read(cx.config_source(), cx.dirs().home())?)
}

/// The issue of a configuration that breaks a rule of a harness adapter (reserved names,
/// settings keys, features, owned arguments), shaped as [`configuration_blocker`]'s for a file that
/// cannot be used.
pub(crate) fn rules_blocker(cx: &Context, config: &Configuration) -> Option<Issue> {
    broken_rules(cx, config).map(|problem| unusable_blocker(&problem))
}

/// The problem of a configuration whose values break the adapters' rules, as a file that cannot be
/// used, or none.
pub(crate) fn broken_rules(cx: &Context, config: &Configuration) -> Option<ConfigProblem> {
    let issues = rule_issues(cx, config);
    (!issues.is_empty()).then(|| ConfigProblem {
        path: config.path().to_owned(),
        kind: ProblemKind::Invalid(issues),
    })
}

/// The issues the adapters' rules find in `config`, with each harness's default model read as a
/// run reads it.
pub(crate) fn rule_issues(cx: &Context, config: &Configuration) -> Vec<ConfigIssue> {
    let defaults = harness_defaults(cx.env_vars(), cx.dirs().home(), Some(config));
    check_rules(config, &harness_rules(), &defaults)
}

/// Refuses a configuration that holds a credential written as text, as [`load`] refuses a file
/// that cannot be used, with the steps that store it and refer to it by name, so that no command
/// that shows the file's values prints it.
///
/// # Errors
///
/// `configuration_invalid` naming each such credential, never its value.
pub(crate) fn refuse_literal_credentials(
    cx: &Context,
    config: &Configuration,
) -> Result<(), OpError> {
    // Only the credentials matter here, which no harness's default model changes.
    let issues: Vec<ConfigIssue> = check_rules(config, &harness_rules(), &[])
        .into_iter()
        .filter(|issue| issue.rule == Rule::LiteralCredential)
        .collect();
    if issues.is_empty() {
        return Ok(());
    }
    // The error carries each issue's steps, made for the file this command reads.
    Err(problem_error(
        cx,
        &ConfigProblem {
            path: config.path().to_owned(),
            kind: ProblemKind::Invalid(issues),
        },
    ))
}

/// [`rules_blocker`]'s issue with the steps that fix it: storing a credential written as text
/// and referring to it by name.
pub(crate) fn rules_problem(
    cx: &Context,
    config: &Configuration,
) -> Option<(Issue, Vec<Remediation>)> {
    let problem = broken_rules(cx, config)?;
    let steps = match &problem.kind {
        ProblemKind::Invalid(issues) => issues
            .iter()
            .flat_map(|issue| issue_steps(cx, issue))
            .collect(),
        _ => Vec::new(),
    };
    Some((unusable_blocker(&problem), steps))
}

/// The issue of a configuration that stops runs: `configuration_invalid` for a file that cannot
/// be used, or none.
pub(crate) fn configuration_blocker(read: &ConfigRead) -> Option<Issue> {
    match read {
        ConfigRead::Unreadable(problem) => Some(unusable_blocker(problem)),
        _ => None,
    }
}

/// [`configuration_blocker`]'s issue for `problem`.
fn unusable_blocker(problem: &ConfigProblem) -> Issue {
    let problems: Vec<Value> = problem_issues(problem, &[])
        .into_iter()
        .map(|issue| {
            let details = issue.details.unwrap_or(Value::Null);
            json!({
                "key": details.get("key").cloned().unwrap_or(Value::Null),
                "line": details.get("line").cloned().unwrap_or(Value::Null),
                "message": issue.message,
            })
        })
        .collect();
    Issue {
        code: IssueCode::ConfigurationInvalid,
        message: unusable_message(problem),
        details: Some(json!({
            "path": problem.path.to_string_lossy(),
            "problems": problems,
        })),
    }
}

/// `<file>: the configuration cannot be used (<N> problems)`, or the reason for a file that is
/// not TOML at all.
fn unusable_message(problem: &ConfigProblem) -> String {
    let path = Escaped(problem.path.display());
    match &problem.kind {
        // One problem is named, so the steps that follow say what they fix.
        ProblemKind::Invalid(issues) if let [issue] = issues.as_slice() => {
            format!("{path}:{}: {}", issue.line, issue_message(issue))
        }
        ProblemKind::Invalid(issues) => format!(
            "{path}: the configuration cannot be used ({} problems)",
            issues.len()
        ),
        kind => format!(
            "{path}: the configuration cannot be used ({})",
            problem_reason(kind)
        ),
    }
}

/// One issue per problem of the file, each message without its location. An issue at a key in
/// `written` cites no line ([`cited_line`]).
fn problem_issues(problem: &ConfigProblem, written: &[KeyPath]) -> Vec<Issue> {
    match &problem.kind {
        ProblemKind::Invalid(issues) => issues
            .iter()
            .map(|issue| {
                let line = cited_line(issue, written);
                Issue {
                    code: issue_code(&issue.rule),
                    message: issue_message(issue),
                    details: Some(issue_details(&problem.path, issue, line)),
                }
            })
            .collect(),
        kind => {
            let line = match kind {
                ProblemKind::NotToml { line } => Value::from(*line),
                _ => Value::Null,
            };
            vec![Issue {
                code: IssueCode::ConfigurationInvalid,
                message: unusable_message(problem),
                details: Some(json!({
                    "key": Value::Null,
                    "file": problem.path.to_string_lossy(),
                    "line": line,
                })),
            }]
        }
    }
}

/// A configuration that cannot be used is `configuration_invalid`, with one issue per problem and
/// no steps: without a context, a step could not name the file the command used. It serves the
/// errors that are no edit of the configuration, which `problem_error` gives steps.
impl From<ConfigProblem> for OpError {
    fn from(problem: ConfigProblem) -> Self {
        problem_error_on(None, &problem, &[])
    }
}

/// [`OpError::from`] a [`ConfigProblem`], with steps that change the configuration file this
/// command reads (`--config-file` when it named one).
pub(crate) fn problem_error(cx: &Context, problem: &ConfigProblem) -> OpError {
    refused_write(cx, problem, &[])
}

/// The error of a write refused for `problem`, as [`problem_error`] gives it, except that an issue
/// at a key in `written`, which the refused document holds and the file does not, names no line.
pub(crate) fn refused_write(cx: &Context, problem: &ConfigProblem, written: &[KeyPath]) -> OpError {
    problem_error_on(Some(cx), problem, written)
}

/// Refuses the removal of `kind` `name` while `references`, each key and its line in `config`, still
/// use it: `configuration_invalid` naming each reference with its line, with the removal with
/// `--force` as its step when a trial of `remove_forced` on `editor`, which `config` was read from,
/// would be saved. The refusal leaves the trial's changes in `editor`, which no caller saves.
pub(crate) fn refuse_still_used<T>(
    cx: &Context,
    editor: &mut ConfigEditor,
    config: &Configuration,
    kind: &'static str,
    name: &str,
    references: &[Reference<'_>],
    remove_forced: impl FnOnce(&mut ConfigEditor) -> Result<T, OpError>,
) -> Result<(), OpError> {
    if references.is_empty() {
        return Ok(());
    }
    let forced = trial(cx, editor, remove_forced);
    let path = config.path();
    let issues: Vec<Issue> = references
        .iter()
        .map(|reference| {
            let line = reference.line;
            let issue = ConfigIssue {
                key: reference.key().to_string(),
                line,
                rule: Rule::InUse {
                    kind,
                    name: name.to_owned(),
                },
            };
            Issue {
                code: issue_code(&issue.rule),
                message: located(path, Some(line), &issue_message(&issue)),
                details: Some(issue_details(path, &issue, Some(line))),
            }
        })
        .collect();
    Err(OpError::new(
        ErrorCode::ConfigurationInvalid,
        format!(
            "{kind} \"{}\" is still used, so it was not removed",
            Untrusted(name)
        ),
    )
    .with_issues(issues)
    .with_remediations(forced.ok().map(|()| force_step(cx, kind, name))))
}

/// The step that removes `kind` `name` with every key that names it: `config KIND remove NAME
/// --force`, on the file the command used.
pub(crate) fn force_step(cx: &Context, kind: &str, name: &str) -> Remediation {
    Remediation {
        command: config_command(cx, [kind, "remove", name, "--force"]),
        needs_user: true,
        description: "remove it and every key that names it".to_owned(),
    }
}

/// The line `issue` cites: none when its key, or for a missing key its table, is in `written`,
/// under one, or holds one, since the refused document is never saved.
fn cited_line(issue: &ConfigIssue, written: &[KeyPath]) -> Option<u32> {
    let Ok(key) = KeyPath::parse(&issue.key) else {
        return Some(issue.line);
    };
    let mut key = key.segments();
    // A missing key is cited at its table's line, and the table may be one the write made.
    if issue.rule == Rule::MissingKey {
        key = &key[..key.len().saturating_sub(1)];
    }
    let rewritten = written.iter().any(|other| {
        let other = other.segments();
        key.starts_with(other) || other.starts_with(key)
    });
    (!rewritten).then_some(issue.line)
}

/// `<file name>:<line>: ` before `message`, or `message` alone without a line.
pub(super) fn located(path: &Path, line: Option<u32>, message: &str) -> String {
    match line {
        Some(line) => {
            let name = path.file_name().unwrap_or(path.as_os_str());
            format!("{}:{line}: {message}", Escaped(name.to_string_lossy()))
        }
        None => message.to_owned(),
    }
}

/// The issues of `problem`, each message after its file and line when it cites one.
fn located_issues(problem: &ConfigProblem, written: &[KeyPath]) -> Vec<Issue> {
    let mut issues = problem_issues(problem, written);
    if let ProblemKind::Invalid(config_issues) = &problem.kind {
        for (issue, config_issue) in issues.iter_mut().zip(config_issues) {
            issue.message = located(
                &problem.path,
                cited_line(config_issue, written),
                &issue.message,
            );
        }
    }
    issues
}

/// The error of `problem`, with steps for `cx`'s file when there is a context, and none without.
fn problem_error_on(cx: Option<&Context>, problem: &ConfigProblem, written: &[KeyPath]) -> OpError {
    let issues = located_issues(problem, written);
    // One problem is the message, with the file and line that the issue list would show.
    let message = match (&problem.kind, issues.as_slice()) {
        (_, [only]) => only.message.clone(),
        _ => unusable_message(problem),
    };
    let mut error = OpError::new(ErrorCode::ConfigurationInvalid, message);
    if let (ProblemKind::Invalid(config_issues), Some(cx)) = (&problem.kind, cx) {
        // A key the write wrote is refused with a message that already lists what the harness
        // takes; removing it is no step, since the file does not have it.
        let removable = |issue: &&ConfigIssue| {
            !matches!(
                issue.rule,
                Rule::FeatureUnknown { .. } | Rule::ArgsOverlap { .. }
            ) || cited_line(issue, written).is_some()
        };
        // Each step once: one issue per unknown feature gives the same unset.
        let mut steps: Vec<Remediation> = Vec::new();
        for step in config_issues
            .iter()
            .filter(removable)
            .flat_map(|issue| issue_steps(cx, issue))
        {
            if !steps.contains(&step) {
                steps.push(step);
            }
        }
        error = steps.into_iter().fold(error, OpError::with_remediation);
    }
    error.with_issues(issues)
}

/// Each problem of a file that cannot be used, with the steps that fix it, as a dry run lists
/// them: the run's error has the same issues and steps.
pub(crate) fn problem_list(
    cx: &Context,
    problem: &ConfigProblem,
) -> Vec<(Issue, Vec<Remediation>)> {
    let issues = located_issues(problem, &[]);
    let ProblemKind::Invalid(config_issues) = &problem.kind else {
        return issues
            .into_iter()
            .map(|issue| (issue, Vec::new()))
            .collect();
    };
    issues
        .into_iter()
        .zip(config_issues)
        .map(|(issue, config_issue)| (issue, issue_steps(cx, config_issue)))
        .collect()
}

/// The steps that fix `issue`: storing a credential written as text, setting a gateway's URL, or
/// giving a target a model; on `cx`'s file.
fn issue_steps(cx: &Context, issue: &ConfigIssue) -> Vec<Remediation> {
    match &issue.rule {
        Rule::LiteralCredential => literal_credential_steps(cx, &issue.key),
        // The URL's key is the token's sibling; credential variable names hold no dot.
        Rule::GatewayBaseUrlMissing { variable } => issue
            .key
            .rsplit_once('.')
            .map(|(env, _)| {
                config_set(
                    cx,
                    format!("{env}.{variable}"),
                    "URL",
                    "set the gateway's URL".to_owned(),
                )
            })
            .into_iter()
            .collect(),
        Rule::ModelRequired { .. } => vec![config_set(
            cx,
            format!("{}.model", issue.key),
            "MODEL",
            "give the target a model".to_owned(),
        )],
        Rule::FeatureUnknown { .. } => {
            unset_target_key(cx, &issue.key, "remove the target's harness features")
        }
        Rule::ArgsOverlap { .. } => {
            unset_target_key(cx, &issue.key, "remove the target's arguments")
        }
        Rule::ForeignKeychainItem { service, account } => {
            vec![foreign_item_step(service, account)]
        }
        _ => Vec::new(),
    }
}

/// `config unset --target NAME FIELD` for an issue at `key`, `targets.NAME.FIELD`.
fn unset_target_key(cx: &Context, key: &str, description: &str) -> Vec<Remediation> {
    let Ok(path) = KeyPath::parse(key) else {
        return Vec::new();
    };
    // The rules put both issues at `targets.NAME.FIELD`.
    let [_, name, field] = path.segments() else {
        return Vec::new();
    };
    vec![Remediation {
        command: config_command(cx, ["unset", "--target", name.as_str(), field.as_str()]),
        needs_user: false,
        description: description.to_owned(),
    }]
}

/// The steps that make `provider` the default provider of `harness`, under its settings keys
/// `keys`, with a default model of that provider.
pub(crate) fn default_model_steps(
    cx: &Context,
    harness: HarnessKind,
    provider: &str,
    (provider_key, model_key): (&str, &str),
) -> [Remediation; 2] {
    let settings = format!("harnesses.{harness}.settings");
    [
        config_set(
            cx,
            format!("{settings}.{provider_key}"),
            provider,
            format!(
                "make {} {harness}'s default provider (1 of 2)",
                Untrusted(provider)
            ),
        ),
        config_set(
            cx,
            format!("{settings}.{model_key}"),
            "MODEL",
            format!("set {harness}'s default model of that provider (2 of 2)"),
        ),
    ]
}

/// The user's step `pandra config set <key> <value>`.
fn config_set(cx: &Context, key: String, value: &str, description: String) -> Remediation {
    Remediation {
        command: config_command(cx, ["set".to_owned(), key, value.to_owned()]),
        needs_user: true,
        description,
    }
}

/// The steps that store a credential written as text and refer to it by name, for the key
/// `targets.<target>.env.<VAR>`.
fn literal_credential_steps(cx: &Context, key: &str) -> Vec<Remediation> {
    let Ok(path) = KeyPath::parse(key) else {
        return Vec::new();
    };
    let [_, target, _, variable] = path.segments() else {
        return Vec::new();
    };
    let Some(method) = credential_method(variable) else {
        return Vec::new();
    };
    let secret = format!("{target}-key");
    vec![
        Remediation {
            command: config_command(
                cx,
                ["secret", "set", &secret, "--keychain"].map(str::to_owned),
            ),
            needs_user: true,
            description: "store it".to_owned(),
        },
        Remediation {
            command: config_command(
                cx,
                [
                    "target".to_owned(),
                    "set".to_owned(),
                    target.clone(),
                    "--login".to_owned(),
                    method.method.as_str().to_owned(),
                    "--secret".to_owned(),
                    secret,
                ],
            ),
            needs_user: false,
            description: "use it".to_owned(),
        },
    ]
}

/// The issue code of a rule.
pub(crate) fn issue_code(rule: &Rule) -> IssueCode {
    match rule {
        Rule::UnknownKey => IssueCode::KeyUnknown,
        Rule::MissingKey => IssueCode::KeyMissing,
        Rule::ReservedEnvName { .. } => IssueCode::EnvReserved,
        Rule::FeatureUnknown { .. } => IssueCode::HarnessFeaturesUnsupported,
        Rule::ArgsOverlap { .. } => IssueCode::HarnessArgsOverlap,
        _ => IssueCode::ValueInvalid,
    }
}

/// The details of an issue: the key, the file, the `line` it cites (`null` for none), and the
/// rule's own fields.
fn issue_details(path: &Path, issue: &ConfigIssue, line: Option<u32>) -> Value {
    let mut details = Map::new();
    details.insert("key".into(), issue.key.clone().into());
    details.insert("file".into(), path.to_string_lossy().into_owned().into());
    details.insert("line".into(), line.into());
    let extra = match &issue.rule {
        Rule::Shape { expected } | Rule::InvalidValue { expected } => {
            json!({ "expected": expected })
        }
        Rule::Unparsed { what, reason } => json!({ "expected": what, "reason": reason }),
        Rule::UndefinedReference { kind, name } | Rule::InUse { kind, name } => {
            json!({ "kind": kind, "name": name })
        }
        Rule::ReservedEnvName { why } => json!({ "why": why }),
        Rule::SettingsReserved {
            reason,
            alternative,
        } => json!({ "reason": reason, "alternative": alternative }),
        Rule::FeatureUnknown {
            harness,
            feature,
            supported,
        } => json!({
            "harness": harness.as_str(),
            "feature": feature,
            "supported": supported
                .iter()
                .map(|known| json!({ "name": known.name, "description": known.description }))
                .collect::<Vec<_>>(),
        }),
        Rule::ArgsOverlap { overlaps } => json!({ "overlaps": overlaps }),
        Rule::WorkspaceInRemote { server } => json!({ "server": server }),
        Rule::GatewayBaseUrlMissing { variable } => json!({ "variable": variable }),
        Rule::IdentityKey {
            key_to_write: Some(key_to_write),
        } => json!({ "key_to_write": key_to_write }),
        Rule::ModelRequired {
            harness,
            provider,
            credential,
            ..
        } => json!({ "harness": harness.as_str(), "provider": provider, "credential": credential }),
        Rule::UnknownKey
        | Rule::MissingKey
        | Rule::LiteralCredential
        | Rule::OneSource
        | Rule::OneCredential
        | Rule::ForeignKeychainItem { .. }
        | Rule::IdentityKey { key_to_write: None } => json!({}),
    };
    if let Value::Object(extra) = extra {
        details.extend(extra);
    }
    Value::Object(details)
}

/// The text of an unknown harness feature, with the features `harness` has.
fn feature_unknown(harness: HarnessKind, feature: &str, supported: &[HarnessFeature]) -> String {
    let width = supported
        .iter()
        .map(|known| known.name.len())
        .max()
        .unwrap_or(0)
        + 3;
    let mut lines = vec![
        format!(
            "{harness} has no harness feature \"{}\"",
            Untrusted(feature)
        ),
        format!("  {harness} has:"),
    ];
    lines.extend(
        supported
            .iter()
            .map(|known| format!("    {:width$}{}", known.name, known.description)),
    );
    lines.join("\n")
}

/// The text of a configuration issue, as every command shows it.
pub(crate) fn issue_message(issue: &ConfigIssue) -> String {
    let key = shown_key(&issue.key);
    match &issue.rule {
        Rule::UnknownKey => match KeyPath::parse(&issue.key) {
            Ok(parsed) if parsed.segments().len() > 1 => {
                let (last, table) = parsed.segments().split_last().expect("two segments");
                format!(
                    "unknown key \"{}\" in [{}]",
                    Untrusted(last),
                    shown_key(&KeyPath::new(table.to_vec()).to_string())
                )
            }
            _ => format!("unknown key \"{key}\""),
        },
        Rule::MissingKey => format!("\"{key}\" is required"),
        Rule::Shape { expected } | Rule::InvalidValue { expected } => {
            format!("\"{key}\" must be {expected}")
        }
        Rule::Unparsed { what, reason } => format!("\"{key}\" holds an invalid {what}: {reason}"),
        Rule::UndefinedReference { kind, name } => format!(
            "\"{key}\" names {kind} \"{}\", which is not defined",
            Untrusted(name)
        ),
        // The error's message says that nothing was removed.
        Rule::InUse { kind, name } => format!("\"{key}\" names {kind} \"{}\"", Untrusted(name)),
        Rule::LiteralCredential => format!("{key} cannot hold a credential as text"),
        Rule::OneSource => "a logical secret has exactly one source".to_owned(),
        Rule::ForeignKeychainItem { service, .. } => format!(
            "\"{key}\" names a keychain item of service \"{}\"; Pandra reads only its own keychain items, under service \"pandra\"",
            Untrusted(service)
        ),
        Rule::OneCredential => {
            format!("{key} holds more than one credential; a target has one")
        }
        Rule::GatewayBaseUrlMissing { variable } => {
            format!("{key} is a gateway's token without the gateway's URL in {variable}")
        }
        Rule::WorkspaceInRemote { server } => format!(
            "MCP server \"{}\": ${{WORKSPACE}} cannot be used in a remote URL or header",
            Untrusted(server)
        ),
        Rule::ReservedEnvName { why } => format!("\"{key}\" is a reserved name: {why}"),
        Rule::ModelRequired {
            harness,
            provider,
            credential,
            keys,
        } => {
            let what = if *credential {
                "credential"
            } else {
                "provider"
            };
            // Making the provider the harness's default is another way to the same fix, so the
            // message names it rather than a step after the target's own model.
            match keys {
                Some((provider_key, model_key)) => format!(
                    "{harness} needs a model with a {what}; or make {} its default provider, setting harnesses.{harness}.settings.{provider_key} and .{model_key}",
                    Untrusted(provider)
                ),
                None => format!("{harness} needs a model with a {what}"),
            }
        }
        Rule::SettingsReserved {
            reason,
            alternative,
        } => match alternative {
            Some(alternative) => format!("{key} is reserved: {reason}; {alternative}"),
            None => format!("{key} is reserved: {reason}"),
        },
        Rule::FeatureUnknown {
            harness,
            feature,
            supported,
        } => feature_unknown(*harness, feature, supported),
        Rule::ArgsOverlap { overlaps } => {
            let listed: Vec<String> = overlaps
                .iter()
                .map(|flag| Untrusted(flag).to_string())
                .collect();
            format!(
                "\"{key}\" overlaps arguments Pandra owns: {}",
                listed.join(", ")
            )
        }
        Rule::IdentityKey { key_to_write } => identity_key_message(&key, key_to_write.as_deref()),
    }
}

/// The text of an `[agents]` or `[allowed-servers]` key that is not an identity as Pandra shows
/// it; `key` is already shown.
fn identity_key_message(key: &str, key_to_write: Option<&str>) -> String {
    match key_to_write {
        Some(key_to_write) => format!(
            "[{key}] names its agent in another form; write [{}]",
            shown_key(key_to_write)
        ),
        None => format!(
            "[{key}] does not name an agent: write a Git or OCI repository without a ref, tag, or digest, an absolute path, or a local name"
        ),
    }
}

/// A dotted key from the file, made inert: each segment's text escaped, quoted segments kept
/// quoted, so the key reads as the file writes it.
fn shown_key(key: &str) -> String {
    let Ok(parsed) = KeyPath::parse(key) else {
        return Untrusted(key).to_string();
    };
    let segments: Vec<String> = parsed
        .segments()
        .iter()
        .map(|segment| {
            let bare = !segment.is_empty()
                && segment
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-');
            if bare {
                segment.clone()
            } else {
                // Untrusted escapes `\` and `"` as a TOML basic string does.
                format!("\"{}\"", Untrusted(segment))
            }
        })
        .collect();
    segments.join(".")
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use pandra_protocol::HarnessKind;

    use super::*;
    use crate::harness::adapter_for;

    fn issue(key: &str, line: u32, rule: Rule) -> ConfigIssue {
        ConfigIssue {
            key: key.to_owned(),
            line,
            rule,
        }
    }

    #[test]
    fn issue_messages_follow_the_spec() {
        let rows = [
            (
                "unknown key",
                issue(
                    "agents.\"ghcr.io/acme/reporter\".permision",
                    12,
                    Rule::UnknownKey,
                ),
                "unknown key \"permision\" in [agents.\"ghcr.io/acme/reporter\"]",
            ),
            (
                "literal credential",
                issue(
                    "targets.work.env.ANTHROPIC_API_KEY",
                    3,
                    Rule::LiteralCredential,
                ),
                "targets.work.env.ANTHROPIC_API_KEY cannot hold a credential as text",
            ),
            (
                "workspace in a remote",
                issue(
                    "mcp.notes.url",
                    2,
                    Rule::WorkspaceInRemote {
                        server: "notes".into(),
                    },
                ),
                "MCP server \"notes\": ${WORKSPACE} cannot be used in a remote URL or header",
            ),
            (
                "reserved settings",
                issue(
                    "harnesses.claude-code.settings.syncClaudeAiSkills",
                    2,
                    Rule::SettingsReserved {
                        reason: "set by Pandra to keep runs isolated".into(),
                        alternative: Some(
                            "list account-skills in the target's harness-features".into(),
                        ),
                    },
                ),
                "harnesses.claude-code.settings.syncClaudeAiSkills is reserved: set by Pandra to keep runs isolated; list account-skills in the target's harness-features",
            ),
            (
                "unknown feature",
                issue(
                    "targets.team.harness-features",
                    3,
                    Rule::FeatureUnknown {
                        harness: HarnessKind::ClaudeCode,
                        feature: "ListAgents".into(),
                        supported: adapter_for(HarnessKind::ClaudeCode)
                            .expect("the Claude Code adapter")
                            .rules()
                            .features
                            .to_vec(),
                    },
                ),
                "claude-code has no harness feature \"ListAgents\"\n  claude-code has:\n    other-sessions       other sessions on this machine (ListAgents, SendMessage)\n    account-connectors   connectors of your claude.ai account\n    account-skills       skills synchronized from your claude.ai account\n    user-browser         your Chrome browser (Claude in Chrome)",
            ),
            (
                "an identity key in another form",
                issue(
                    "agents.\"github.com/acme/agents//reviewer\"",
                    1,
                    Rule::IdentityKey {
                        key_to_write: Some("agents.\"github.com/acme/agents/reviewer\"".into()),
                    },
                ),
                "[agents.\"github.com/acme/agents//reviewer\"] names its agent in another form; write [agents.\"github.com/acme/agents/reviewer\"]",
            ),
            (
                "an identity key that names no agent",
                issue(
                    "agents.\"./reviewer\"",
                    1,
                    Rule::IdentityKey { key_to_write: None },
                ),
                "[agents.\"./reviewer\"] does not name an agent: write a Git or OCI repository without a ref, tag, or digest, an absolute path, or a local name",
            ),
        ];
        for (row, issue, expected) in rows {
            assert_eq!(issue_message(&issue), expected, "{row}");
        }
    }

    #[test]
    fn a_literal_credential_is_named_with_its_line() {
        let error = OpError::from(ConfigProblem {
            path: PathBuf::from("/c/config.toml"),
            kind: ProblemKind::Invalid(vec![issue(
                "targets.work.env.ANTHROPIC_API_KEY",
                3,
                Rule::LiteralCredential,
            )]),
        });
        let document = error.to_error_object();
        assert_eq!(document.code, ErrorCode::ConfigurationInvalid);
        assert_eq!(
            document.message,
            "config.toml:3: targets.work.env.ANTHROPIC_API_KEY cannot hold a credential as text"
        );
    }
}
