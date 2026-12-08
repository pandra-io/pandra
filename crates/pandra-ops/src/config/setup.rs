//! `pandra config setup AGENT`: configures everything an agent needs on a terminal (configuration.md,
//! Common flows and Commands). For each MCP server it offers the saved MCP configurations that fit
//! and new values, asks to allow it as `config mcp set` does, asks for the variables the agent
//! declares and which target runs the agent, a new one included, and settles each new secret's
//! name. The answers become a list of changes that `config_apply` saves at the end in one edit:
//! the file validated, then the keychain written, then the file saved; last, the new target's
//! harness is installed when the user agreed to install it.

use std::collections::BTreeMap;
use std::mem;
use std::sync::Arc;

use pandra_config::{
    AgentSettings, AllowedInput, AllowedServer, Configuration, Located, ValueSpec,
};
use pandra_package::{InputDecl, Manifest, McpServer, ServerName, Untrusted};
use pandra_protocol::{
    CredentialMethod, ErrorCode, HarnessKind, Identity, Issue, IssueCode, Reference, SecretName,
    SetupDocument,
};
use pandra_secrets::{SecretValue, Secrets};
use serde_json::json;

use super::apply::check_changes;
use super::change::{ConfigChange, Staged, stage_local};
use super::load::load;
use super::mcp::{
    AgentPackage, check_configuration, confirm, propose_allowance, replacement_of, setup_package,
};
use super::names::Proposed;
use super::nested::refuse_if_nested;
use super::secret::secrets_for;
use super::secret_question::{About, ask_question};
use super::setup_changes::{
    SetupAnswers, copy, finish_setup, server_changes, stage_answers, target_changes,
    variable_changes,
};
use super::setup_scope::SetupScope;
use super::setup_target::{Resolved, TargetChoice, ask_target, resolve_credential};
use super::target_credential::{CredentialAnswer, NewValue};
use super::template::fitting_configurations;
use crate::agent::CodeCompared;
use crate::harness::expanding_adapter;
use crate::prompt::sequence::{ReadMemo, in_sequence};
use crate::prompt::{Answer, ItemKind, Question, SecretNames, TextCheck};
use crate::remedy::{config_command, option_args, pandra_command};
use crate::resolve::{ResolvedAgent, local_path};
use crate::run::input_prompt::{
    Heading, PromptContext, Prompted, Saving, cancelled, check_answers, command_names,
    missing_input, prompt_inputs, resolve_typed, select, server_heading,
};
use crate::run::mcp::{
    InputValueSource, PlannedServer, Undeliverable, destination_of, display, effective_server,
    expand_in, planned_inputs, record_of,
};
use crate::{Context, Interaction, OpError, Remediation};

/// What the user chose for one server.
pub(crate) enum Chosen {
    /// A saved MCP configuration, allowed as it is, with the record its question showed.
    Saved {
        name: String,
        record: Box<AllowedServer>,
    },
    /// New values, saved as a new MCP configuration, with the record its question showed.
    New {
        server: Box<PlannedServer>,
        record: Box<AllowedServer>,
    },
}

impl Chosen {
    /// The allowance record the server's `Allow it?` question showed.
    pub(crate) fn record(&self) -> &AllowedServer {
        match self {
            Self::Saved { record, .. } | Self::New { record, .. } => record,
        }
    }
}

/// Sets up the agent `reference` names on a terminal: [`ask_setup`], then [`finish_setup`].
///
/// # Errors
///
/// `nested_refused` in a nested invocation; `usage_error` with `--no-config` or without a
/// terminal; the errors of finding the agent and reading the configuration; `interrupted` when a
/// question is cancelled or an answer is no; the errors of reading a secret and of writing.
pub async fn config_setup(cx: &Context, reference: String) -> Result<SetupDocument, OpError> {
    let answers = ask_setup(cx, reference, SetupScope::All).await?;
    finish_setup(cx, &answers, None).await
}

/// Asks the questions of a setup of the agent `reference` names that `scope` keeps, every one for
/// [`SetupScope::All`], and settles each new secret's name: a new target's edit is checked first,
/// its credential's source read once, and each typed value's name looked up in the keychain and
/// asked again while the keychain holds it. Nothing is written.
///
/// # Errors
///
/// As [`config_setup`], except the errors of writing.
pub async fn ask_setup(
    cx: &Context,
    reference: String,
    scope: SetupScope,
) -> Result<SetupAnswers, OpError> {
    refuse_if_nested(cx)?;
    cx.require_config_file()?;
    if cx.interaction() != Interaction::Terminal {
        return Err(no_terminal(cx, &reference).await);
    }
    let AgentPackage {
        identity,
        manifest,
        code,
        ..
    } = setup_package(cx, &reference).await?;
    let read = match load(cx) {
        Err(error) if error.code() == ErrorCode::ConfigurationNotFound => None,
        read => Some(read?),
    };
    let config = read.as_ref().and_then(|read| read.configuration());
    let secrets = secrets_for(cx, config)?;
    let context = PromptContext::of(config, Saving::Always, &secrets).await;
    let memo = ReadMemo::default();
    let identity_text = identity.to_string();
    let agent = config.and_then(|config| config.agent(&identity_text));
    let (identity_ref, manifest_ref) = (&identity, &manifest);
    let (context, secrets_ref, memo, scope) = (&context, &secrets, &memo, &scope);
    // Every question, Escape going back through them; nothing is written before the last.
    let mut asked = in_sequence(cx, |cx| async move {
        let setup = Setup::new(
            &cx,
            (identity_ref, manifest_ref, code),
            config,
            context,
            secrets_ref,
            memo,
        );
        Box::pin(setup.ask(manifest_ref, agent, scope)).await
    })
    .await?;
    let credential = Box::pin(settle(
        cx,
        (&identity, &manifest, code),
        &reference,
        &secrets,
        &mut asked,
    ))
    .await?;
    let Asked {
        chosen,
        skipped,
        mut prompted,
        variables,
        target,
        ..
    } = asked;
    let needs_values = !manifest.mcp_servers.is_empty() || !manifest.env.is_empty();
    let mut warnings = mem::take(&mut prompted.warnings);
    warnings.extend(unset_secrets(cx, &identity_text, &manifest, agent));
    Ok(SetupAnswers {
        warnings,
        reference,
        identity: identity_text,
        package: (identity, manifest),
        code,
        needs_values,
        chosen,
        skipped,
        prompted,
        variables,
        target,
        credential,
        default_target: config
            .and_then(|config| config.defaults.target.as_ref())
            .map(|target| target.value.clone()),
    })
}

/// Settles what the questions gave before anything is stored: checks a new target's edit, its new
/// secret included, then settles its credential's name and source, and last the names of the
/// typed values. Returns the new target's credential.
async fn settle(
    cx: &Context,
    package: (&Identity, &Manifest, CodeCompared),
    reference: &str,
    secrets: &Secrets,
    asked: &mut Asked<'_>,
) -> Result<Option<(&'static CredentialMethod, Resolved)>, OpError> {
    // The credential's answer, which holds a typed value, apart from the target.
    let credential = match &mut asked.target {
        TargetChoice::New(new) => new.credential.take(),
        _ => None,
    };
    let mut resolved = None;
    if let TargetChoice::New(new) = &asked.target {
        let mut base = server_changes(reference, &asked.chosen, &asked.prompted);
        base.extend(variable_changes(reference, &asked.variables));
        let staged = stage_answers(cx, package, &base)?;
        let target = &asked.target;
        let check = |credential: Option<(&'static CredentialMethod, &Resolved)>| {
            let changes = target_changes(reference, target, credential);
            let more = changes
                .iter()
                .map(|change| stage_local(cx, change))
                .collect::<Result<Vec<_>, _>>()?;
            let all: Vec<(&ConfigChange, &Staged)> = base
                .iter()
                .zip(&staged)
                .chain(changes.iter().zip(&more))
                .collect();
            check_changes(cx, &all)
        };
        // A new target's edit, its new secret included, is checked before anything is read.
        let provisional = credential
            .as_ref()
            .map(|(method, answer)| (*method, provisional(answer)));
        check(
            provisional
                .as_ref()
                .map(|(method, answer)| (*method, answer)),
        )?;
        // Every name and source settled before the first keychain write, so a refusal or a
        // cancel at a question stores nothing.
        if let Some((method, answer)) = credential {
            let checked = |name: &SecretName| {
                let typed = Resolved::Typed {
                    name: name.clone(),
                    value: SecretValue::new(String::new()),
                };
                check(Some((method, &typed)))
            };
            let settled = resolve_credential(
                cx,
                (&new.request.name, method),
                answer,
                secrets,
                (&mut asked.names, &mut asked.proposed),
                checked,
            )
            .await?;
            resolved = Some((method, settled));
        }
    }
    resolve_typed(
        cx,
        package.0,
        &mut asked.names,
        &mut asked.proposed,
        secrets,
        &mut asked.prompted,
    )
    .await?;
    rename_shown(&mut asked.chosen, &asked.prompted);
    Ok(resolved)
}

/// Gives each record a question showed the names the typed values settled on, so the record the
/// save is held to differs from the shown one only by those names, which the user gave.
fn rename_shown(chosen: &mut BTreeMap<ServerName, Chosen>, prompted: &Prompted) {
    for (server, choice) in chosen {
        let (Chosen::New { record, .. }, Some(answers)) = (choice, prompted.inputs.get(server))
        else {
            continue;
        };
        for (input, shown) in &mut record.inputs {
            if let (
                AllowedInput::Secret { name, .. },
                Some(InputValueSource::Provided { name: settled, .. }),
            ) = (shown, answers.get(input))
            {
                name.clone_from(settled);
            }
        }
    }
}

/// The credential as answered, for the check before its name and source are settled.
fn provisional(answer: &CredentialAnswer) -> Resolved {
    match answer {
        CredentialAnswer::Saved(name) => Resolved::Named(name.clone()),
        CredentialAnswer::New {
            name,
            value: NewValue::Typed(value),
        } => Resolved::Typed {
            name: name.clone(),
            value: copy(value),
        },
        CredentialAnswer::New {
            name,
            value: NewValue::Source(source),
        } => Resolved::Source {
            name: name.clone(),
            source: source.clone(),
            warning: None,
        },
    }
}

/// The error of an installation that failed after the file was written: it says that the
/// settings were saved, and its one step installs the harness.
pub(crate) fn saved_but_not_installed(
    cx: &Context,
    harness: HarnessKind,
    error: OpError,
) -> OpError {
    let message = format!("the settings were saved; {}", error.message());
    error
        .with_message(message)
        .without_remediation()
        .with_remediation(Remediation {
            command: pandra_command(cx, ["harness", "install", harness.as_str()]),
            needs_user: true,
            description: "install it".to_owned(),
        })
}

/// The usage error of a setup that cannot ask, naming the non-interactive commands and giving
/// `config show --agent` only when that read-only lookup succeeds without building a local
/// project (building can fetch pinned dependencies and populate the cache before refusing).
async fn no_terminal(cx: &Context, reference: &str) -> OpError {
    let mut error = OpError::new(
        ErrorCode::UsageError,
        "`config setup` asks questions, and none can be asked here; use `pandra config show --agent`, `pandra config secret set`, `pandra config mcp set`, or `pandra config set`",
    );
    let is_local_project = Reference::parse(reference).is_ok_and(|parsed| {
        matches!(parsed, Reference::LocalPath(path) if matches!(local_path(cx, &path), Ok(ResolvedAgent::Project { .. })))
    });
    if !is_local_project
        && super::show_agent::config_show_agent(cx, reference.to_owned())
            .await
            .is_ok()
    {
        let mut args = vec!["show".to_owned()];
        args.extend(option_args("--agent", reference));
        error = error.with_remediation(Remediation {
            command: config_command(cx, args),
            needs_user: false,
            description: "see what the agent needs and the commands that configure it".to_owned(),
        });
    }
    error
}

/// What a setup's questions gave.
struct Asked<'a> {
    chosen: BTreeMap<ServerName, Chosen>,
    skipped: Vec<ServerName>,
    prompted: Prompted,
    proposed: Proposed<'a>,
    names: SecretNames,
    variables: Vec<(String, String)>,
    target: TargetChoice,
}

/// A setup in progress: what was chosen and answered so far.
struct Setup<'q, 'a> {
    cx: &'q Context,
    identity: &'a Identity,
    config: Option<&'a Configuration>,
    context: &'a PromptContext,
    secrets: &'a Secrets,
    /// The values read in the sequence, which no pass reads again.
    memo: &'a ReadMemo,
    chosen: BTreeMap<ServerName, Chosen>,
    /// The servers the user chose to skip.
    skipped: Vec<ServerName>,
    prompted: Prompted,
    /// The names proposed so far, which later proposals avoid.
    proposed: Proposed<'a>,
    /// The secret name proposed for each input a server may ask, by server and input, with
    /// the input's number in `names`.
    proposals: BTreeMap<(ServerName, String), (SecretName, usize)>,
    /// The names the name questions check: the file's secrets, every proposal, and every name
    /// given.
    names: SecretNames,
    /// Whether the records compare a bundled server's code.
    code: CodeCompared,
}

impl<'q, 'a> Setup<'q, 'a> {
    /// A setup with nothing answered of the package `identity` and `manifest`, whose records
    /// compare a bundled server's code as `code` says, which proposes a secret name for every
    /// input the agent's servers may ask, in the manifest's order, before any question, so that
    /// an earlier server's name question already knows a later server's proposals.
    fn new(
        cx: &'q Context,
        (identity, manifest, code): (&'a Identity, &Manifest, CodeCompared),
        config: Option<&'a Configuration>,
        context: &'a PromptContext,
        secrets: &'a Secrets,
        memo: &'a ReadMemo,
    ) -> Self {
        let mut proposed = Proposed::new(config);
        let mut proposals = BTreeMap::new();
        for (name, server) in &manifest.mcp_servers {
            let Ok(effective) = effective_server(server, None) else {
                continue;
            };
            for (input, _) in asked_inputs(&effective.inputs) {
                let index = proposals.len();
                let proposal = proposed.secret(identity, name.as_str(), input);
                proposals.insert((name.clone(), input.to_owned()), (proposal, index));
            }
        }
        let names = command_names(config, proposals.values().cloned());
        Self {
            cx,
            identity,
            config,
            context,
            secrets,
            memo,
            chosen: BTreeMap::new(),
            skipped: Vec::new(),
            prompted: Prompted::default(),
            proposed,
            proposals,
            names,
            code,
        }
    }

    /// Asks about each server, then the variables and the target, those `scope` keeps; a scope of
    /// gaps keeps the target as it is.
    async fn ask(
        mut self,
        manifest: &Manifest,
        agent: Option<&Located<AgentSettings>>,
        scope: &SetupScope,
    ) -> Result<Asked<'a>, OpError> {
        let asked: Vec<_> = manifest
            .mcp_servers
            .iter()
            .filter(|(name, _)| scope.asks_server(name.as_str()))
            .collect();
        // A walk over several servers counts them; one over a single server does not.
        let count = asked.len();
        for (place, (name, server)) in asked.into_iter().enumerate() {
            let of = (count > 1).then_some((place + 1, count));
            Box::pin(self.server(name, server, of)).await?;
        }
        let variables = ask_variables(self.cx, manifest, agent, scope)?;
        let target = match scope {
            SetupScope::All => {
                ask_target(
                    self.cx,
                    self.identity,
                    self.config,
                    agent,
                    (self.secrets, &self.names),
                )
                .await?
            }
            SetupScope::Gaps { .. } => TargetChoice::Kept(
                agent
                    .and_then(|agent| agent.value.target.as_ref())
                    .map(|target| target.value.clone()),
            ),
        };
        Ok(Asked {
            chosen: self.chosen,
            skipped: self.skipped,
            prompted: self.prompted,
            proposed: self.proposed,
            names: self.names,
            variables,
            target,
        })
    }

    /// Asks what the server `name`, the `of`th of the servers the walk asks about, uses, its new
    /// values when those are chosen, and whether to allow it.
    async fn server(
        &mut self,
        name: &ServerName,
        server: &McpServer,
        of: Option<(usize, usize)>,
    ) -> Result<(), OpError> {
        let (cx, identity, config) = (self.cx, self.identity, self.config);
        let (picked, heading) = choose(cx, identity, name, server, config, of)?;
        match picked {
            None => self.skipped.push(name.clone()),
            Some(Picked::Saved(saved)) => {
                let configuration = &config
                    .and_then(|config| config.mcp.get(&saved))
                    .ok_or_else(|| OpError::new(ErrorCode::Interrupted, "nothing was written"))?
                    .value;
                let (planned, record) = check_configuration(
                    cx,
                    name,
                    server,
                    &saved,
                    configuration,
                    config,
                    self.code,
                )?;
                let proposal =
                    propose_allowance(identity, &planned, record, replacement_of(configuration));
                confirm(cx, &proposal.view, Some(&heading.part))?;
                self.chosen.insert(
                    name.clone(),
                    Chosen::Saved {
                        name: saved,
                        record: Box::new(proposal.record),
                    },
                );
            }
            Some(Picked::New) => self.new_configuration(name, server, heading).await?,
        }
        Ok(())
    }

    /// Asks the inputs of the server `name` for a new configuration, checks the answers, and
    /// asks whether to allow it.
    async fn new_configuration(
        &mut self,
        name: &ServerName,
        server: &McpServer,
        heading: Arc<Heading>,
    ) -> Result<(), OpError> {
        let (cx, identity, config) = (self.cx, self.identity, self.config);
        let mcp_name = self.proposed.mcp(identity, name.as_str());
        let mut planned = new_server(name, server, config, &mcp_name)?;
        // The required inputs first, then the optional ones, which may be left unset.
        let mut unanswered: Vec<_> = planned
            .inputs
            .iter()
            .filter(|(_, input)| input.source == InputValueSource::Missing)
            .collect();
        unanswered.sort_by_key(|(_, input)| !input.decl.is_required);
        let missing: Vec<_> = unanswered
            .into_iter()
            .map(|(input, planned_input)| {
                let key = (name.clone(), input.clone());
                let (proposal, index) = self.proposals.get(&key).cloned().unwrap_or_else(|| {
                    // Not an input the setup proposed for: numbered past every proposal.
                    let index = self.proposals.len();
                    let proposal = self.proposed.secret(identity, name.as_str(), input);
                    self.proposals.insert(key, (proposal.clone(), index));
                    (proposal, index)
                });
                missing_input(
                    &planned,
                    input,
                    &planned_input.decl,
                    Arc::clone(&heading),
                    index,
                    proposal,
                )
            })
            .collect();
        let answers = prompt_inputs(
            cx,
            &missing,
            self.context,
            self.secrets,
            self.memo,
            &mut self.names,
        )
        .await?;
        // Nothing to ask, or every input was optional and left unset: the server runs
        // with what its package gives.
        let Some(given) = answers.inputs.get(name) else {
            return Ok(());
        };
        // The answers pass the `${` check of every harness a run may use, before
        // anything is allowed or saved; what one harness would rewrite waits for the run,
        // which knows its harness.
        let expanded_by = expanding_adapter().map(pandra_harness::Adapter::display_name);
        check_answers(&planned, given, expanded_by, Undeliverable::default())?;
        for (input, source) in given {
            if let Some(planned_input) = planned.inputs.get_mut(input) {
                planned_input.source = source.clone();
            }
        }
        let expanded = expand_in(&planned.execution, &planned.inputs, "").ok();
        // The question shows the URL and arguments the answers make, which the record allows.
        planned.display.destination = destination_of(
            &planned.execution,
            planned.method.as_str(),
            expanded.as_ref(),
            &planned.inputs,
        );
        let record = record_of(
            &planned.server_identity,
            &planned.execution,
            &planned.inputs,
            expanded.as_ref(),
            self.code,
        );
        let proposal = propose_allowance(identity, &planned, record, None);
        confirm(cx, &proposal.view, Some(&heading.part))?;
        self.prompted.provided.extend(answers.provided);
        self.prompted.inputs.extend(answers.inputs);
        self.prompted.saves.extend(answers.saves);
        self.prompted.warnings.extend(answers.warnings);
        self.chosen.insert(
            name.clone(),
            Chosen::New {
                server: Box::new(planned),
                record: Box::new(proposal.record),
            },
        );
        Ok(())
    }
}

/// What the user chose for a server.
enum Picked {
    Saved(String),
    New,
}

/// Asks which saved MCP configuration the server `name`, the `of`th the walk asks about, uses,
/// or new values; `None` skips it. The question's context is the server's heading, which it
/// returns for the questions of new values to continue under.
fn choose(
    cx: &Context,
    identity: &Identity,
    name: &ServerName,
    server: &McpServer,
    config: Option<&Configuration>,
    of: Option<(usize, usize)>,
) -> Result<(Option<Picked>, Arc<Heading>), OpError> {
    let fitting: Vec<String> = fitting_configurations(server, config)
        .into_iter()
        .map(|(saved, _)| saved)
        .collect();
    let rows: Vec<String> = fitting
        .iter()
        .map(|saved| format!("Use {}", Untrusted(saved)))
        .chain(["New values".to_owned(), "Skip".to_owned()])
        .collect();
    // The server, its method, and the inputs it needs, as a run's missing input shows them, so
    // the choice is made knowing what the values are for.
    let heading = if let Ok(effective) = effective_server(server, None) {
        // Nothing is answered yet, so each input shows as its default or its placeholder.
        let shown = display(&effective, None, &BTreeMap::new());
        server_heading(identity, name, &shown, &asked_inputs(&effective.inputs), of)
    } else {
        // A default method that cannot run here still says which server it is.
        let what = server.registry.as_ref().map_or_else(
            || server.default.as_str().to_owned(),
            |registry| registry.name.clone(),
        );
        let server_name = name;
        let (name, what) = (Untrusted(name.as_str()), Untrusted(what));
        Heading::named(
            format!(
                "MCP server \"{name}\" of {} ({what})",
                Untrusted(identity.to_string())
            ),
            format!("{name} ({what})"),
            server_name,
            of,
        )
    };
    let about = About {
        part: Some(&heading.part),
        ..About::default()
    };
    let message = about.asked(Some(&heading.text()), None, "Which values does it use?");
    let picked = match select(cx, message, &rows)? {
        index if index < fitting.len() => Some(Picked::Saved(fitting[index].clone())),
        index if index == fitting.len() => Some(Picked::New),
        _ => None,
    };
    Ok((picked, heading))
}

/// The inputs of a server that new values may ask, as its heading lists them: the required
/// ones, then the optional ones without a value.
fn asked_inputs(inputs: &BTreeMap<String, InputDecl>) -> Vec<(&str, &InputDecl)> {
    let mut asked: Vec<(&str, &InputDecl)> = inputs
        .iter()
        .filter(|(_, decl)| decl.is_required || (decl.fixed.is_none() && decl.default.is_none()))
        .map(|(input, decl)| (input.as_str(), decl))
        .collect();
    asked.sort_by_key(|(_, decl)| !decl.is_required);
    asked
}

/// The server `name` as new values would make it: its default method, with inputs from the
/// package only, to be answered, under the new MCP configuration `mcp_name`.
fn new_server(
    name: &ServerName,
    server: &McpServer,
    config: Option<&Configuration>,
    mcp_name: &str,
) -> Result<PlannedServer, OpError> {
    let effective = effective_server(server, None).map_err(|_| {
        OpError::new(
            ErrorCode::UsageError,
            format!(
                "MCP server \"{}\" has no method Pandra can run",
                Untrusted(name.as_str())
            ),
        )
    })?;
    let inputs = planned_inputs(&effective.inputs, None, config);
    Ok(effective.unanswered(name, server, inputs, mcp_name))
}

/// A warning for each required secret variable that neither the agent's settings nor the
/// environment set: setup never asks for a secret, and a run would fail without it.
fn unset_secrets(
    cx: &Context,
    identity: &str,
    manifest: &Manifest,
    agent: Option<&Located<AgentSettings>>,
) -> Vec<Issue> {
    manifest
        .env
        .iter()
        .filter(|(var, declaration)| {
            declaration.is_secret
                && declaration.is_required
                && agent.is_none_or(|agent| !agent.value.env.contains_key(var.as_str()))
                && cx.env_vars().get(var.as_str()).is_none()
        })
        .map(|(var, _)| Issue {
            code: IssueCode::EnvMissing,
            message: format!(
                "secret variable {var} is not set: setup does not ask for secrets; use `pandra config set --agent <agent> --secret NAME env.{var}`",
                var = var.as_str()
            ),
            details: Some(json!({ "variable": var.as_str(), "agent": identity })),
        })
        .collect()
}

/// Asks for each variable the agent declares that is not secret and that `scope` asks, showing
/// its current value; an empty answer keeps it. A secret variable is set with
/// `config set --secret`.
fn ask_variables(
    cx: &Context,
    manifest: &Manifest,
    agent: Option<&Located<AgentSettings>>,
    scope: &SetupScope,
) -> Result<Vec<(String, String)>, OpError> {
    let mut values = Vec::new();
    for (var, declaration) in &manifest.env {
        if declaration.is_secret || !scope.asks_variable(var.as_str()) {
            continue;
        }
        let current = agent
            .and_then(|agent| agent.value.env.get(var.as_str()))
            .map_or_else(
                || "not set".to_owned(),
                |located| match &located.value {
                    ValueSpec::Literal(value) => format!("\"{}\"", Untrusted(value)),
                    ValueSpec::Secret { name, .. } => format!("secret {}", name.as_str()),
                },
            );
        let required = if declaration.is_required {
            "required"
        } else {
            "optional"
        };
        let description = declaration
            .description
            .as_deref()
            .map(|description| Untrusted(description).to_string());
        let hint = description.as_ref().map_or_else(
            || required.to_owned(),
            |description| format!("{description} · {required}"),
        );
        // The framing holds no value, so the current one stays in the message alone.
        let question = "Value (empty keeps it)";
        let about = About {
            part: None,
            hint: Some(&hint),
            kind: ItemKind::Variable,
        };
        let text = Question::Text {
            message: format!(
                "Variable {} ({required}){}\nValue (now {current}; empty keeps it)",
                var.as_str(),
                description.map_or_default(|description| format!(": {description}"))
            ),
            default: None,
            initial: String::new(),
            check: TextCheck::Any,
        };
        let answer = ask_question(
            cx,
            &text,
            about.framing(Some(var.as_str()), question).as_ref(),
        )?;
        match answer {
            Answer::Text(text) if text.is_empty() => {}
            Answer::Text(text) => values.push((var.as_str().to_owned(), text)),
            _ => return Err(cancelled()),
        }
    }
    Ok(values)
}
