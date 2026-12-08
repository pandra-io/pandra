//! The questions for an MCP server's required inputs that have no value (configuration.md,
//! Missing inputs at run time), which a run and a resume ask on a terminal and `config setup`
//! asks for new values. A saved secret or a source is read once, as soon as it is chosen, and
//! nothing is written here: the caller saves what was chosen once every input is answered. The
//! setup, which only registers where a value is, reads no saved secret, registers a variable or a
//! file that is not there with a warning, and asks again for a source that cannot be read.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::sync::Arc;

mod heading;
pub(crate) mod literal;
mod secret_answer;

use heading::Questions;
pub(crate) use heading::{Heading, server_heading};
use literal::{Unset, input_hint, literal_question, literal_value, no_valid_choice};
use secret_answer::secret_answer;

use pandra_config::{
    ConfigEditor, Configuration, HeaderTemplate, KeyPath, McpConfiguration, ValueSpec,
};
use pandra_package::{Escaped, InputDecl, ServerName, Untrusted};
use pandra_protocol::{
    CredentialDelivery, ErrorCode, Event, Identity, Issue, IssueCode, SecretName,
};
use pandra_secrets::{SecretValue, Secrets, ValueSource, WriteMode};

use super::mcp::{
    GrantState, InputValueSource, McpPlan, PlannedServer, SecretHeaders, Undeliverable,
    destination_of, dollar_brace_places, expand_in, launch_refusal, record_of, whole_header,
};
use super::secrets::secret_failure;
use crate::agent::CodeCompared;
use crate::config::mcp::write_change;
use crate::config::names::Proposed;
use crate::config::secret::{KEYCHAIN_SERVICE, keychain_source, secrets_for};
use crate::config::secret_question::{
    About, Asking, LEAVE_UNSET, NameQuestion, ask_name, ask_question, select_or, text_or,
};
use crate::config::secret_source::written_source;
use crate::config::template::{key, record_lines, shown_value, written_value};
use crate::config::write::with_editor;
use crate::prompt::sequence::{ReadMemo, in_sequence};
use crate::prompt::{Answer, NameHolder, Question, SecretNames, TextCheck};
use crate::session::ancestry::is_nested;
use crate::{Context, Interaction, OpError};

/// One input that has no value, as its questions name it.
#[derive(Debug, Clone)]
pub(crate) struct MissingInput {
    /// The agent's name for the server.
    pub(crate) server: ServerName,
    /// The server's heading, shared by its inputs: what the first question about it shows.
    pub(crate) heading: Arc<Heading>,
    /// The input's number in the command, which its name question checks against the others.
    pub(crate) index: usize,
    /// The input's name.
    pub(crate) input: String,
    /// What the server declares about it.
    pub(crate) decl: InputDecl,
    /// Whether the input is a whole header value, which may take a header template.
    pub(crate) whole_header: bool,
    /// The logical secret a new secret value is held and saved under unless the user names
    /// another.
    pub(crate) proposed_secret_name: SecretName,
}

/// What the questions may offer.
#[derive(Debug, Clone)]
pub(crate) struct PromptContext {
    /// The logical secrets of the configuration, by name, with their sources.
    pub(crate) saved_secrets: Vec<(SecretName, ValueSource)>,
    /// Whether an answer may be saved.
    pub(crate) saving: Saving,
    /// Whether a typed value can be saved in this machine's keychain.
    pub(crate) has_keychain: bool,
}

impl PromptContext {
    /// The configuration's logical secrets, with a keychain only where answers may be saved.
    pub(crate) async fn of(
        config: Option<&Configuration>,
        saving: Saving,
        secrets: &Secrets,
    ) -> Self {
        Self {
            saved_secrets: config.map_or_default(|config| {
                config
                    .secrets
                    .iter()
                    .map(|(name, secret)| (name.clone(), secret.value.source.clone()))
                    .collect()
            }),
            saving,
            has_keychain: saving != Saving::Never && secrets.has_keychain().await,
        }
    }
}

/// Whether answers are saved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Saving {
    /// Never: there is no configuration to save to, or a nested run may not write it.
    Never,
    /// When the user chooses to, after each answer.
    Ask,
    /// Always, without asking: `config setup`.
    Always,
}

/// A logical secret an answer defines.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum NewSecret {
    /// A typed value, saved in the keychain under the input's proposed name.
    Keychain,
    /// A source given at the prompt.
    Source(ValueSource),
}

/// The answers.
#[derive(Debug, Default)]
pub(crate) struct Prompted {
    /// The secret values read or typed, by the name the inputs refer to.
    pub(crate) provided: BTreeMap<SecretName, SecretValue>,
    /// Where each answered input's value now comes from, by server and input.
    pub(crate) inputs: BTreeMap<ServerName, BTreeMap<String, InputValueSource>>,
    /// The answers to save, by server and input, each with the secret it defines: `None` for a
    /// literal or a saved secret, the source for a newly given source, and the keychain for a
    /// typed value.
    pub(crate) saves: BTreeMap<ServerName, BTreeMap<String, Option<NewSecret>>>,
    /// The `secret_missing` warning of each new source the setup registers whose variable or
    /// file is not there now.
    pub(crate) warnings: Vec<Issue>,
}

/// Asks for each of `inputs` in order and reads each saved secret or source as soon as it is
/// chosen, through `memo`, so that a source read in an earlier pass of a sequence is not read
/// again. An optional input offers to leave it unset first; one left unset gets no answer. A new
/// secret that is saved gets its name asked last, checked against `names`, which then holds it.
///
/// # Errors
///
/// `interrupted` with `no input value was saved` when a question is cancelled (an approval
/// answered before it stays); `usage_error` for a source that is not one; and the errors of
/// reading a secret, which end the questions, except in the setup, which asks for the source
/// again unless a signal stopped the read.
pub(crate) async fn prompt_inputs(
    cx: &Context,
    inputs: &[MissingInput],
    context: &PromptContext,
    secrets: &Secrets,
    memo: &ReadMemo,
    names: &mut SecretNames,
) -> Result<Prompted, OpError> {
    let mut prompted = Prompted::default();
    let mut shown: Option<&Arc<Heading>> = None;
    for missing in inputs {
        cx.cancel().check().map_err(|_| cancelled())?;
        let heading = &missing.heading;
        let new_server = !shown.is_some_and(|seen| Arc::ptr_eq(seen, heading));
        shown = Some(heading);
        let lead = new_server.then(|| heading.text());
        let hint = input_hint(&missing.decl);
        let questions = Questions {
            lead: Cell::new(lead.as_deref()),
            input: &missing.input,
            about: About {
                part: Some(&heading.part),
                hint: Some(&hint),
                ..About::default()
            },
        };
        let (answer, new_secret) = if missing.decl.is_secret {
            let answer = secret_answer(
                cx,
                missing,
                &questions,
                context,
                secrets,
                memo,
                &mut prompted,
            )
            .await?;
            let Some(answer) = answer else {
                continue;
            };
            answer
        } else {
            let Some(value) = literal_answer(cx, missing, &questions)? else {
                continue;
            };
            (Answered::Literal(value), None)
        };
        let format = if missing.decl.is_secret && missing.whole_header {
            header_format(cx, &questions)?
        } else {
            None
        };
        let typed = new_secret == Some(NewSecret::Keychain);
        let save = match context.saving {
            Saving::Never => false,
            Saving::Always => true,
            Saving::Ask if typed && !context.has_keychain => false,
            Saving::Ask => keep_it(cx, &questions, new_secret.as_ref())?,
        };
        let source = match answer {
            Answered::Literal(value) => InputValueSource::Literal {
                value,
                origin: None,
            },
            Answered::Secret(name) => InputValueSource::Provided { name, format },
            Answered::New(value) => {
                let name = if save {
                    let name = ask_name(
                        cx,
                        &NameQuestion {
                            lead: questions.lead.take(),
                            input: Some(&missing.input),
                            about: questions.about,
                            reason: None,
                            default: &missing.proposed_secret_name,
                            names: names.clone(),
                            own: missing.index,
                            cancelled,
                        },
                    )?;
                    names.hold(name.clone(), missing.index);
                    name
                } else {
                    missing.proposed_secret_name.clone()
                };
                if let Some(value) = value {
                    prompted.provided.insert(name.clone(), value);
                }
                InputValueSource::Provided { name, format }
            }
        };
        if save {
            prompted
                .saves
                .entry(missing.server.clone())
                .or_default()
                .insert(missing.input.clone(), new_secret);
        }
        prompted
            .inputs
            .entry(missing.server.clone())
            .or_default()
            .insert(missing.input.clone(), source);
    }
    Ok(prompted)
}

/// An input's answer before its name is settled. No `Debug`: a new value is a credential.
enum Answered {
    Literal(String),
    /// A saved secret.
    Secret(SecretName),
    /// A new secret's value, `None` for a source the setup registered without its value.
    New(Option<SecretValue>),
}

/// The names a command's name questions check: the file's secrets, and each of `proposals`, a
/// name proposed for the input of that number.
pub(crate) fn command_names(
    config: Option<&Configuration>,
    proposals: impl IntoIterator<Item = (SecretName, usize)>,
) -> SecretNames {
    let mut names = SecretNames::new(
        config
            .into_iter()
            .flat_map(|config| config.secrets.keys().cloned()),
    );
    for (name, input) in proposals {
        names.hold(name, input);
    }
    names
}

pub(crate) fn cancelled() -> OpError {
    OpError::new(
        ErrorCode::Interrupted,
        "cancelled; no input value was saved",
    )
}

/// Asks to choose one of `rows`, each a single cell.
pub(crate) fn select(
    cx: &Context,
    asked: impl Into<Asking>,
    rows: &[impl AsRef<str>],
) -> Result<usize, OpError> {
    select_from(cx, asked, rows, 0)
}

/// Asks to choose one of `rows`, each a single cell, with the cursor starting on row `start`.
pub(crate) fn select_from(
    cx: &Context,
    asked: impl Into<Asking>,
    rows: &[impl AsRef<str>],
    start: usize,
) -> Result<usize, OpError> {
    select_or(cx, asked, rows, start, cancelled)
}

/// The value of a non-secret input, asked as [`literal_question`] builds it: one of its choices,
/// or a line of text; `None` for an optional input left unset.
fn literal_answer(
    cx: &Context,
    missing: &MissingInput,
    questions: &Questions<'_>,
) -> Result<Option<String>, OpError> {
    let optional = !missing.decl.is_required;
    let unset = if optional {
        Unset::Offered
    } else {
        Unset::NotOffered
    };
    let mut asked = literal_question(&missing.decl, unset);
    if let Question::Text { message, check, .. } = &asked.question {
        let rows = [LEAVE_UNSET, "Type a value"];
        if optional && select(cx, questions.message("Set it?"), &rows)? == 0 {
            return Ok(None);
        }
        return text_or(cx, questions.message(message), check, cancelled).map(Some);
    }
    if asked.values.is_empty() {
        let rows = &missing.heading.part.rows;
        return Err(no_valid_choice(&missing.server, &missing.input, rows));
    }
    let Question::Select { message, .. } = &mut asked.question else {
        unreachable!("a literal question is a line or a list");
    };
    let framed = questions.message(message);
    *message = framed.message;
    let answer = ask_question(cx, &asked.question, framed.framing.as_ref())?;
    match &answer {
        Answer::Selected(rows) if rows.first().is_some_and(|row| *row < asked.values.len()) => {
            Ok(literal_value(&asked, &answer))
        }
        _ => Err(cancelled()),
    }
}

/// The template a whole-header value is sent with: as it is, as `Bearer <value>`, or another
/// valid template, asked again while it is not one.
fn header_format(
    cx: &Context,
    questions: &Questions<'_>,
) -> Result<Option<HeaderTemplate>, OpError> {
    let rows = [
        "Send the value as it is",
        "Send it as Bearer <value>",
        "Another template",
    ];
    match select(cx, questions.message("How is it sent?"), &rows)? {
        0 => Ok(None),
        1 => Ok(Some(
            HeaderTemplate::try_new("Bearer {}").expect("a valid template"),
        )),
        _ => {
            let message = questions.message("Template, with {} for the value");
            let given = text_or(cx, message, &TextCheck::HeaderTemplate, cancelled)?;
            Ok(Some(
                HeaderTemplate::try_new(&given).expect("the question checked the template"),
            ))
        }
    }
}

/// Whether to save an answer: for this run only by default. A typed value would go to the
/// keychain, which the row that saves it says.
fn keep_it(
    cx: &Context,
    questions: &Questions<'_>,
    new_secret: Option<&NewSecret>,
) -> Result<bool, OpError> {
    let save = match new_secret {
        Some(NewSecret::Keychain) => "Save in the OS keychain for next time",
        _ => "Save for next time",
    };
    Ok(select(
        cx,
        questions.message("Keep it?"),
        &["For this run only", save],
    )? == 1)
}

/// Asks on a terminal for the required inputs without a value of `plan`'s servers, once every
/// other check of the preflight passed, and lets each answered server receive its values for this
/// invocation; saves the answers the user chose to save, keychain first, then the configuration in
/// one edit. Without a terminal it asks nothing, and the problems stay.
///
/// # Errors
///
/// The errors of [`prompt_inputs`] and of saving.
pub(crate) async fn ask_missing_inputs(
    cx: &Context,
    plan: &mut McpPlan,
    agent: &Identity,
    config: Option<&Configuration>,
) -> Result<(), OpError> {
    if cx.interaction() != Interaction::Terminal {
        return Ok(());
    }
    // Names proposed here count as taken too: two servers or inputs whose names map alike
    // (`a-b` and `a_b`, or long names cut alike) must never share a value.
    let mut proposed = Proposed::new(config);
    let mut mcp_names = BTreeMap::new();
    let missing = missing_inputs(plan, agent, &mut proposed, &mut mcp_names);
    if missing.is_empty() {
        return Ok(());
    }
    let secrets = secrets_for(cx, config)?;
    let saving = if cx.config_path().is_none() || is_nested(cx) {
        Saving::Never
    } else {
        Saving::Ask
    };
    let context = PromptContext::of(config, saving, &secrets).await;
    let memo = ReadMemo::default();
    let (missing, context, secrets_ref, memo) = (&missing, &context, &secrets, &memo);
    let (mut prompted, mut names) = in_sequence(cx, |cx| async move {
        let mut names = command_names(
            config,
            missing
                .iter()
                .map(|input| (input.proposed_secret_name.clone(), input.index)),
        );
        let prompted = prompt_inputs(&cx, missing, context, secrets_ref, memo, &mut names).await?;
        Ok((prompted, names))
    })
    .await?;
    // The answers pass the launch's checks before anything is saved.
    for (server_name, answers) in &prompted.inputs {
        let server = plan
            .servers
            .iter()
            .find(|server| &server.name == server_name)
            .expect("an answered server is planned");
        check_answers(server, answers, plan.expanded_by, plan.undeliverable)?;
    }
    // Typed values go to the keychain first, then the rest to the configuration in one edit.
    if !prompted.saves.is_empty() {
        store_typed(
            cx,
            agent,
            &mut names,
            &mut proposed,
            &secrets,
            &mut prompted,
        )
        .await?;
        write_saves(cx, plan, agent, config, &prompted, &mcp_names).await?;
        // A saved server's record was just written with its answers.
        plan.allowances
            .retain(|allowance| !prompted.saves.contains_key(allowance.server()));
    }
    let answered: Vec<ServerName> = prompted.inputs.keys().cloned().collect();
    for (server_name, inputs) in prompted.inputs {
        let server = plan
            .servers
            .iter_mut()
            .find(|server| server.name == server_name)
            .expect("an answered server is planned");
        for (input, source) in inputs {
            server
                .inputs
                .get_mut(&input)
                .expect("an answered input is planned")
                .source = source;
        }
        // Later messages about the server show the URL and arguments the answers make.
        let expanded = expand_in(&server.execution, &server.inputs, "").ok();
        server.display.destination = destination_of(
            &server.execution,
            server.method.as_str(),
            expanded.as_ref(),
            &server.inputs,
        );
        // An assigned server that changed was answered before the questions; an unassigned one,
        // or one not allowed yet, is allowed by the answers given for it, with its destination
        // shown, and saving them records it.
        if matches!(
            server.grant,
            GrantState::NotAssigned | GrantState::NotAllowed { .. }
        ) {
            server.grant = GrantState::Allowed;
        }
        if prompted.saves.contains_key(&server_name) {
            server.configuration = mcp_names.get(&server_name).cloned();
        }
    }
    plan.problems.retain(|(issue, _)| {
        issue.code != IssueCode::InputMissing
            || !issue
                .details
                .as_ref()
                .and_then(|details| details["server"].as_str())
                .is_some_and(|server| answered.iter().any(|name| name.as_str() == server))
    });
    plan.provided.keep(prompted.provided);
    Ok(())
}

/// The required inputs without a value of `plan`'s servers, numbered in order, each server's
/// sharing its heading; the name of each server's new MCP configuration goes to `mcp_names`.
fn missing_inputs(
    plan: &McpPlan,
    agent: &Identity,
    proposed: &mut Proposed<'_>,
    mcp_names: &mut BTreeMap<ServerName, String>,
) -> Vec<MissingInput> {
    let mut missing = Vec::new();
    for server in &plan.servers {
        let asked: Vec<(&str, &InputDecl)> = server
            .inputs
            .iter()
            .filter(|(_, planned)| {
                planned.source == InputValueSource::Missing && planned.decl.is_required
            })
            .map(|(input, planned)| (input.as_str(), &planned.decl))
            .collect();
        if asked.is_empty() {
            continue;
        }
        mcp_names.insert(
            server.name.clone(),
            proposed.mcp(agent, server.name.as_str()),
        );
        let heading = server_heading(agent, &server.name, &server.display, &asked, None);
        for (input, decl) in asked {
            let name = proposed.secret(agent, server.name.as_str(), input);
            let index = missing.len();
            missing.push(missing_input(
                server,
                input,
                decl,
                Arc::clone(&heading),
                index,
                name,
            ));
        }
    }
    missing
}

/// Refuses `answers` for `server` that its launch would refuse: a value its execution cannot
/// take, or a `${` the harness `expanded_by` would expand; nothing is saved then.
///
/// # Errors
///
/// `preflight_failed` with `input_invalid` or `mcp_value_unsupported`, as the launch says it.
pub(crate) fn check_answers(
    server: &PlannedServer,
    answers: &BTreeMap<String, InputValueSource>,
    expanded_by: Option<&str>,
    undeliverable: Undeliverable,
) -> Result<(), OpError> {
    let mut inputs = server.inputs.clone();
    for (input, source) in answers {
        if let Some(planned) = inputs.get_mut(input) {
            planned.source = source.clone();
        }
    }
    let name = Untrusted(server.name.as_str());
    let expanded = expand_in(&server.execution, &inputs, "").map_err(|error| {
        launch_refusal(
            server,
            IssueCode::InputInvalid,
            format!("MCP server \"{name}\" cannot use the answers: {error}"),
            None,
        )
    })?;
    let headers = match server.delivery {
        Some(CredentialDelivery::Environment) => SecretHeaders::InEnvironment,
        _ => SecretHeaders::Proxied,
    };
    if let Some(harness) = expanded_by
        && let Some((place, what)) =
            dollar_brace_places(&expanded, server.program.as_deref(), headers).pop()
    {
        return Err(launch_refusal(
            server,
            IssueCode::McpValueUnsupported,
            format!(
                "MCP server \"{name}\" cannot use the answers: {what} contains \"${{\", which {harness} would expand"
            ),
            Some(place),
        ));
    }
    if let Some((place, what)) = undeliverable.argument_places(&expanded).pop() {
        return Err(launch_refusal(
            server,
            IssueCode::McpValueUndeliverable,
            format!("MCP server \"{name}\" cannot use the answers: {what}"),
            Some(place),
        ));
    }
    Ok(())
}

/// The question's view of `input` of `server`, the input numbered `index` in the command.
pub(crate) fn missing_input(
    server: &PlannedServer,
    input: &str,
    decl: &InputDecl,
    heading: Arc<Heading>,
    index: usize,
    proposed_secret_name: SecretName,
) -> MissingInput {
    MissingInput {
        server: server.name.clone(),
        heading,
        index,
        input: input.to_owned(),
        decl: decl.clone(),
        whole_header: whole_header(&server.execution, input),
        proposed_secret_name,
    }
}

/// Stores each typed value to save in the keychain: [`resolve_typed`], then each value written
/// without replacing an item.
///
/// # Errors
///
/// The errors of [`resolve_typed`], and the errors of the keychain, an item made between the
/// look-up and the write included.
pub(crate) async fn store_typed(
    cx: &Context,
    agent: &Identity,
    names: &mut SecretNames,
    proposed: &mut Proposed<'_>,
    secrets: &Secrets,
    prompted: &mut Prompted,
) -> Result<(), OpError> {
    for name in resolve_typed(cx, agent, names, proposed, secrets, prompted).await? {
        let value = prompted.provided.get(&name).expect("a typed value is kept");
        secrets
            .write_keychain(KEYCHAIN_SERVICE, name.as_str(), value, WriteMode::Create)
            .await
            .map_err(|error| secret_failure(&name, &keychain_source(&name), &error))?;
    }
    Ok(())
}

/// Settles the name of each typed value to save, writing nothing: it looks up every name, reading
/// no value; a name the keychain holds is asked again, with the reason and the next free name as
/// the default, and that answer looked up too. The answers then hold the value under the name the
/// user gave. Returns the names of the typed values, in order.
///
/// # Errors
///
/// `interrupted` when a name question is cancelled, and the errors of looking the keychain up.
pub(crate) async fn resolve_typed(
    cx: &Context,
    agent: &Identity,
    names: &mut SecretNames,
    proposed: &mut Proposed<'_>,
    secrets: &Secrets,
    prompted: &mut Prompted,
) -> Result<Vec<SecretName>, OpError> {
    let mut typed = Vec::new();
    for (server, saves) in &prompted.saves {
        for (input, new_secret) in saves {
            let Some(InputValueSource::Provided { name, .. }) = prompted
                .inputs
                .get(server)
                .and_then(|inputs| inputs.get(input))
            else {
                continue;
            };
            // Every new secret the questions named is taken, a saved source's included, so no
            // retry offers its name as a default.
            if new_secret.is_some() {
                proposed.hold(name);
            }
            if *new_secret == Some(NewSecret::Keychain) {
                typed.push((server.clone(), input.clone(), name.clone()));
            }
        }
    }
    let mut free = Vec::new();
    for (server, input, given) in typed {
        let own = match names.holder(&given) {
            Some(NameHolder::Input(own)) => *own,
            _ => 0,
        };
        let mut name = given.clone();
        loop {
            let held = secrets
                .keychain_holds(KEYCHAIN_SERVICE, name.as_str())
                .await
                .map_err(|error| secret_failure(&name, &keychain_source(&name), &error))?;
            if !held {
                break;
            }
            proposed.hold(&name);
            names.hold(name.clone(), own);
            let reason = format!(
                "The keychain already holds {KEYCHAIN_SERVICE}/{}",
                name.as_str()
            );
            let default = proposed.secret(agent, server.as_str(), &input);
            name = ask_name(
                cx,
                &NameQuestion {
                    lead: None,
                    input: Some(&input),
                    about: About::default(),
                    reason: Some(&reason),
                    default: &default,
                    names: names.clone(),
                    own,
                    cancelled,
                },
            )?;
        }
        // Free now, and taken from here on: no later input may take it or have it as its default.
        names.hold(name.clone(), own);
        proposed.hold(&name);
        free.push((server, input, given, name));
    }
    let mut settled = Vec::with_capacity(free.len());
    for (server, input, given, name) in free {
        let value = prompted
            .provided
            .remove(&given)
            .expect("a typed value is kept");
        if let Some(InputValueSource::Provided { name: held, .. }) = prompted
            .inputs
            .get_mut(&server)
            .and_then(|inputs| inputs.get_mut(&input))
        {
            *held = name.clone();
        }
        prompted.provided.insert(name.clone(), value);
        settled.push(name);
    }
    Ok(settled)
}

/// Writes the saved answers in one edit, an MCP configuration per server with the inputs it
/// already had and the answers, the logical secrets the answers define, the assignment, and the
/// record that allows the server as it now is, and tells the user what was written.
async fn write_saves(
    cx: &Context,
    plan: &McpPlan,
    agent: &Identity,
    config: Option<&Configuration>,
    prompted: &Prompted,
    mcp_names: &BTreeMap<ServerName, String>,
) -> Result<(), OpError> {
    let identity = agent.to_string();
    let mut lines: Vec<String> = Vec::new();
    let ((), saved) = with_editor(cx, &[], |editor| {
        for (server_name, saves) in &prompted.saves {
            let server = plan
                .servers
                .iter()
                .find(|server| &server.name == server_name)
                .expect("a saved server is planned");
            let assigned = server
                .configuration
                .as_ref()
                .and_then(|name| config.and_then(|config| config.mcp.get(name)))
                .map(|located| &located.value);
            let saving = ServerSave {
                server,
                mcp_name: &mcp_names[server_name],
                saves,
                answers: &prompted.inputs[server_name],
                assigned,
                identity: &identity,
                code: plan.code,
            };
            saving.write(editor, &mut lines)?;
        }
        Ok(())
    })
    .await?;
    if saved.changed {
        let path = cx
            .config_path()
            .map_or_default(|path| path.path().display().to_string());
        let mut shown = vec![format!("saved to {}:", Escaped(path))];
        shown.extend(lines.into_iter().map(|line| format!("  {line}")));
        cx.emit(Event::Notice(shown));
    }
    Ok(())
}

/// The answers to save for one server.
pub(crate) struct ServerSave<'a> {
    pub(crate) server: &'a PlannedServer,
    /// The MCP configuration the answers go into.
    pub(crate) mcp_name: &'a str,
    pub(crate) saves: &'a BTreeMap<String, Option<NewSecret>>,
    pub(crate) answers: &'a BTreeMap<String, InputValueSource>,
    /// The MCP configuration the server has now, whose inputs and change the new one keeps.
    pub(crate) assigned: Option<&'a McpConfiguration>,
    pub(crate) identity: &'a str,
    /// Whether the record compares a bundled server's code.
    pub(crate) code: CodeCompared,
}

impl ServerSave<'_> {
    /// Writes the server's new MCP configuration, the logical secrets its answers define, its
    /// assignment, and the record that allows it as it now is, adding the lines written.
    pub(crate) fn write(
        &self,
        editor: &mut ConfigEditor,
        lines: &mut Vec<String>,
    ) -> Result<(), OpError> {
        let mcp_name = self.mcp_name;
        let table = KeyPath::new(["mcp", mcp_name]);
        lines.push(format!("[mcp.{mcp_name}]"));
        let mut set_input = |editor: &mut ConfigEditor, input: &str, spec: &ValueSpec| {
            lines.push(format!("inputs.{} = {}", key(input), shown_value(spec)));
            editor.set(
                &table.join(&KeyPath::new(["inputs", input])),
                written_value(spec),
            )
        };
        let mut record_inputs = self.server.inputs.clone();
        let mut secrets: Vec<(SecretName, ValueSource)> = Vec::new();
        // What the server's configuration already gave, kept as it is; then the answers.
        if let Some(assigned) = self.assigned {
            for (input, spec) in &assigned.inputs {
                set_input(editor, input, &spec.value)?;
            }
        }
        for (input, source) in self.answers {
            let Some(new_secret) = self.saves.get(input) else {
                // Answered for this run only: not part of what is allowed next time.
                record_inputs.remove(input);
                continue;
            };
            record_inputs
                .get_mut(input)
                .expect("an answered input is planned")
                .source = source.clone();
            let spec = match source {
                InputValueSource::Literal { value, .. } => ValueSpec::Literal(value.clone()),
                InputValueSource::Provided { name, format } => ValueSpec::Secret {
                    name: name.clone(),
                    format: format.clone(),
                },
                _ => continue,
            };
            set_input(editor, input, &spec)?;
            if let (ValueSpec::Secret { name, .. }, Some(new)) = (&spec, new_secret) {
                let source = match new {
                    NewSecret::Keychain => keychain_source(name),
                    NewSecret::Source(source) => source.clone(),
                };
                secrets.push((name.clone(), source));
            }
        }
        if let Some(assigned) = self.assigned {
            write_change(
                editor,
                &table,
                assigned.change.as_ref().map(|change| &change.value),
            )?;
        }
        editor.insert_table(&table)?;
        for (name, source) in secrets {
            let secret_table = KeyPath::new(["secrets", name.as_str()]);
            lines.push(format!("[secrets.{}]", name.as_str()));
            for (secret_key, value) in written_source(&source) {
                lines.push(format!("{} = {value}", secret_key.segments().join(".")));
                editor.set(&secret_table.join(&secret_key), value)?;
            }
        }
        let server = self.server.name.as_str();
        editor.set(
            &KeyPath::new(["agents", self.identity, "mcp", server]),
            toml_edit::Value::from(mcp_name),
        )?;
        lines.push(format!(
            "agents.{}.mcp.{} = \"{mcp_name}\"",
            key(self.identity),
            key(server)
        ));
        let expanded = expand_in(&self.server.execution, &record_inputs, "").ok();
        let record = record_of(
            &self.server.server_identity,
            &self.server.execution,
            &record_inputs,
            expanded.as_ref(),
            self.code,
        );
        editor.set_allowed_server(self.identity, server, &record)?;
        lines.extend(record_lines(self.identity, server, &record));
        Ok(())
    }
}
