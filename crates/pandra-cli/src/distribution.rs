//! `pandra pull`, `pandra push`, and `pandra auth`: the arguments, the requests they make, and how
//! the results are shown.

use std::fmt::Write as _;
use std::io::{self, IsTerminal as _};
use std::process::ExitCode;

use clap::{Args, Subcommand};
use pandra_ops::{
    ConfiguredPolicy, Invocation, LockfileMode, LoginRequest, LogoutRequest, OpError,
    PasswordInput, PullRequest, PushRequest, PushSource, SkillNamespaces, approval_text,
    fields_text, package_title, pinned_reference, reference_rows, rows_and_summary, summary_fields,
};
use pandra_package::{Escaped, Untrusted};
use pandra_protocol::{
    AuthLoginDocument, AuthLogoutDocument, AuthStatusDocument, Backend, CredentialSourceKind,
    ErrorCode, Identity, PullDocument, PulledPackage, PushDocument, Replaced,
};
use pandra_secrets::SecretValue;
use tokio::runtime::Runtime;

use crate::args::Cli;
use crate::completion;
use crate::execute::execute;
use crate::output;
use crate::render::{Coloring, KvSection, Shown, Style, json_or_warnings};

/// The most bytes `--password-stdin` reads.
const PASSWORD_STDIN_MAX: u64 = 65_536;

/// The arguments of `pandra pull`.
#[derive(Debug, Args)]
pub(crate) struct PullArgs {
    /// A remote agent: an OCI reference with a tag or digest, such as
    /// ghcr.io/acme/reviewer:1.2.0, or a Git reference, such as github.com/acme/reviewer@v1.2.0.
    #[arg(value_name = "AGENT")]
    pub(crate) reference: String,
}

/// The arguments of `pandra push`.
#[derive(Debug, Args)]
pub(crate) struct PushArgs {
    /// The OCI registry and repository, with an optional tag.
    pub(crate) destination: String,
    /// Push a package in the store instead of the current project: a name such as
    /// reviewer, a digest, or a reference such as ghcr.io/acme/reviewer:1.2.0.
    #[arg(long, value_name = "AGENT", add = completion::refs())]
    pub(crate) from: Option<String>,
    /// Bring the project's lockfile up to date first.
    #[arg(long, conflicts_with = "from")]
    pub(crate) lock_update: bool,
}

/// The subcommands of `pandra auth`.
#[derive(Debug, Subcommand)]
pub(crate) enum AuthCommand {
    /// Log in to a registry.
    ///
    /// Checks the login and stores it in Pandra's own login file.
    Login {
        /// The registry host, such as `ghcr.io`, `localhost:5000`, or `oci://codeberg.org`.
        host: String,
        /// The user name; asked for on a terminal without it.
        #[arg(short = 'u', long)]
        username: Option<String>,
        /// Read the password from standard input, which must not be a terminal.
        #[arg(long)]
        password_stdin: bool,
    },
    /// Log out from a registry.
    ///
    /// Removes Pandra's own login for it.
    Logout {
        /// The registry host.
        host: String,
    },
    /// Show registry logins.
    ///
    /// Lists the registries with a login and where each comes from.
    Status,
}

/// Runs `pandra pull`.
pub(crate) fn pull(cli: &Cli, runtime: &Runtime, args: &PullArgs) -> io::Result<ExitCode> {
    // The step that approves the package depends on the context the pull ran in.
    execute(
        cli,
        |cx| {
            let request = PullRequest {
                reference: args.reference.clone(),
            };
            let document = runtime.block_on(pandra_ops::pull(cx, request))?;
            let agent = &document.pulled.package.agent;
            let runs_on = (
                pandra_ops::configured_backend(cx, agent, None),
                pandra_ops::configured_policy(cx, agent),
            );
            Ok(((pandra_ops::invocation(cx), runs_on), document))
        },
        |style, ((invocation, backend), document)| {
            render_pull(style, document, (*invocation, *backend))
        },
    )
}

/// Runs `pandra push`.
pub(crate) fn push(cli: &Cli, runtime: &Runtime, args: &PushArgs) -> io::Result<ExitCode> {
    execute(
        cli,
        |cx| {
            let source = match &args.from {
                Some(reference) => PushSource::Stored {
                    reference: reference.clone(),
                },
                None => PushSource::Project {
                    lockfile: if args.lock_update {
                        LockfileMode::Update
                    } else {
                        LockfileMode::Frozen
                    },
                },
            };
            let request = PushRequest {
                destination: args.destination.clone(),
                source,
            };
            runtime.block_on(pandra_ops::push(cx, request))
        },
        render_push,
    )
}

/// Runs a subcommand of `pandra auth`.
pub(crate) fn auth(cli: &Cli, runtime: &Runtime, command: &AuthCommand) -> io::Result<ExitCode> {
    match command {
        AuthCommand::Login {
            host,
            username,
            password_stdin,
        } => execute(
            cli,
            |cx| {
                let password = if *password_stdin {
                    PasswordInput::Stdin(read_password_stdin()?)
                } else {
                    PasswordInput::Prompt
                };
                let request = LoginRequest {
                    host: host.clone(),
                    username: username.clone(),
                    password,
                };
                runtime.block_on(pandra_ops::auth_login(cx, request))
            },
            render_auth_login,
        ),
        AuthCommand::Logout { host } => execute(
            cli,
            |cx| {
                let request = LogoutRequest { host: host.clone() };
                runtime.block_on(pandra_ops::auth_logout(cx, request))
            },
            render_auth_logout,
        ),
        AuthCommand::Status => execute(
            cli,
            |cx| runtime.block_on(pandra_ops::auth_status(cx)),
            render_auth_status,
        ),
    }
}

/// The password on standard input, which must be a pipe or a file: bounded, UTF-8, and held only
/// as a secret.
fn read_password_stdin() -> Result<SecretValue, OpError> {
    let stdin = io::stdin();
    if stdin.is_terminal() {
        return Err(OpError::usage(
            "--password-stdin reads a pipe or a file, not the terminal",
        ));
    }
    let bytes = pandra_fs::read_capped(stdin.lock(), PASSWORD_STDIN_MAX)
        .map_err(|error| {
            OpError::new(
                ErrorCode::IoError,
                format!("cannot read the password from standard input: {error}"),
            )
        })?
        .ok_or_else(|| {
            OpError::usage("the password on standard input is longer than 65536 bytes")
        })?;
    let text = String::from_utf8(bytes)
        .map_err(|_| OpError::usage("the password on standard input is not UTF-8"))?;
    Ok(SecretValue::new(text))
}

/// Shows what `pull` fetched: the package, its reference and digest with the approval summary in
/// one block, which ends with where `backend` runs it, and whether it is approved, with the step
/// that approves it as `invocation` may take it.
pub(crate) fn render_pull(
    style: Style,
    document: &PullDocument,
    (invocation, (backend, policy)): (Invocation, (Backend, ConfiguredPolicy)),
) -> io::Result<()> {
    let Shown::Text = json_or_warnings(style, document, &document.warnings)? else {
        return Ok(());
    };
    let pulled = &document.pulled.package;
    let unchanged = if pulled.unchanged { " (unchanged)" } else { "" };
    let title = format!(
        "Pulled {}{unchanged}",
        package_title(&pulled.summary.name, pulled.summary.version.as_deref())
    );
    output::stdout_text(&pulled_block(
        &title,
        &pulled.reference,
        (pulled, document.pulled.replaced.as_ref()),
        (invocation, (backend, policy)),
        style.stdout,
    ))
}

/// The block `pull` prints for `pulled` under `title`: `reference` as `Reference:`, `Digest:`
/// unless the reference ends with it, `Replaced:` with the installed reference it replaced, the
/// summary with where `backend` runs the agent, and after a blank line the approval state.
pub(crate) fn pulled_block(
    title: &str,
    reference: &str,
    (pulled, replaced): (&PulledPackage, Option<&Replaced>),
    (invocation, (backend, policy)): (Invocation, (Backend, ConfiguredPolicy)),
    coloring: Coloring,
) -> String {
    let summary = &pulled.summary;
    // The pinned reference as `pull` itself forms it: a revision means a Git package.
    let identity = match pulled.revision {
        Some(_) => Identity::Git(pulled.agent.clone()),
        None => Identity::Oci(pulled.agent.clone()),
    };
    let pinned = pinned_reference(
        &identity,
        &pulled.package_digest,
        pulled.revision.as_deref(),
    );
    let mut rows = reference_rows(reference, &pulled.package_digest);
    if let Some(replaced) = replaced {
        rows.push(("Replaced:", replaced.shown()));
    }
    format!(
        "{title}\n{}\n\n{}\n",
        rows_and_summary(&summary_fields(&rows), summary, backend, policy),
        approval_text(
            &pulled.approval,
            &pinned,
            &SkillNamespaces::from_summary(summary),
            invocation,
            coloring
        )
    )
}

/// Shows what `push` published.
pub(crate) fn render_push(style: Style, document: &PushDocument) -> io::Result<()> {
    let Shown::Text = json_or_warnings(style, document, &document.warnings)? else {
        return Ok(());
    };
    let pushed = &document.pushed;
    output::stdout_text(&format!(
        "Pushed {}\n{}\n",
        package_title(&pushed.name, Some(&pushed.version)),
        fields_text(&[
            ("From:", Escaped(&pushed.from).to_string()),
            ("To:", Untrusted(&pushed.to).to_string()),
            ("Digest:", pushed.package_digest.to_string()),
        ])
    ))
}

/// Shows the login `auth login` stored.
pub(crate) fn render_auth_login(style: Style, document: &AuthLoginDocument) -> io::Result<()> {
    let Shown::Text = json_or_warnings(style, document, &document.warnings)? else {
        return Ok(());
    };
    output::stdout_text(&format!(
        "Logged in to {} as {}\n",
        Untrusted(&document.login.host),
        Untrusted(&document.login.username)
    ))
}

/// Shows what `auth logout` removed, and whether Docker's credentials still apply.
pub(crate) fn render_auth_logout(style: Style, document: &AuthLogoutDocument) -> io::Result<()> {
    let Shown::Text = json_or_warnings(style, document, &document.warnings)? else {
        return Ok(());
    };
    let logout = &document.logout;
    let host = Untrusted(&logout.host);
    let mut text = if logout.removed {
        format!("Removed the login for {host}\n")
    } else {
        format!("No login for {host} was stored by pandra\n")
    };
    if logout.docker_still_applies {
        let _ = writeln!(text, "Docker credentials for {host} still apply");
    } else if logout.docker_may_apply {
        let _ = writeln!(text, "Docker credentials for {host} may apply");
    }
    output::stdout_text(&text)
}

/// Shows where each registry's login comes from.
pub(crate) fn render_auth_status(style: Style, document: &AuthStatusDocument) -> io::Result<()> {
    let Shown::Text = json_or_warnings(style, document, &document.warnings)? else {
        return Ok(());
    };
    let mut section = KvSection::new("", 3);
    for entry in &document.registries {
        let source = match (entry.source, &entry.helper) {
            (CredentialSourceKind::PandraFile, _) => "Pandra's file".to_owned(),
            (CredentialSourceKind::DockerHelper, Some(helper)) => {
                format!(
                    "Docker credential helper {}",
                    Untrusted(helper.trim_prefix("docker-credential-"))
                )
            }
            (CredentialSourceKind::DockerHelper, None) => "Docker credential helper".to_owned(),
            (CredentialSourceKind::DockerAuths, _) => "Docker's auths".to_owned(),
        };
        let user = entry
            .username
            .as_ref()
            .map_or_default(|user| format!(" (user {})", Untrusted(user)));
        section.push(
            Untrusted(&entry.host).to_string(),
            format!("{source}{user}"),
        );
    }
    let mut text = String::new();
    section.write_to(&mut text);
    if document.helpers_not_listed {
        text.push_str(
            "Docker credential helpers configured with credsStore may cover hosts not listed here\n",
        );
    }
    if text.is_empty() {
        return output::stderr_text("No registry logins.\n");
    }
    output::stdout_text(&text)
}

#[cfg(test)]
mod tests {
    use pandra_package::Digest;
    use pandra_protocol::{ApprovalDetail, ApprovalState, ApprovalSummary};

    use super::*;

    #[test]
    fn an_empty_summary_says_where_the_agent_runs_before_the_state() {
        let digest = Digest::sha256(b"package");
        let pulled = PulledPackage {
            reference: "ghcr.io/acme/reviewer:1.2.0".to_owned(),
            agent: "ghcr.io/acme/reviewer".to_owned(),
            package_digest: digest,
            revision: None,
            unchanged: false,
            summary: ApprovalSummary {
                name: "reviewer".to_owned(),
                version: Some("1.2.0".to_owned()),
                source: "ghcr.io/acme/reviewer:1.2.0".to_owned(),
                package_digest: digest,
                description: None,
                skills: Vec::new(),
                removed: Vec::new(),
                hooks: Vec::new(),
                servers: Vec::new(),
                secrets: Vec::new(),
            },
            approval: ApprovalDetail {
                state: ApprovalState::NotApproved,
                approved_digest: None,
                approved_at: None,
                changes: Vec::new(),
            },
        };

        let block = pulled_block(
            "Pulled reviewer 1.2.0",
            "ghcr.io/acme/reviewer:1.2.0",
            (&pulled, None),
            (
                Invocation::TopLevel,
                (Backend::Host, ConfiguredPolicy::Unset),
            ),
            Coloring::Off,
        );

        assert_eq!(
            block,
            format!(
                "Pulled reviewer 1.2.0
  Reference:             ghcr.io/acme/reviewer:1.2.0
  Digest:                {digest}
  Runs on:               the host as you; --backend vm runs it in a VM

Needs approval:
  To approve:
    pandra agent trust ghcr.io/acme/reviewer@{digest}
"
            )
        );
    }
}
