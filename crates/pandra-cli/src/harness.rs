//! `pandra harness`: its targets, the operations it runs, and what it prints.

use std::env;
use std::ffi::OsString;
use std::fmt::Write as _;
use std::io;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::str::FromStr as _;
use std::sync::atomic::Ordering;

use clap::Subcommand;
use pandra_ops::{
    Context, HARNESS_COLUMNS, HarnessLoginRequest, HarnessTarget, InstallRequest, OpError,
    Platform, UseRequest, absolute_path, harness_cells, pandra_words, release_version,
};
use pandra_package::{Escaped, ShownCommand, Untrusted};
use pandra_protocol::{
    CommandLine, HarnessInUse, HarnessInstallDocument, HarnessKind, HarnessListDocument,
    HarnessRemoveDocument, HarnessUnuseDocument, HarnessUseDocument, InUse, InstallationSource,
    Issue, IssueCode,
};
use tokio::runtime::Runtime;

use crate::args::Cli;
use crate::execute::{execute, execute_with_partial_exit};
use crate::logs::Inert;
use crate::output;
use crate::render::{self, Format, Style};
use crate::signals;

/// The subcommands of `pandra harness`. Targets are `NAME[@VERSION]`, parsed by the command so
/// that a version that is not exact is reported in the specification's words.
#[derive(Debug, Subcommand)]
pub(crate) enum HarnessCommand {
    /// Install harnesses.
    ///
    /// Installs exact versions, the newest stable release, or the versions the configuration pins.
    Install {
        /// claude-code, codex, pi, or antigravity, each with an optional @VERSION.
        #[arg(
            value_name = "NAME[@VERSION]",
            required_if_eq("platform", "linux-arm64")
        )]
        targets: Vec<String>,
        /// Install the build for the VM backend's guest instead of this machine's: linux-arm64.
        #[arg(long, value_name = "PLATFORM", value_parser = Inert(Platform::from_str))]
        platform: Option<Platform>,
    },
    /// Use a harness version or program in every run.
    ///
    /// Writes the version, or with --path the program, that runs use; installs nothing.
    Use {
        /// claude-code, codex, pi, or antigravity, with @VERSION to use that version.
        #[arg(value_name = "NAME[@VERSION]")]
        target: String,
        /// Use this program instead of a managed version.
        #[arg(long, value_name = "PATH")]
        path: Option<PathBuf>,
    },
    /// Stop pinning a harness.
    ///
    /// Removes the version or program that harness use wrote, so runs use the harness on PATH or
    /// the newest managed version.
    Unuse {
        /// claude-code, codex, pi, or antigravity.
        #[arg(value_name = "NAME")]
        name: String,
    },
    /// Sign in to a harness.
    ///
    /// Starts the harness's own sign-in on this terminal, with the installation runs use; the
    /// login it stores is the one runs reuse. On a terminal it asks how to sign in, when the
    /// harness offers more than one way.
    Login {
        /// claude-code, codex, pi, or antigravity.
        #[arg(value_name = "NAME")]
        name: String,
        /// The provider to sign in to, which Pi needs.
        #[arg(long, value_name = "PROVIDER")]
        provider: Option<String>,
        /// Options for the harness's sign-in, after --.
        #[arg(last = true, value_name = "ARGS")]
        args: Vec<OsString>,
    },
    /// List harness installations.
    ///
    /// Lists the managed harnesses and the harnesses on PATH.
    #[command(visible_alias = "ls")]
    List,
    /// Remove a managed harness version.
    #[command(visible_alias = "rm")]
    Remove {
        /// claude-code, codex, pi, or antigravity, with the @VERSION to remove.
        #[arg(value_name = "NAME@VERSION")]
        target: String,
        /// Remove the build for the VM backend's guest: linux-arm64.
        #[arg(long, value_name = "PLATFORM", value_parser = Inert(Platform::from_str))]
        platform: Option<Platform>,
    },
}

/// Runs `pandra harness`.
pub(crate) fn harness(
    cli: &Cli,
    runtime: &Runtime,
    command: &HarnessCommand,
) -> io::Result<ExitCode> {
    match command {
        HarnessCommand::Install { targets, platform } => execute(
            cli,
            |cx| {
                let targets = targets
                    .iter()
                    .map(|target| parse_target(target, "harness install"))
                    .collect::<Result<Vec<_>, _>>()?;
                // The step the output ends with uses the configuration file this command used.
                let request = InstallRequest {
                    targets,
                    platform: *platform,
                };
                let document = runtime.block_on(pandra_ops::harness_install(cx, &request))?;
                Ok((pandra_words(cx), document))
            },
            |style, (words, document)| install(style, words, document),
        ),
        HarnessCommand::Use { target, path } => execute(
            cli,
            |cx| {
                let request = use_request(target, path.as_deref(), cx)?;
                runtime.block_on(pandra_ops::harness_use(cx, &request))
            },
            used,
        ),
        HarnessCommand::Unuse { name } => execute(
            cli,
            |cx| {
                let harness = bare_target(name, "harness unuse")?;
                Ok((
                    harness,
                    runtime.block_on(pandra_ops::harness_unuse(cx, harness))?,
                ))
            },
            |style, (harness, document)| unused(style, document, *harness),
        ),
        HarnessCommand::Login {
            name,
            provider,
            args,
        } => execute_with_partial_exit(
            cli,
            |cx| {
                if cli.json {
                    return Err(OpError::usage("`harness login` has no JSON output"));
                }
                let request = HarnessLoginRequest {
                    harness: bare_target(name, "harness login")?,
                    provider: provider.clone(),
                    args: args.clone(),
                };
                let outcome = runtime.block_on(pandra_ops::harness_login(cx, &request));
                signals::EDITING.store(false, Ordering::SeqCst);
                outcome
            },
            // The harness's own screen was the output.
            |_, outcome| Ok(ExitCode::from(outcome.exit_code)),
            |_, _| Ok(()),
        ),
        HarnessCommand::List => execute(cli, |cx| runtime.block_on(pandra_ops::harness_ls(cx)), ls),
        HarnessCommand::Remove { target, platform } => {
            // The version is exact, so the argument names the removal as it is.
            let mut removed = target.replacen('@', " ", 1);
            if let Some(name) = platform.and_then(Platform::name) {
                let _ = write!(removed, " ({name})");
            }
            execute(
                cli,
                |cx| {
                    let target = parse_target(target, "harness remove")?;
                    let Some(version) = &target.version else {
                        return Err(OpError::usage(
                            "`harness remove` needs NAME@VERSION, such as claude-code@2.1.317",
                        ));
                    };
                    runtime.block_on(pandra_ops::harness_rm(cx, target.kind, version, *platform))
                },
                |style, document| rm(style, document, &removed),
            )
        }
    }
}

/// Splits `NAME[@VERSION]` at the first `@`; `command` names the command in the message of a
/// version that is not exact.
fn parse_target(text: &str, command: &str) -> Result<HarnessTarget, OpError> {
    let (name, version) = match text.split_once('@') {
        Some((name, version)) => (name, Some(version)),
        None => (text, None),
    };
    let kind: HarnessKind = name.parse().map_err(|_| {
        let names: Vec<&str> = HarnessKind::ALL.iter().map(|kind| kind.as_str()).collect();
        OpError::usage(format!(
            "{} is not a harness; the harnesses are {}",
            Escaped(name),
            names.join(", ")
        ))
    })?;
    let version = version
        .map(|version| {
            if version.contains(['-', '+']) {
                return Err(OpError::usage(format!(
                    "`{command}` takes a release version such as claude-code@2.1.317, not a pre-release or build"
                )));
            }
            release_version(version).map_err(|_| {
                OpError::usage(format!(
                    "`{command}` needs an exact version, such as claude-code@2.1.317"
                ))
            })
        })
        .transpose()?;
    Ok(HarnessTarget { kind, version })
}

/// The request of `pandra harness use`; `--path` is made absolute against the current directory.
/// The selectors are checked before the version is parsed, so a version that is not exact beside
/// `--path` gets the selectors' message.
fn use_request(target: &str, path: Option<&Path>, cx: &Context) -> Result<UseRequest, OpError> {
    let selectors = || OpError::usage("`harness use` takes NAME@VERSION, or NAME with --path");
    if target.contains('@') == path.is_some() {
        return Err(selectors());
    }
    let HarnessTarget { kind, version } = parse_target(target, "harness use")?;
    match (version, path) {
        (Some(version), None) => Ok(UseRequest::Version {
            harness: kind,
            version,
        }),
        (None, Some(path)) => Ok(UseRequest::Path {
            harness: kind,
            path: absolute_path(cx, path),
        }),
        _ => Err(selectors()),
    }
}

/// The harness a command that takes `NAME` names, such as `harness unuse`; a version is refused
/// before anything parses it.
fn bare_target(name: &str, command: &str) -> Result<HarnessKind, OpError> {
    if name.contains('@') {
        return Err(OpError::usage(format!(
            "`{command}` takes NAME, such as claude-code"
        )));
    }
    Ok(parse_target(name, command)?.kind)
}

/// The home directory, which the paths shown abbreviate as `~/`.
fn home() -> Option<PathBuf> {
    env::var_os("HOME").map(PathBuf::from)
}

/// `file:line` with `home` shown as `~/`.
fn location(file: &str, line: u32, home: Option<&Path>) -> String {
    let shown = home
        .and_then(|home| Path::new(file).strip_prefix(home).ok())
        .map_or_else(
            || Escaped(file).to_string(),
            |rest| format!("~/{}", Escaped(rest.display())),
        );
    format!("{shown}:{line}")
}

/// Writes `warnings` on standard error as [`missing_pin_warnings`] shows them.
fn pin_warnings(style: Style, warnings: &[Issue]) -> io::Result<()> {
    render::warnings(style, &missing_pin_warnings(warnings, home().as_deref()))
}

/// The warnings that a pinned version is not installed, as `harness use`, `harness install`,
/// `harness remove`, and `harness list` show them: the message with the pin's file shown with `~/`.
/// Other warnings are left as they are.
fn missing_pin_warnings(warnings: &[Issue], home: Option<&Path>) -> Vec<Issue> {
    let mut warnings = warnings.to_vec();
    for issue in &mut warnings {
        if issue.code != IssueCode::HarnessVersionNotInstalled {
            continue;
        }
        let Some(details) = issue.details.as_ref() else {
            continue;
        };
        let file = details.get("file").and_then(|v| v.as_str());
        let line = details.get("line").and_then(serde_json::Value::as_u64);
        if let (Some(file), Some(line)) = (file, line) {
            let written = format!("{file}:{line}");
            if let Some(rest) = issue.message.strip_prefix(&written) {
                let line = u32::try_from(line).unwrap_or(u32::MAX);
                issue.message = format!("{}{rest}", location(file, line, home));
            }
        }
    }
    warnings
}

/// `pandra harness install`'s lines: what was installed, what runs use, and how to pin it, with
/// `words` the first words of that step.
fn install(style: Style, words: &[String], document: &HarnessInstallDocument) -> io::Result<()> {
    if style.format == Format::Json {
        return output::stdout_json(document);
    }
    pin_warnings(style, &document.warnings)?;
    if document.installed.is_empty() {
        return output::stderr_text(
            "nothing to install: no [harnesses.<name>] version in the configuration\n",
        );
    }
    output::stdout_text(&install_lines(words, document, home().as_deref()))
}

fn install_lines(
    words: &[String],
    document: &HarnessInstallDocument,
    home: Option<&Path>,
) -> String {
    let mut text = String::new();
    for installed in &document.installed {
        let name = installed.harness.as_str();
        let version = &installed.version;
        let platform = installed
            .platform
            .as_ref()
            .map_or_else(String::new, |platform| {
                format!(" ({})", Untrusted(platform))
            });
        if installed.already_installed {
            let _ = writeln!(text, "{name} {version}{platform} is already installed");
        } else {
            let _ = writeln!(text, "Installed {name} {version}{platform}");
        }
        // Runs on this machine never use another platform's installation.
        if installed.platform.is_some() {
            continue;
        }
        // Without a selection (a warning says why), the `harness use` step is still the fix.
        let used = document
            .uses
            .iter()
            .find(|used| used.harness == installed.harness);
        if let Some(used) = used {
            let _ = writeln!(text, "  In use: {}", in_use_line(name, used, home));
        }
        let pinned_here = used.is_some_and(|used| {
            used.source == InstallationSource::Managed
                && used.setting.is_some()
                && used.version.as_deref() == Some(version.as_str())
        });
        if !pinned_here {
            let step = CommandLine::new(words.iter().cloned().chain([
                "harness".to_owned(),
                "use".to_owned(),
                format!("{name}@{version}"),
            ]));
            let _ = writeln!(
                text,
                "  To use {version} in every run:\n    {}",
                ShownCommand(step.render())
            );
        }
    }
    text
}

/// What the `In use:` line says about the installation runs use.
fn in_use_line(name: &str, used: &HarnessInUse, home: Option<&Path>) -> String {
    let shown_version = used.version.as_deref().unwrap_or("(version unknown)");
    match (used.source, &used.setting) {
        (InstallationSource::SearchPath, _) => format!("{name} {shown_version} on PATH"),
        (InstallationSource::Managed, Some(at)) => format!(
            "{name} {shown_version} (pinned in {})",
            location(&at.file, at.line, home)
        ),
        (InstallationSource::Managed, None) => format!("{name} {shown_version} (managed)"),
        (InstallationSource::PinnedPath, at) => format!(
            "{} (path set in {})",
            Escaped(&used.path),
            at.as_ref()
                .map_or_else(String::new, |at| location(&at.file, at.line, home))
        ),
    }
}

/// `pandra harness use`: nothing but the warnings, or the document.
fn used(style: Style, document: &HarnessUseDocument) -> io::Result<()> {
    if style.format == Format::Json {
        return output::stdout_json(document);
    }
    pin_warnings(style, &document.warnings)
}

/// `pandra harness unuse`: the pin it removed, or that there was none.
fn unused(style: Style, document: &HarnessUnuseDocument, harness: HarnessKind) -> io::Result<()> {
    if style.format == Format::Json {
        return output::stdout_json(document);
    }
    pin_warnings(style, &document.warnings)?;
    if style.quiet {
        return Ok(());
    }
    let line = match document
        .removed
        .as_ref()
        .map(|pin| (&pin.version, &pin.path))
    {
        Some((Some(version), _)) => {
            format!("Removed the pin of {harness} ({})", Untrusted(version))
        }
        Some((None, Some(path))) => format!("Removed the pin of {harness} ({})", Escaped(path)),
        Some((None, None)) | None => format!("{harness} has no pin"),
    };
    output::stdout_text(&format!("{line}\n"))
}

/// `pandra harness list`'s table, and a line under it for each version in use that is not
/// supported.
fn ls(style: Style, document: &HarnessListDocument) -> io::Result<()> {
    if style.format == Format::Json {
        return output::stdout_json(document);
    }
    pin_warnings(style, &document.warnings)?;
    if style.quiet {
        // What `harness remove` takes: NAME@VERSION, or NAME when the version is unknown, and the
        // platform of another platform's installation.
        let names = document.harnesses.iter().map(|entry| {
            let name = match &entry.version {
                Some(version) => format!("{}@{}", entry.harness.as_str(), Untrusted(version)),
                None => entry.harness.as_str().to_owned(),
            };
            match &entry.platform {
                Some(platform) => format!("{name} --platform {}", Untrusted(platform)),
                None => name,
            }
        });
        return output::stdout_text(&render::lines(names));
    }
    let mut rows = vec![HARNESS_COLUMNS.map(str::to_owned)];
    let mut footer = String::new();
    for entry in &document.harnesses {
        let name = entry.harness.as_str();
        let version = entry.version.as_deref().unwrap_or("unknown");
        let [harness, shown_version, source, platform, support, in_use] = harness_cells(entry);
        rows.push([
            harness,
            shown_version,
            source,
            Untrusted(platform).to_string(),
            support,
            in_use,
        ]);
        if let [step, ..] = entry.remediation.as_slice()
            && let Some(command) = &step.command
        {
            // A pinned file: the pin is what to change, on the file the command used.
            let _ = writeln!(
                footer,
                "{name} {version} at {} is not supported: replace the file, or remove the pin:\n  {}",
                Escaped(&entry.path),
                ShownCommand(command)
            );
        } else if entry.in_use != InUse::No && !entry.support.supported {
            // The program's own name, as `PATH` finds it.
            let program = Path::new(&entry.path).file_name().map_or_else(
                || name.to_owned(),
                |file| Escaped(file.to_string_lossy()).to_string(),
            );
            let _ = writeln!(
                footer,
                "{name} {version} is not supported: update {program} on PATH, or install and pin one with `pandra harness install {name}`"
            );
        }
    }
    let mut text = render::table(&rows);
    if !footer.is_empty() {
        text.push('\n');
        text.push_str(&footer);
    }
    output::stdout_text(&text)
}

/// `pandra harness remove`: the removal, and a pin that still names the version, with its fix.
fn rm(style: Style, document: &HarnessRemoveDocument, removed: &str) -> io::Result<()> {
    if style.format == Format::Json {
        return output::stdout_json(document);
    }
    output::stdout_text(&format!("Removed {removed}\n"))?;
    pin_warnings(style, &document.warnings)
}

#[cfg(test)]
mod tests {
    use pandra_protocol::{HarnessInUse, HarnessPinLocation, InstalledHarness, SCHEMA_VERSION};

    use super::*;

    fn document(version: &str, used: HarnessInUse) -> HarnessInstallDocument {
        HarnessInstallDocument {
            schema_version: SCHEMA_VERSION.to_owned(),
            installed: vec![InstalledHarness {
                harness: HarnessKind::ClaudeCode,
                version: version.to_owned(),
                path: format!("/d/harnesses/claude-code/{version}/claude"),
                already_installed: false,
                platform: None,
            }],
            uses: vec![used],
            warnings: Vec::new(),
        }
    }

    fn used(
        version: Option<&str>,
        source: InstallationSource,
        path: &str,
        setting: Option<(&str, u32)>,
    ) -> HarnessInUse {
        HarnessInUse {
            harness: HarnessKind::ClaudeCode,
            version: version.map(str::to_owned),
            source,
            path: path.to_owned(),
            setting: setting.map(|(file, line)| HarnessPinLocation {
                file: file.to_owned(),
                line,
            }),
        }
    }

    #[test]
    fn a_platforms_install_is_one_line() {
        let mut document = document(
            "2.1.327",
            used(
                Some("2.1.285"),
                InstallationSource::SearchPath,
                "/bin/claude",
                None,
            ),
        );
        document.installed[0].platform = Some("linux-arm64".to_owned());
        document.uses.clear();
        assert_eq!(
            install_lines(&["pandra".to_owned()], &document, None),
            "Installed claude-code 2.1.327 (linux-arm64)\n"
        );
    }

    #[test]
    fn in_use_lines() {
        let config = "/home/me/.config/pandra/config.toml";
        let rows: [(&str, HarnessInstallDocument, &str); 5] = [
            (
                "on PATH",
                document(
                    "2.1.311",
                    used(
                        Some("2.1.285"),
                        InstallationSource::SearchPath,
                        "/usr/bin/claude",
                        None,
                    ),
                ),
                "Installed claude-code 2.1.311\n  In use: claude-code 2.1.285 on PATH\n  To use 2.1.311 in every run:\n    pandra harness use claude-code@2.1.311\n",
            ),
            (
                "the newest managed",
                document(
                    "2.1.311",
                    used(Some("2.1.317"), InstallationSource::Managed, "/m", None),
                ),
                "Installed claude-code 2.1.311\n  In use: claude-code 2.1.317 (managed)\n  To use 2.1.311 in every run:\n    pandra harness use claude-code@2.1.311\n",
            ),
            (
                "pinned to the installed version",
                document(
                    "2.1.311",
                    used(
                        Some("2.1.311"),
                        InstallationSource::Managed,
                        "/m",
                        Some((config, 2)),
                    ),
                ),
                "Installed claude-code 2.1.311\n  In use: claude-code 2.1.311 (pinned in ~/.config/pandra/config.toml:2)\n",
            ),
            (
                "a path setting",
                document(
                    "2.1.311",
                    used(
                        None,
                        InstallationSource::PinnedPath,
                        "/opt/claude/claude",
                        Some((config, 2)),
                    ),
                ),
                "Installed claude-code 2.1.311\n  In use: /opt/claude/claude (path set in ~/.config/pandra/config.toml:2)\n  To use 2.1.311 in every run:\n    pandra harness use claude-code@2.1.311\n",
            ),
            (
                "no selection, which a warning explains",
                HarnessInstallDocument {
                    uses: Vec::new(),
                    ..document(
                        "2.1.311",
                        used(None, InstallationSource::SearchPath, "/p", None),
                    )
                },
                "Installed claude-code 2.1.311\n  To use 2.1.311 in every run:\n    pandra harness use claude-code@2.1.311\n",
            ),
        ];
        for (name, document, expected) in rows {
            assert_eq!(
                install_lines(
                    &["pandra".to_owned()],
                    &document,
                    Some(Path::new("/home/me"))
                ),
                expected,
                "{name}"
            );
        }
    }
}
