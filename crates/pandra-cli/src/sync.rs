//! `pandra sync`: the arguments, the request they make, and how the result is shown.

use std::fmt::Write as _;
use std::io;
use std::process::ExitCode;
use std::str::FromStr as _;

use clap::Args;
use pandra_ops::{LockfileMode, SyncRequest, fields_text, package_title};
use pandra_package::Untrusted;
use pandra_protocol::{Backend, HarnessKind, SyncDocument};
use tokio::runtime::Runtime;

use crate::args::Cli;
use crate::completion;
use crate::execute::execute;
use crate::logs::Inert;
use crate::output;
use crate::render::{Shown, Style, json_or_warnings, plural};

/// The arguments of `pandra sync`.
#[derive(Debug, Args)]
pub(crate) struct SyncArgs {
    /// The agent: a name such as reviewer, a digest, a project directory such as ., a
    /// package file, an installed remote reference such as ghcr.io/acme/reviewer:1.2.0, or a
    /// reference pinned to a digest or commit that a lockfile pins; the project in the current
    /// directory when absent. Sync never fetches a remote agent.
    #[arg(value_name = "AGENT", add = completion::refs())]
    pub(crate) reference: Option<String>,

    /// Prepare for this harness: claude-code, codex, pi, or antigravity.
    #[arg(long, value_name = "NAME", add = completion::harnesses())]
    pub(crate) harness: Option<HarnessKind>,

    /// Bring pandra.lock up to date first, for a local project.
    #[arg(long)]
    pub(crate) lock_update: bool,

    /// Fetch the project's sources and install the harness and tools, without building it.
    #[arg(long)]
    pub(crate) no_install_project: bool,

    /// Prepare for runs on the host, or in a microVM.
    #[arg(long, value_name = "host|vm", value_parser = Inert(Backend::from_str))]
    pub(crate) backend: Option<Backend>,
}

/// `pandra sync`.
pub(crate) fn sync(cli: &Cli, runtime: &Runtime, args: &SyncArgs) -> io::Result<ExitCode> {
    let request = SyncRequest {
        reference: args.reference.clone(),
        harness: args.harness,
        lockfile: if args.lock_update {
            LockfileMode::Update
        } else {
            LockfileMode::Frozen
        },
        no_install_project: args.no_install_project,
        member_preload: None,
        backend: args.backend,
    };
    execute(
        cli,
        |cx| runtime.block_on(pandra_ops::sync(cx, request)),
        render_sync,
    )
}

/// Shows what `pandra sync` did, one line per action and the summary, or the document with
/// `--json`; warnings go to standard error.
fn render_sync(style: Style, document: &SyncDocument) -> io::Result<()> {
    let Shown::Text = json_or_warnings(style, document, &document.warnings)? else {
        return Ok(());
    };
    output::stdout_text(&sync_text(document))
}

/// The lines of a sync: the sources, the installs, and what was prepared.
fn sync_text(document: &SyncDocument) -> String {
    let mut text = String::new();
    let sources = document.sources;
    let total = sources.fetched + sources.cached;
    if total > 0 {
        // Only what came over the network counts as fetched.
        let _ = writeln!(
            text,
            "Fetched {} ({} cached)",
            plural(sources.fetched, "source"),
            sources.cached
        );
    }
    let harness = document.harness.as_ref();
    if let Some(harness) = harness.filter(|harness| harness.installed) {
        let _ = writeln!(
            text,
            "Installed {}{}",
            harness.harness,
            version_of(harness.version.as_deref())
        );
    }
    if document.tools.iter().any(|tool| tool.installed) {
        text.push_str(
            "Downloaded the tool that reads 1Password, Bitwarden, and AWS Secrets Manager\n",
        );
    }
    // On the VM backend, the run starts the harness's Linux build.
    let prepared = match (&document.vm, harness) {
        (Some(vm), _) => vm.harness.as_ref().map(|harness| {
            format!(
                "{}{} (linux-arm64)",
                harness.name,
                version_of(harness.version.as_deref())
            )
        }),
        (None, Some(harness)) => Some(format!(
            "{}{}",
            harness.harness,
            version_of(harness.version.as_deref())
        )),
        (None, None) => None,
    };
    if let (Some(_), Some(digest), Some(prepared)) =
        (&document.environment, document.package_digest, prepared)
    {
        let mut rows = vec![("Harness:", prepared)];
        if let Some(reference) = &document.reference {
            rows.push(("Reference:", Untrusted(reference).to_string()));
        }
        rows.push(("Digest:", digest.to_string()));
        if let Some(vm) = &document.vm {
            if let Some(image) = &vm.image {
                rows.push(("Image:", Untrusted(image).to_string()));
            }
            if let Some(kernel) = &vm.kernel {
                rows.push(("Kernel:", kernel.clone()));
            }
        }
        let _ = writeln!(
            text,
            "Prepared {}\n{}",
            package_title(
                document.agent.as_deref().unwrap_or_default(),
                document.version.as_deref()
            ),
            fields_text(&rows)
        );
    }
    text
}

/// ` <version>`, or nothing for a program whose version `sync` did not read.
fn version_of(version: Option<&str>) -> String {
    version.map_or_default(|version| format!(" {version}"))
}

#[cfg(test)]
mod tests {
    use pandra_package::Digest;
    use pandra_protocol::{SyncEnvironment, SyncVm, VmHarnessDocument};

    use super::*;

    /// On the VM backend the harness row is the Linux build a run starts, and the image and the
    /// pinned kernel follow the digest.
    #[test]
    fn a_vm_sync_shows_its_parts() {
        let digest = Digest::sha256(b"package");
        let document = SyncDocument {
            agent: Some("reviewer".to_owned()),
            version: Some("1.2.0".to_owned()),
            package_digest: Some(digest),
            environment: Some(SyncEnvironment {
                environment_id: "e".to_owned(),
            }),
            backend: Backend::Vm,
            vm: Some(SyncVm {
                image: Some("ghcr.io/acme/dev:1".to_owned()),
                kernel: Some("6.18.65".to_owned()),
                harness: Some(VmHarnessDocument {
                    name: HarnessKind::ClaudeCode,
                    version: Some("2.1.311".to_owned()),
                }),
            }),
            ..SyncDocument::default()
        };

        assert_eq!(
            sync_text(&document),
            format!(
                "Prepared reviewer 1.2.0\n  Harness:  claude-code 2.1.311 (linux-arm64)\n  Digest:   {digest}\n  Image:    ghcr.io/acme/dev:1\n  Kernel:   6.18.65\n"
            )
        );
    }
}
