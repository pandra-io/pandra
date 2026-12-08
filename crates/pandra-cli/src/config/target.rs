//! `pandra config target`: the arguments, the requests they make, and how the results are shown.

use std::io;
use std::process::ExitCode;
use std::str::FromStr as _;

use clap::Subcommand;
use pandra_ops::{
    Force, TargetRemoveRequest, TargetSetRequest, TargetUnuseRequest, TargetUseRequest,
};
use pandra_package::{Escaped, Untrusted};
use pandra_protocol::{
    Effort, HarnessKind, LoginMethod, TargetListDocument, TargetRemoveDocument, TargetSetDocument,
    TargetUnuseDocument, TargetUseDocument,
};
use tokio::runtime::Runtime;

use super::{toml_literal, unuse_line};
use crate::args::Cli;
use crate::execute::execute;
use crate::logs::Inert;
use crate::output;
use crate::render::{Shown, Style, json_or_warnings, listing};

use super::{unset_lines, used_by_cell};

/// The subcommands of `pandra config target`.
#[derive(Debug, Subcommand)]
pub(crate) enum TargetCommand {
    /// Create or change a target.
    Set {
        /// The target.
        name: String,
        /// The harness; required to create a target, and asked for on a terminal.
        #[arg(long, add = crate::completion::harnesses())]
        harness: Option<HarnessKind>,
        /// The model provider.
        #[arg(long)]
        provider: Option<String>,
        /// The model.
        #[arg(long)]
        model: Option<String>,
        /// The reasoning effort.
        #[arg(long)]
        effort: Option<Effort>,
        /// An argument for the harness, repeated in order; the list replaces the target's.
        #[arg(long = "arg", value_name = "ARG", allow_hyphen_values = true)]
        args: Vec<String>,
        /// A harness feature, repeated; the list replaces the target's.
        #[arg(long = "harness-feature", value_name = "FEATURE")]
        harness_features: Vec<String>,
        /// How the credential logs in: api-key, subscription, or gateway.
        #[arg(long, value_name = "METHOD", value_parser = Inert(LoginMethod::from_str))]
        login: Option<LoginMethod>,
        /// The gateway's base URL, written beside its credential.
        #[arg(long, value_name = "URL")]
        base_url: Option<String>,
        /// The credential's secret, with --login or the method a terminal asks for; with --login
        /// alone, a terminal asks for it.
        #[arg(long, value_name = "SECRET")]
        secret: Option<String>,
    },
    /// Choose the target runs use.
    ///
    /// Sets the default target, or with --agent the target of one agent.
    Use {
        /// The target.
        name: String,
        /// The agent whose runs use it: a name such as reviewer, a project directory such
        /// as ., or a remote identity such as ghcr.io/acme/reviewer.
        #[arg(long, value_name = "AGENT")]
        agent: Option<String>,
    },
    /// Stop using a target.
    ///
    /// Removes the default target, or with --agent the target of one agent.
    Unuse {
        /// The agent whose own target to remove: a name such as reviewer, a project
        /// directory such as ., or a remote identity such as ghcr.io/acme/reviewer.
        #[arg(long, value_name = "AGENT")]
        agent: Option<String>,
    },
    /// List the targets.
    ///
    /// A * after a name marks the default target, and (harness) marks a provider, model, or
    /// effort the target leaves to the harness to choose.
    #[command(visible_alias = "ls")]
    List,
    /// Remove a target.
    #[command(visible_alias = "rm")]
    Remove {
        /// The target.
        name: String,
        /// Also remove each key that names the target.
        #[arg(short = 'f', long)]
        force: bool,
    },
}

/// Runs a subcommand of `pandra config target`.
pub(super) fn config_target(
    cli: &Cli,
    runtime: &Runtime,
    command: &TargetCommand,
) -> io::Result<ExitCode> {
    match command {
        TargetCommand::Set {
            name,
            harness,
            provider,
            model,
            effort,
            args,
            harness_features,
            login,
            base_url,
            secret,
        } => execute(
            cli,
            |cx| {
                let mut request = TargetSetRequest {
                    name: name.clone(),
                    harness: *harness,
                    provider: provider.clone(),
                    model: model.clone(),
                    effort: *effort,
                    args: (!args.is_empty()).then(|| args.clone()),
                    harness_features: (!harness_features.is_empty())
                        .then(|| harness_features.clone()),
                    login: *login,
                    base_url: base_url.clone(),
                    secret: None,
                };
                request.secret = secret
                    .as_deref()
                    .map(|text| pandra_ops::target_secret(cx, &request, text))
                    .transpose()?;
                runtime.block_on(pandra_ops::config_target_set(cx, request))
            },
            render_target_set,
        ),
        TargetCommand::Use { name, agent } => execute(
            cli,
            |cx| {
                let request = TargetUseRequest {
                    name: name.clone(),
                    agent: agent.clone(),
                };
                runtime.block_on(pandra_ops::config_target_use(cx, request))
            },
            render_target_use,
        ),
        TargetCommand::Unuse { agent } => execute(
            cli,
            |cx| {
                let request = TargetUnuseRequest {
                    agent: agent.clone(),
                };
                runtime.block_on(pandra_ops::config_target_unuse(cx, request))
            },
            render_target_unuse,
        ),
        TargetCommand::List => execute(
            cli,
            |cx| runtime.block_on(pandra_ops::config_target_ls(cx)),
            render_target_ls,
        ),
        TargetCommand::Remove { name, force } => execute(
            cli,
            |cx| {
                let request = TargetRemoveRequest {
                    name: name.clone(),
                    force: if *force { Force::Yes } else { Force::No },
                };
                runtime.block_on(pandra_ops::config_target_rm(cx, request))
            },
            render_target_rm,
        ),
    }
}

/// Shows `config target set`.
pub(crate) fn render_target_set(style: Style, document: &TargetSetDocument) -> io::Result<()> {
    let Shown::Text = json_or_warnings(style, document, &document.warnings)? else {
        return Ok(());
    };
    if let Some(credential) = document
        .target
        .credential
        .as_ref()
        .filter(|_| document.wrote_credential)
    {
        return output::stderr_text(&format!(
            "wrote env.{} = {{ secret = \"{}\" }} to targets.{} ({} {})\n",
            Untrusted(&credential.variable),
            Untrusted(&credential.secret),
            Untrusted(&document.target.name),
            Untrusted(&credential.provider),
            credential.login
        ));
    }
    let done = if document.created {
        "created"
    } else {
        "updated"
    };
    output::stderr_text(&format!(
        "target {} {done}\n",
        Untrusted(&document.target.name)
    ))
}

/// Shows `config target use`.
pub(crate) fn render_target_use(style: Style, document: &TargetUseDocument) -> io::Result<()> {
    let Shown::Text = json_or_warnings(style, document, &document.warnings)? else {
        return Ok(());
    };
    let name = Untrusted(&document.target);
    let line = match &document.agent {
        Some(identity) => format!("agents.\"{}\".target = \"{name}\"", Untrusted(identity)),
        None => format!("defaults.target = \"{name}\""),
    };
    output::stderr_text(&format!("{line}\n"))
}

/// Shows `config target unuse`: the key it removed with the target it named, or that the key was
/// not set.
pub(crate) fn render_target_unuse(style: Style, document: &TargetUnuseDocument) -> io::Result<()> {
    let Shown::Text = json_or_warnings(style, document, &document.warnings)? else {
        return Ok(());
    };
    let key = match &document.agent {
        Some(identity) => format!(
            "agents.{}.target",
            toml_literal(&serde_json::json!(identity))
        ),
        None => "defaults.target".to_owned(),
    };
    output::stderr_text(&format!(
        "{}\n",
        unuse_line(&key, document.removed.as_deref())
    ))
}

/// Shows `config target list` as a table: the default target marked ` *`, `(harness)` where the
/// target leaves the harness to choose, and what refers to each target.
pub(crate) fn render_target_ls(style: Style, document: &TargetListDocument) -> io::Result<()> {
    let Shown::Text = json_or_warnings(style, document, &document.warnings)? else {
        return Ok(());
    };
    let targets = &document.targets;
    let chosen = |value: Option<&str>| {
        value.map_or_else(|| "(harness)".to_owned(), |v| Escaped(v).to_string())
    };
    let rows = targets.iter().map(|listed| {
        let target = &listed.target;
        let mark = if listed.default { " *" } else { "" };
        [
            format!("{}{mark}", Escaped(&target.name)),
            target.harness.to_string(),
            // A gateway target names its provider through its credential.
            chosen(
                target
                    .provider
                    .as_deref()
                    .or_else(|| {
                        target
                            .credential
                            .as_ref()
                            .map(|credential| credential.provider.as_str())
                    })
                    .or(listed.harness_provider.as_deref()),
            ),
            chosen(target.model.as_deref()),
            target
                .effort
                .map_or_else(|| "(harness)".to_owned(), |effort| effort.to_string()),
            target.credential.as_ref().map_or_else(
                || "-".to_owned(),
                |credential| format!("{} {}", credential.login, Escaped(&credential.secret)),
            ),
            used_by_cell(&listed.used_by),
        ]
    });
    listing(
        style,
        targets
            .iter()
            .map(|listed| Escaped(&listed.target.name).to_string()),
        "No targets.\n",
        [
            "TARGET",
            "HARNESS",
            "PROVIDER",
            "MODEL",
            "EFFORT",
            "CREDENTIAL",
            "USED BY",
        ],
        rows,
        // The credential and the users are free text; the other columns stay whole.
        &[5, 6],
    )
}

/// Shows `config target remove`.
pub(crate) fn render_target_rm(style: Style, document: &TargetRemoveDocument) -> io::Result<()> {
    let Shown::Text = json_or_warnings(style, document, &document.warnings)? else {
        return Ok(());
    };
    output::stderr_text(&format!(
        "removed target {}\n{}",
        Untrusted(&document.removed),
        unset_lines(&document.unset)
    ))
}
