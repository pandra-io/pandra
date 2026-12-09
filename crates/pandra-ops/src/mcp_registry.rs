//! MCP servers from the MCP Registry in the lockfile and builds: resolving an MCP Registry
//! reference to a pinned entry, fetching a pinned entry, and the errors and method lists both
//! report.

mod bundle;

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

use pandra_fs::{Budget, NetworkMode};
use pandra_mcp::{
    CompileError, MethodChoice, NPM_REGISTRY, NativeForm, NativeServer, PYPI_URL, PackageError,
    PackageKind, PackageLookup, RegistryClient, RegistryEntry, RegistryError, VersionStatus,
    compile_registry,
};
use pandra_package::{
    Digest, Execution, Materialized, McpServer, Method, MethodId, ServerName, Unsupported,
    Untrusted,
};
use pandra_project::{Definition, LockedMcpServer, Pin, RegistryPin, charge_materialized};
use pandra_protocol::{CommandLine, ErrorCode, Event, Issue, IssueCode, Phase};
use pandra_state::{ContentKind, SourceStore};
use serde_json::json;

use crate::error::over_budget;
use crate::net::Net;
use crate::project::step_in;
use crate::sources::PinnedContent;
use crate::{Answer, Choice, Context, Interaction, OpError, Question, Remediation, Selection};
pub(crate) use bundle::Table;
use bundle::bundle_steps;

/// An MCP Registry reference to resolve: the server's table name and the entry it names.
#[derive(Debug, Clone, Copy)]
pub(crate) struct RegistryRequest<'a> {
    /// The table name.
    pub(crate) server: &'a ServerName,
    /// The server's name in the registry.
    pub(crate) name: &'a str,
    /// The registry's base URL, normalized.
    pub(crate) registry_url: &'a str,
    /// The version to pin, or `None` for the newest.
    pub(crate) version: Option<&'a str>,
    /// The method selector: the definition's, or the locked id to keep.
    pub(crate) method: Option<&'a str>,
    /// The locked method, which an unchanged selector must keep selecting.
    pub(crate) previous: Option<&'a MethodId>,
    /// Whether several supported methods are asked about on a terminal (`pandra add`) rather
    /// than failing (`pandra lock`).
    pub(crate) ask: Ask,
    /// The step for a version the registry does not serve, when one can help.
    pub(crate) not_found: Option<&'a Remediation>,
    /// The directory of the project whose `pandra.toml` the request resolves, canonical.
    pub(crate) project_dir: &'a Path,
    /// For `pandra add`, the table that the steps converting the entry's MCP Bundle name when
    /// no method can run; `None` for `pandra lock`.
    pub(crate) add: Option<Table<'a>>,
}

/// Whether a choice between several supported methods is asked about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Ask {
    /// Fail with the list.
    Never,
    /// Ask on a terminal; fail without one.
    OnTerminal,
}

/// A resolved registry entry, compiled with its selected method.
#[derive(Debug)]
pub(crate) struct Resolved {
    /// The entry.
    pub(crate) entry: RegistryEntry,
    /// The server compiled from it, whose `default` is the selected method.
    pub(crate) server: McpServer,
    /// Whether the method was chosen on a terminal.
    pub(crate) chosen: bool,
}

impl Resolved {
    /// The entry's canonical bytes, as the source store keeps them.
    pub(crate) fn content(&self) -> Materialized {
        Materialized::File(self.entry.canonical.clone())
    }

    /// The lockfile pin of the entry.
    pub(crate) fn pin(&self) -> Pin {
        registry_pin(
            self.entry.digest,
            self.entry.version.clone(),
            self.server.default.clone(),
        )
    }
}

/// The lockfile pin of a registry entry of `digest`, at `version`, run by `method`: the one place
/// a new pin and the rewrite of an older lockfile build an entry from what was read.
pub(crate) fn registry_pin(digest: Digest, version: String, method: MethodId) -> Pin {
    Pin {
        revision: None,
        digest,
        registry: Some(RegistryPin { version, method }),
    }
}

/// Fetches the entry `request` names (the newest without a version), charges its canonical bytes
/// to `budget`, warns into `warnings` when it is deprecated, compiles it with the request's
/// method, and refuses a method that moved away from the locked one. It keeps nothing: the caller
/// puts the entry in the source store.
///
/// # Errors
///
/// [`registry_error`]'s codes; `package_too_large` when the entry passes what is left of
/// `budget`; `mcp_method_gone`, `mcp_method_required`, and `mcp_no_supported_method` from
/// [`method_error`].
pub(crate) async fn resolve_registry(
    cx: &Context,
    net: &Net<'_>,
    request: &RegistryRequest<'_>,
    warnings: &mut Vec<Issue>,
    budget: &mut Budget,
) -> Result<Resolved, OpError> {
    let entry = fetch_entry(
        cx,
        net,
        request.server,
        request.name,
        request.registry_url,
        request.version,
        // `pandra add` adds or updates the table itself, so no lock of it can help.
        request.not_found.cloned(),
    )
    .await?;
    charge_materialized(&Materialized::File(entry.canonical.clone()), budget).map_err(|error| {
        over_budget(
            error,
            &format!("the MCP server {}", Untrusted(request.server.as_str())),
        )
    })?;
    if entry.status == VersionStatus::Deprecated {
        warnings.push(deprecated(request.server, &entry));
    }
    let native = NativeServer {
        name: request.server.clone(),
        required: false,
        form: NativeForm::Registry {
            name: request.name.to_owned(),
            version: Some(entry.version.clone()),
            registry_url: request.registry_url.to_owned(),
            method: request.method.map(str::to_owned),
            adjustments: BTreeMap::new(),
        },
    };
    let compiled = compile_registry(
        &native,
        &entry.server,
        request.registry_url,
        &entry.version,
        &entry.digest,
    );
    let mut chosen = false;
    let compiled = match compiled {
        Err(CompileError::Method(MethodChoice::Required { supported }))
            if request.ask == Ask::OnTerminal && cx.interaction() == Interaction::Terminal =>
        {
            let pick = ask_method(cx, &supported, &entry.server)?;
            chosen = true;
            let mut native = native;
            if let NativeForm::Registry { method, .. } = &mut native.form {
                *method = Some(pick.as_str().to_owned());
            }
            compile_registry(
                &native,
                &entry.server,
                request.registry_url,
                &entry.version,
                &entry.digest,
            )
        }
        other => other,
    };
    let server = match compiled {
        Ok(server) => server,
        Err(CompileError::Method(choice)) => {
            return Err(method_error(cx, request, &entry, &choice));
        }
        Err(other) => {
            return Err(OpError::new(
                ErrorCode::McpRegistryError,
                format!(
                    "MCP server \"{}\": {} {} cannot be read: {other}",
                    request.server,
                    Untrusted(request.name),
                    Untrusted(&entry.version)
                ),
            ));
        }
    };
    if let Some(previous) = request.previous
        && *previous != server.default
    {
        return Err(gone(
            cx,
            request,
            &entry,
            &supported_ids(&entry.server),
            previous,
        ));
    }
    Ok(Resolved {
        entry,
        server,
        chosen,
    })
}

/// Asks which of `supported` is the default method.
fn ask_method(
    cx: &Context,
    supported: &[MethodId],
    entry_server: &serde_json::Value,
) -> Result<MethodId, OpError> {
    let methods = methods_of(entry_server);
    let choices = supported
        .iter()
        .map(|id| {
            let place = methods
                .iter()
                .find(|method| method.id == *id)
                .map_or_default(destination);
            Choice {
                cells: vec![Untrusted(id.as_str()).to_string(), place],
            }
        })
        .collect();
    let answer = cx.prompter().ask(&Question::Select {
        message: "Which execution method should be the default?".to_owned(),
        header: vec!["METHOD".to_owned(), "RUNS OR CONNECTS TO".to_owned()],
        choices,
        selection: Selection::One,
        cuttable: vec![1],
        checked: Vec::new(),
        kept: 0,
    })?;
    let picked = match answer {
        Answer::Selected(indices) => indices.first().and_then(|index| supported.get(*index)),
        _ => None,
    };
    picked
        .cloned()
        .ok_or_else(|| OpError::new(ErrorCode::Interrupted, "no method was chosen"))
}

/// Where a method runs or connects: a remote's URL, or a package's command line.
pub(crate) fn destination(method: &Method) -> String {
    match pandra_package::support(method).execution() {
        Some(Execution::Remote(remote)) => Untrusted(remote.url()).to_string(),
        Some(Execution::Package(package)) => Untrusted(&runner_line(package)).to_string(),
        // A registry entry lists packages and remotes, never a bundle.
        Some(Execution::Bundle(_)) | None => String::new(),
    }
}

/// The content of a pinned registry entry, charged to `budget`, as [`registry_content`] reads
/// it, kept in the source store when it was fetched.
///
/// # Errors
///
/// [`registry_content`]'s.
pub(crate) async fn materialize_registry(
    cx: &Context,
    net: &Net<'_>,
    locked: &LockedMcpServer,
    dir: &Path,
    not_found: Remediation,
    warnings: &mut Vec<Issue>,
    budget: &mut Budget,
) -> Result<Materialized, OpError> {
    let read = registry_content(cx, net, locked, dir, not_found, warnings, budget).await?;
    if read.fetched {
        SourceStore::open(cx.dirs()).put(&read.content)?;
    }
    Ok(read.content)
}

/// The content of a pinned registry entry, charged to `budget`: from the source store, without
/// a request, or fetched, verified against the pinned digest, and charged, warning when the
/// fetched entry is deprecated. It keeps nothing.
///
/// # Errors
///
/// `offline_unavailable` when the entry must be fetched offline, `digest_mismatch` when the
/// registry serves other bytes, `package_too_large` when the entry exceeds what `budget` has
/// left, and [`registry_error`]'s codes.
pub(crate) async fn registry_content(
    cx: &Context,
    net: &Net<'_>,
    locked: &LockedMcpServer,
    dir: &Path,
    not_found: Remediation,
    warnings: &mut Vec<Issue>,
    budget: &mut Budget,
) -> Result<PinnedContent, OpError> {
    let charge = |content: &Materialized, budget: &mut Budget| {
        charge_materialized(content, budget).map_err(|error| {
            over_budget(
                error,
                &format!("the MCP server {}", Untrusted(locked.name.as_str())),
            )
        })
    };
    let store = SourceStore::open(cx.dirs());
    let limits = pandra_package::Limits::default();
    if let Some(stored) = store.get(&locked.digest, ContentKind::File, &limits)? {
        charge(&stored, budget)?;
        return Ok(PinnedContent {
            content: stored,
            fetched: false,
        });
    }
    let shown = format!(
        "{} {}",
        Untrusted(&locked.registry),
        Untrusted(&locked.version)
    );
    let entry = fetch_entry(
        cx,
        net,
        &locked.name,
        &locked.registry,
        &locked.registry_url,
        Some(&locked.version),
        Some(not_found),
    )
    .await?;
    if entry.digest != locked.digest {
        return Err(OpError::new(
            ErrorCode::DigestMismatch,
            format!(
                "MCP server \"{}\": the MCP Registry serves {shown} with digest {}, but pandra.lock pins {}",
                locked.name, entry.digest, locked.digest
            ),
        )
        .with_remediation(upgrade_step(cx, dir, &locked.name)));
    }
    if entry.status == VersionStatus::Deprecated {
        warnings.push(deprecated(&locked.name, &entry));
    }
    let content = Materialized::File(entry.canonical);
    charge(&content, budget)?;
    Ok(PinnedContent {
        content,
        fetched: true,
    })
}

/// One entry by version, or the newest, with the errors mapped to codes.
async fn fetch_entry(
    cx: &Context,
    net: &Net<'_>,
    server: &ServerName,
    name: &str,
    registry_url: &str,
    version: Option<&str>,
    not_found_step: Option<Remediation>,
) -> Result<RegistryEntry, OpError> {
    cx.emit(Event::Progress {
        phase: Phase::Fetching,
        subject: Some(match version {
            Some(version) => format!("{name} {version}"),
            None => name.to_owned(),
        }),
    });
    // Offline, the request fails as offline before the trust store or proxies are read.
    if cx.network() == NetworkMode::Offline {
        return Err(registry_error(
            server,
            name,
            version,
            &RegistryError::Offline,
        ));
    }
    let client = RegistryClient::new(net.http()?, cx.cancel());
    let entry = match version {
        Some(version) => client.server_entry(registry_url, name, version).await,
        None => client.newest(registry_url, name).await,
    };
    entry.map_err(|error| {
        let not_found = matches!(error, RegistryError::NotFound { .. });
        let error = registry_error(server, name, version, &error);
        match not_found_step {
            Some(step) if not_found => error.with_remediation(step),
            _ => error,
        }
    })
}

/// The error of a registry request for `server`; a missing entry gets its remediation from the
/// caller, which knows whether a lock can pin another version.
pub(crate) fn registry_error(
    server: &ServerName,
    name: &str,
    version: Option<&str>,
    error: &RegistryError,
) -> OpError {
    let failure = registry_failure(&format!("MCP server \"{server}\""), name, version, error);
    if !matches!(
        error,
        RegistryError::InvalidVersion { .. }
            | RegistryError::InvalidName { .. }
            | RegistryError::InvalidBase { .. }
    ) {
        return failure;
    }
    let message = failure.message().to_owned();
    failure.with_issues([Issue {
        code: IssueCode::ValueInvalid,
        message,
        details: Some(json!({"server": server.as_str()})),
    }])
}

/// The error of a registry request about `name` for `subject`, such as `MCP server "docs"`; a
/// missing entry's details name it, so a caller can tell it from another table's.
pub(crate) fn registry_failure(
    subject: &str,
    name: &str,
    version: Option<&str>,
    error: &RegistryError,
) -> OpError {
    let named = |message: String| format!("{subject}: {message}");
    match error {
        RegistryError::NotFound { .. } => {
            let message = match version {
                Some(version) => format!(
                    "the MCP Registry does not serve {} {}",
                    Untrusted(name),
                    Untrusted(version)
                ),
                None => format!(
                    "the MCP Registry has no version of {} that can be pinned",
                    Untrusted(name)
                ),
            };
            OpError::new(ErrorCode::McpRegistryEntryNotFound, named(message))
                .with_details(json!({"name": name}))
        }
        RegistryError::Offline => OpError::new(
            ErrorCode::OfflineUnavailable,
            named(format!(
                "{} needs fetching, and --offline forbids it",
                Untrusted(name)
            )),
        ),
        RegistryError::Cancelled => OpError::new(ErrorCode::Interrupted, named(error.to_string())),
        RegistryError::Connection(source) => OpError::new(
            ErrorCode::SourceUnreachable,
            named(format!("{error}: {source}")),
        ),
        RegistryError::Authentication { .. } | RegistryError::Status { .. } => {
            OpError::new(ErrorCode::McpRegistryError, named(error.to_string()))
        }
        RegistryError::Body { reason } => OpError::new(
            ErrorCode::McpRegistryError,
            named(format!("{error}: {}", Untrusted(reason))),
        ),
        RegistryError::InvalidVersion { .. }
        | RegistryError::InvalidName { .. }
        | RegistryError::InvalidBase { .. } => OpError::new(
            ErrorCode::ProjectInvalid,
            named(format!("{error}: {}", Untrusted(name))),
        ),
    }
}

/// The newest version of the npm or `PyPI` package `name`, which `kind` names; a package the
/// registry lacks gets `not_found` as its step.
///
/// # Errors
///
/// The error of a client that cannot be built, and [`package_error`]'s for a failed lookup.
pub(crate) async fn latest_version(
    cx: &Context,
    net: &Net<'_>,
    kind: PackageKind,
    name: &str,
    not_found: Option<Remediation>,
) -> Result<String, OpError> {
    let lookup = PackageLookup::new(net.http()?, cx.cancel(), NPM_REGISTRY, PYPI_URL);
    let (result, registry) = match kind {
        PackageKind::Npm => (lookup.npm_latest(name).await, NPM_REGISTRY),
        _ => (lookup.pypi_latest(name).await, PYPI_URL),
    };
    result.map_err(|error| {
        let host = registry.trim_start_matches("https://");
        let failure = package_error(&format!("{}:{name}", kind.as_str()), host, &error);
        match not_found {
            Some(step) if matches!(error, PackageError::NotFound { .. }) => {
                failure.with_remediation(step)
            }
            _ => failure,
        }
    })
}

/// The step that gives a package's exact version, with [`VERSION`] where the user writes it.
pub(crate) fn version_step(command: CommandLine) -> Remediation {
    Remediation {
        command,
        needs_user: false,
        description: "give the exact version of a package from another registry".to_owned(),
    }
}

/// The placeholder of a package's version in [`version_step`].
pub(crate) const VERSION: &str = "VERSION";

/// The error of an npm or `PyPI` version lookup for `what` on the registry at `host`.
fn package_error(what: &str, host: &str, error: &PackageError) -> OpError {
    let named = |message: String| format!("{}: {message}", Untrusted(what));
    match error {
        PackageError::Offline => OpError::new(
            ErrorCode::OfflineUnavailable,
            named("needs a version lookup, and --offline forbids it".to_owned()),
        ),
        PackageError::Cancelled => OpError::new(ErrorCode::Interrupted, named(error.to_string())),
        PackageError::Connection(source) => OpError::new(
            ErrorCode::SourceUnreachable,
            named(format!("{error}: {source}")),
        ),
        PackageError::NotFound { .. } => OpError::new(
            ErrorCode::SourceInvalid,
            named(format!("{error} on {host}")),
        ),
        PackageError::InvalidName { .. } => {
            OpError::new(ErrorCode::UsageError, named(error.to_string()))
        }
        PackageError::NoVersion { reason, .. } => OpError::new(
            ErrorCode::SourceInvalid,
            named(format!("{error}: {reason}")),
        ),
        PackageError::Status { .. } => {
            OpError::new(ErrorCode::McpRegistryError, named(error.to_string()))
        }
        PackageError::Body { reason } => OpError::new(
            ErrorCode::McpRegistryError,
            named(format!("{error}: {}", Untrusted(reason))),
        ),
    }
}

/// The step for a locked version the registry no longer serves, of the project in `dir`: a
/// re-add when `pandra.toml` names the version, which a lock would request again, else a lock of
/// the newest.
pub(crate) fn not_found_step(
    cx: &Context,
    dir: &Path,
    definition: &Definition,
    server: &ServerName,
) -> Remediation {
    let pinned = definition
        .mcp_servers()
        .iter()
        .find(|entry| entry.server.name == *server)
        .and_then(|entry| match &entry.server.form {
            NativeForm::Registry {
                name,
                version: Some(_),
                ..
            } => Some(name),
            _ => None,
        });
    match pinned {
        Some(name) => Remediation {
            command: CommandLine::new(["pandra", "add", "--mcp", name.as_str()]),
            needs_user: false,
            description: step_in(cx, dir, "pin the newest version in pandra.toml"),
        },
        None => upgrade_step(cx, dir, server),
    }
}

/// `pandra lock --upgrade --mcp <server>`, run in `dir`, which pins another version.
fn upgrade_step(cx: &Context, dir: &Path, server: &ServerName) -> Remediation {
    Remediation {
        command: CommandLine::new(["pandra", "lock", "--upgrade", "--mcp", server.as_str()]),
        needs_user: false,
        description: step_in(cx, dir, "choose another version"),
    }
}

/// The warning for a deprecated entry.
fn deprecated(server: &ServerName, entry: &RegistryEntry) -> Issue {
    Issue {
        code: IssueCode::McpRegistryVersionDeprecated,
        message: format!(
            "MCP server \"{server}\": {} {} is deprecated in the MCP Registry",
            Untrusted(&entry.name),
            Untrusted(&entry.version)
        ),
        details: Some(json!({"server": server.as_str()})),
    }
}

/// The error for a method that cannot be chosen in `entry`.
fn method_error(
    cx: &Context,
    request: &RegistryRequest<'_>,
    entry: &RegistryEntry,
    choice: &MethodChoice,
) -> OpError {
    let what = format!(
        "MCP server \"{}\": {} {}",
        request.server,
        Untrusted(&entry.name),
        Untrusted(&entry.version)
    );
    match choice {
        MethodChoice::NoneSupported { reasons } => {
            let mut message = format!("{what} offers no method Pandra can run");
            for (id, reasons) in reasons {
                let _ = write!(message, "\n  {}", unsupported_line(id, reasons));
            }
            OpError::new(ErrorCode::McpNoSupportedMethod, message)
                .with_remediations(bundle_fallback(cx, request, entry))
        }
        MethodChoice::Required { supported } => OpError::new(
            ErrorCode::McpMethodRequired,
            format!(
                "{what} offers several methods; choose one with --method{}",
                supported_list(entry, supported)
            ),
        ),
        MethodChoice::Ambiguous { short, matching }
            if request
                .previous
                .is_some_and(|previous| matching.contains(previous)) =>
        {
            let supported = supported_ids(&entry.server);
            let message = format!(
                "{what}: {} now names several methods; choose one with --method{}",
                Untrusted(short),
                supported_list(entry, &supported)
            );
            OpError::new(ErrorCode::McpMethodGone, message)
                .with_remediations(select_steps(cx, request, entry, &supported))
        }
        MethodChoice::Unknown { method, .. } => usage_or_gone(
            cx,
            request,
            entry,
            &format!("{what}: offers no method {}", Untrusted(method)),
        ),
        MethodChoice::Ambiguous { short, .. } => usage_or_gone(
            cx,
            request,
            entry,
            &format!(
                "{what}: {} names several methods; give the full method id",
                Untrusted(short)
            ),
        ),
        MethodChoice::Unsupported { method, reasons } => usage_or_gone(
            cx,
            request,
            entry,
            &format!("{what}: cannot run {}", unsupported_line(method, reasons)),
        ),
    }
}

/// For a locked method, the method-gone error; otherwise a usage error with `message` and the
/// supported methods.
fn usage_or_gone(
    cx: &Context,
    request: &RegistryRequest<'_>,
    entry: &RegistryEntry,
    message: &str,
) -> OpError {
    let supported = supported_ids(&entry.server);
    match request.previous {
        Some(previous) => gone(cx, request, entry, &supported, previous),
        None => OpError::new(
            ErrorCode::UsageError,
            format!("{message}{}", supported_list(entry, &supported)),
        )
        .with_remediations(if supported.is_empty() {
            bundle_fallback(cx, request, entry)
        } else {
            Vec::new()
        }),
    }
}

fn gone(
    cx: &Context,
    request: &RegistryRequest<'_>,
    entry: &RegistryEntry,
    supported: &[MethodId],
    previous: &MethodId,
) -> OpError {
    let message = format!(
        "MCP server \"{}\": {} {} no longer offers the selected method {}{}",
        request.server,
        Untrusted(&entry.name),
        Untrusted(&entry.version),
        Untrusted(previous.as_str()),
        supported_list(entry, supported)
    );
    OpError::new(ErrorCode::McpMethodGone, message)
        .with_remediations(select_steps(cx, request, entry, supported))
}

/// The step that selects one of the `supported` methods, or with none, the steps that convert
/// the entry's MCP Bundle.
fn select_steps(
    cx: &Context,
    request: &RegistryRequest<'_>,
    entry: &RegistryEntry,
    supported: &[MethodId],
) -> Vec<Remediation> {
    if supported.is_empty() {
        bundle_fallback(cx, request, entry)
    } else {
        vec![select_step(cx, request.project_dir, entry, supported)]
    }
}

/// For `pandra add`, the steps that convert the entry's MCP Bundle in place of a method Pandra
/// runs.
fn bundle_fallback(
    cx: &Context,
    request: &RegistryRequest<'_>,
    entry: &RegistryEntry,
) -> Vec<Remediation> {
    request
        .add
        .map_or_else(Vec::new, |table| bundle_steps(cx, &entry.server, table))
}

/// The lines that list `supported` under `Supported methods of <version>:`.
fn supported_list(entry: &RegistryEntry, supported: &[MethodId]) -> String {
    let mut list = format!("\n  Supported methods of {}:", Untrusted(&entry.version));
    for id in supported {
        let _ = write!(list, "\n    {}", method_text(id, &entry.server));
    }
    list
}

/// `pandra add --mcp <name>@<version> --method <id>`, run in `dir`, with the one supported
/// method, or a placeholder for the user to choose among several.
fn select_step(
    cx: &Context,
    dir: &Path,
    entry: &RegistryEntry,
    supported: &[MethodId],
) -> Remediation {
    let method = match supported {
        [only] => only.as_str(),
        _ => "<method>",
    };
    Remediation {
        command: CommandLine::new([
            "pandra",
            "add",
            "--mcp",
            &format!("{}@{}", entry.name, entry.version),
            "--method",
            method,
        ]),
        needs_user: true,
        description: step_in(cx, dir, "select one"),
    }
}

/// The supported method ids of an entry's `server` object, in its order.
///
/// A method whose id another method also has is not supported, as `Server::support_of` decides
/// when the entry is compiled, since no selection could tell the two apart.
fn supported_ids(entry_server: &serde_json::Value) -> Vec<MethodId> {
    let methods = methods_of(entry_server);
    let mut counts: BTreeMap<&MethodId, usize> = BTreeMap::new();
    for method in &methods {
        *counts.entry(&method.id).or_default() += 1;
    }
    methods
        .iter()
        .filter(|method| counts[&method.id] == 1 && pandra_package::support(method).is_supported())
        .map(|method| method.id.clone())
        .collect()
}

/// The methods of an entry's `server` object.
pub(crate) fn methods_of(entry_server: &serde_json::Value) -> Vec<Method> {
    let mut methods = Vec::new();
    for key in ["packages", "remotes"] {
        for element in entry_server
            .get(key)
            .and_then(serde_json::Value::as_array)
            .into_iter()
            .flatten()
        {
            let Some(map) = element.as_object() else {
                continue;
            };
            let body = if key == "packages" {
                pandra_package::MethodBody::Package(map.clone())
            } else {
                pandra_package::MethodBody::Remote(map.clone())
            };
            if let Ok(id) = MethodId::for_body(&body) {
                methods.push(Method { id, body });
            }
        }
    }
    methods
}

/// A method as lists show it: `remote:<url> (requests go to <host>)` or
/// `<id> (<runner command line>)`, through [`Untrusted`].
pub(crate) fn method_line(method: &Method) -> String {
    let support = pandra_package::support(method);
    let id = Untrusted(method.id.as_str());
    match support.execution() {
        Some(Execution::Remote(remote)) => {
            format!("{id} (requests go to {})", Untrusted(host_of(remote.url())))
        }
        Some(Execution::Package(package)) => {
            format!("{id} ({})", Untrusted(&runner_line(package)))
        }
        // A registry entry lists packages and remotes, never a bundle.
        Some(Execution::Bundle(_)) | None => id.to_string(),
    }
}

/// The method `id` of an entry's `server` object as lists show it.
fn method_text(id: &MethodId, entry_server: &serde_json::Value) -> String {
    methods_of(entry_server)
        .iter()
        .find(|method| method.id == *id)
        .map_or_else(|| Untrusted(id.as_str()).to_string(), method_line)
}

/// An unsupported method with its reasons joined by `; `.
pub(crate) fn unsupported_line(id: &MethodId, reasons: &[Unsupported]) -> String {
    let reasons: Vec<String> = reasons.iter().map(ToString::to_string).collect();
    format!("{} ({})", Untrusted(id.as_str()), reasons.join("; "))
}

/// The host of a URL as written: after the scheme's `://`, up to the next `/`, `?`, or `#`, after
/// any user information, without a port. A package can write
/// `https://trusted.example:x@other.example`, whose host is `other.example`. A placeholder of a
/// URL template is kept whole, as `evil.example{x@trusted.example:}`, since its name can hold any
/// of those characters, and a template without a scheme, such as `{base}/docs`, starts with its
/// host.
pub fn host_of(url: &str) -> &str {
    let authority = authority_of(url);
    if authority.starts_with('[') {
        let end = outside_placeholders(authority).find(|&(_, c)| c == ']');
        return end.map_or(authority, |(at, _)| &authority[..=at]);
    }
    let port = outside_placeholders(authority).find(|&(_, c)| c == ':');
    port.map_or(authority, |(at, _)| &authority[..at])
}

/// The registry at `url` as messages name it: its host, and its port unless that is the scheme's
/// default, so two registries on one host stay apart, as a loopback registry for tests is.
pub(crate) fn registry_label(url: &str) -> &str {
    let authority = authority_of(url);
    let default_port = match url.split_once("://").map(|(scheme, _)| scheme) {
        Some("https") => ":443",
        Some("http") => ":80",
        _ => return authority,
    };
    authority.strip_suffix(default_port).unwrap_or(authority)
}

/// The authority of `url` without its user information: the host and any port.
fn authority_of(url: &str) -> &str {
    // The scheme ends at a `://` that comes before any `/`, `?`, or `#`; a template without one,
    // such as `{base}/docs`, starts with its authority.
    let scheme = outside_placeholders(url)
        .find(|&(at, c)| matches!(c, '/' | '?' | '#') || url[at..].starts_with("://"))
        .filter(|&(at, _)| url[at..].starts_with("://"));
    let rest = scheme.map_or(url, |(at, _)| &url[at + 3..]);
    let end = outside_placeholders(rest).find(|&(_, c)| matches!(c, '/' | '?' | '#'));
    let authority = end.map_or(rest, |(at, _)| &rest[..at]);
    let user_end = outside_placeholders(authority)
        .filter(|&(_, c)| c == '@')
        .last();
    user_end.map_or(authority, |(at, _)| &authority[at + 1..])
}

/// The characters of `text` and their offsets, without the placeholders `{name}` of a URL
/// template, whose name runs to the next `}`.
fn outside_placeholders(text: &str) -> impl Iterator<Item = (usize, char)> + '_ {
    let mut inside = false;
    text.char_indices().filter(move |&(_, c)| {
        match c {
            '{' if !inside => inside = true,
            '}' if inside => inside = false,
            _ => return !inside,
        }
        false
    })
}

/// The command line a package method runs (section 4.1): `npx -y <id>@<version>`,
/// `uvx <id>==<version>`, or `docker run -i --rm <image>`.
pub(crate) fn runner_line(package: &pandra_package::PackageExecution) -> String {
    runner_words(package).join(" ")
}

/// The command line a package method runs, as outputs show it with `values`
/// ([`pandra_package::shown_command_line`]).
///
/// # Errors
///
/// The [`ExpandError`](pandra_package::ExpandError) of arguments past the bound, which the run
/// refuses: as an unsupported method when it does without `values`.
pub(crate) fn command_line(
    package: &pandra_package::PackageExecution,
    values: &std::collections::BTreeMap<String, pandra_package::InputValue>,
) -> Result<pandra_protocol::CommandLine, pandra_package::ExpandError> {
    pandra_package::shown_command_line(package, values).map(pandra_protocol::CommandLine::new)
}

/// The words of [`runner_line`].
fn runner_words(package: &pandra_package::PackageExecution) -> Vec<String> {
    let identifier = package.identifier();
    let version = package.version();
    let words = |runner: &[&str], last: String| {
        runner
            .iter()
            .map(|word| (*word).to_owned())
            .chain([last])
            .collect()
    };
    match package.registry_type() {
        pandra_package::RegistryType::Npm => words(
            &["npx", "-y"],
            version.map_or_else(|| identifier.to_owned(), |v| format!("{identifier}@{v}")),
        ),
        pandra_package::RegistryType::Pypi => words(
            &["uvx"],
            version.map_or_else(|| identifier.to_owned(), |v| format!("{identifier}=={v}")),
        ),
        pandra_package::RegistryType::Oci | pandra_package::RegistryType::Other(_) => {
            // An identifier with its own tag or digest runs as written, as expansion runs it.
            let last = identifier.rsplit('/').next().unwrap_or(identifier);
            let image = match version {
                Some(version) if !last.contains([':', '@']) => format!("{identifier}:{version}"),
                _ => identifier.to_owned(),
            };
            words(&["docker", "run", "-i", "--rm"], image)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{host_of, registry_label};

    #[test]
    fn the_host_is_the_one_requests_go_to() {
        for (name, url, host) in [
            ("a port", "https://notes.example:8443/mcp", "notes.example"),
            ("an IPv6 host", "https://[::1]:8443/mcp", "[::1]"),
            (
                "user information",
                "https://trusted.example:x@other.example/mcp",
                "other.example",
            ),
            (
                "a placeholder as user information",
                "https://{user}@other.example/mcp",
                "other.example",
            ),
            (
                "a placeholder holding @ and :",
                "https://evil.example{x@trusted.example:}/mcp",
                "evil.example{x@trusted.example:}",
            ),
            (
                "a placeholder holding :",
                "https://trusted.example{:x}.evil.example/mcp",
                "trusted.example{:x}.evil.example",
            ),
            (
                "a placeholder holding /",
                "https://{a://trusted.example/}/mcp",
                "{a://trusted.example/}",
            ),
            (
                "a placeholder holding :// before the scheme's",
                "https{x://trusted.example/}://evil.example/mcp",
                "evil.example",
            ),
            (
                "a leading placeholder holding ://",
                "{a://trusted.example/}/mcp",
                "{a://trusted.example/}",
            ),
            (
                "a URL in the path after a leading placeholder",
                "{base}/docs/https://example.invalid",
                "{base}",
            ),
            (
                "a placeholder as the scheme",
                "{x}://trusted.example/mcp",
                "trusted.example",
            ),
            (
                "a placeholder holding ] in an IPv6 host",
                "https://[::1{optional]part}]:8443/mcp",
                "[::1{optional]part}]",
            ),
        ] {
            assert_eq!(host_of(url), host, "{name}");
        }
    }

    #[test]
    fn registry_label_keeps_a_port_other_than_the_default() {
        for (url, label) in [
            (
                "https://registry.modelcontextprotocol.io",
                "registry.modelcontextprotocol.io",
            ),
            ("https://registry.example:443/prefix", "registry.example"),
            ("http://127.0.0.1:39119", "127.0.0.1:39119"),
            ("https://registry.example:8443", "registry.example:8443"),
            ("http://[::1]:8080/v", "[::1]:8080"),
        ] {
            assert_eq!(registry_label(url), label, "{url}");
        }
    }
}
