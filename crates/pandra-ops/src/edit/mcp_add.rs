//! `pandra add --mcp`: an MCP Registry name, an npm, `PyPI`, or OCI package, or a remote URL,
//! written as an `[mcp-servers.<name>]` table and pinned in the lockfile.

use std::collections::BTreeMap;
use std::str::FromStr;

use pandra_fs::Budget;
use pandra_mcp::{NativeForm, NativeServer, PackageKind, RemoteKind, compile_native};
use pandra_package::{MethodId, ServerName, Untrusted, is_https_or_loopback_http};
use pandra_project::{ComponentRef, DefinitionEdit, LockMode, Project};
use pandra_protocol::{
    AddDocument, ComponentChange, ComponentKind, ComponentUpdate, ErrorCode, McpAdded,
    McpMethodSource, McpUnsupported, SCHEMA_VERSION,
};
use pandra_state::SourceStore;

use crate::harness::RESERVED_ENV;
use crate::lock::{Prepinned, resolve_lockfile};
use crate::mcp_registry::{
    Ask, RegistryRequest, Table, VERSION, latest_version, resolve_registry, runner_line,
    version_step,
};
use crate::net::Net;
use crate::project::{lock_project, open_project};
use crate::remedy::pandra_command;
use crate::{Context, OpError, Remediation};

use super::mcp_choose::{choose, term_of, with_search_step};
use super::{open_definition, write_edit};

/// What `pandra add --mcp INPUT` names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum McpInput {
    /// An MCP Registry name, with a version after `@`.
    Registry {
        /// The server's name in the registry.
        name: String,
        /// The version, when given.
        version: Option<String>,
    },
    /// `npm:<name>[@<version>]`.
    Npm {
        /// The package name.
        name: String,
        /// The version, when given.
        version: Option<String>,
    },
    /// `pypi:<name>[@<version>]`.
    Pypi {
        /// The project name.
        name: String,
        /// The version, when given.
        version: Option<String>,
    },
    /// `oci:<image>:<tag>` or `oci:<image>@sha256:<hex>`.
    Oci {
        /// The image repository.
        image: String,
        /// The tag, or `sha256:<hex>`, as written.
        version: String,
    },
    /// An `https://` URL, or `http://` on a loopback host.
    Remote {
        /// The URL as written.
        url: String,
    },
}

/// What `pandra add --mcp` is asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpAdd {
    /// The server.
    pub input: McpInput,
    /// `--method`: the default method of a registry entry.
    pub method: Option<String>,
    /// `--name`: the table name.
    pub name: Option<ServerName>,
}

/// The affixes a derived table name drops from either end.
const AFFIXES: [&str; 3] = ["mcp", "server", "servers"];

/// Reads the input of `pandra add --mcp`: its prefix selects the form, as method ids do. Any
/// other value that is not a URL is [`McpInput::Registry`]: a full registry name, or a search
/// term when it is not one.
///
/// # Errors
///
/// `usage_error` for an empty package name, a URL that is neither `https` nor loopback `http`,
/// and an `oci:` image without a tag or digest.
pub fn parse_mcp_input(text: &str) -> Result<McpInput, OpError> {
    let usage = |message: String| OpError::new(ErrorCode::UsageError, message);
    let split_version = |rest: &str| -> (String, Option<String>) {
        // A scoped npm name starts with `@`, which is not a version separator.
        match rest.rfind('@').filter(|at| *at > 0) {
            Some(at) if at + 1 < rest.len() => {
                (rest[..at].to_owned(), Some(rest[at + 1..].to_owned()))
            }
            _ => (rest.to_owned(), None),
        }
    };
    let not_a_form = || {
        usage(format!(
            "\"{}\" is not an MCP Registry name, npm:, pypi:, oci:, or an https URL",
            Untrusted(text)
        ))
    };
    if let Some(rest) = text.strip_prefix("npm:") {
        let (name, version) = split_version(rest);
        return (!name.is_empty())
            .then_some(McpInput::Npm { name, version })
            .ok_or_else(not_a_form);
    }
    if let Some(rest) = text.strip_prefix("pypi:") {
        let (name, version) = split_version(rest);
        return (!name.is_empty())
            .then_some(McpInput::Pypi { name, version })
            .ok_or_else(not_a_form);
    }
    if let Some(image) = text.strip_prefix("oci:") {
        let last = image.rfind('/').map_or(0, |slash| slash + 1);
        if let Some((name, digest)) = image.split_once('@')
            && digest.starts_with("sha256:")
        {
            return Ok(McpInput::Oci {
                image: name.to_owned(),
                version: digest.to_owned(),
            });
        }
        if let Some(colon) = image[last..].rfind(':') {
            let colon = last + colon;
            if colon + 1 < image.len() {
                return Ok(McpInput::Oci {
                    image: image[..colon].to_owned(),
                    version: image[colon + 1..].to_owned(),
                });
            }
        }
        return Err(usage(format!(
            "oci:{image} needs a tag or digest, for example oci:{image}:1.2.0",
            image = Untrusted(image)
        )));
    }
    if text.starts_with("https://") || text.starts_with("http://") {
        if is_https_or_loopback_http(text) {
            return Ok(McpInput::Remote {
                url: text.to_owned(),
            });
        }
        return Err(not_a_form());
    }
    let (name, version) = split_version(text);
    Ok(McpInput::Registry { name, version })
}

/// The table name derived from the input: the identifier's last `/` segment, or a URL's last
/// non-empty path segment, lower-cased, other characters as `-`, without the leading and
/// trailing tokens `mcp`, `server`, and `servers`; `None` when nothing remains.
pub fn derive_name(input: &McpInput) -> Option<ServerName> {
    match input {
        McpInput::Registry { name, .. }
        | McpInput::Npm { name, .. }
        | McpInput::Pypi { name, .. } => name_of_last_segment(name),
        McpInput::Oci { image, .. } => name_of_last_segment(image),
        McpInput::Remote { url } => {
            let rest = url.split_once("://").map_or(url.as_str(), |(_, rest)| rest);
            let path = rest.split(['?', '#']).next().unwrap_or_default();
            // The path starts after the authority's first `/`.
            let segment = path
                .split_once('/')
                .map_or("", |(_, path)| path)
                .rsplit('/')
                .find(|segment| !segment.is_empty())
                .unwrap_or_default();
            normalized_name(segment)
        }
    }
}

/// The table name of `name`'s last `/`-separated segment, normalized as [`derive_name`] says.
pub(crate) fn name_of_last_segment(name: &str) -> Option<ServerName> {
    normalized_name(name.rsplit('/').next().unwrap_or(name))
}

/// `segment` lower-cased, other characters as `-`, without the leading and trailing affixes.
fn normalized_name(segment: &str) -> Option<ServerName> {
    let lowered: String = segment
        .chars()
        .map(|c| {
            let c = c.to_ascii_lowercase();
            if c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let tokens: Vec<&str> = lowered
        .split(['-', '_'])
        .filter(|token| !token.is_empty())
        .collect();
    let mut start = 0;
    let mut end = tokens.len();
    while start < end && AFFIXES.contains(&tokens[start]) {
        start += 1;
    }
    while end > start && AFFIXES.contains(&tokens[end - 1]) {
        end -= 1;
    }
    ServerName::from_str(&tokens[start..end].join("-")).ok()
}

/// What the definition already holds for the input: the table of the same server.
fn same_server<'d>(project: &'d Project, input: &McpInput) -> Option<&'d NativeServer> {
    project
        .definition()
        .mcp_servers()
        .iter()
        .map(|entry| &entry.server)
        .find(|server| match (&server.form, input) {
            (NativeForm::Registry { name, .. }, McpInput::Registry { name: wanted, .. }) => {
                name == wanted
            }
            (NativeForm::Package { kind, name, .. }, McpInput::Npm { name: wanted, .. }) => {
                *kind == PackageKind::Npm && name == wanted
            }
            (NativeForm::Package { kind, name, .. }, McpInput::Pypi { name: wanted, .. }) => {
                *kind == PackageKind::Pypi && name == wanted
            }
            (NativeForm::Package { kind, name, .. }, McpInput::Oci { image, .. }) => {
                *kind == PackageKind::Oci && name == image
            }
            (NativeForm::Remote { url, .. }, McpInput::Remote { url: wanted }) => url == wanted,
            _ => false,
        })
}

/// What a table holds, as the name-taken error says it.
pub(super) fn summary(form: &NativeForm) -> String {
    match form {
        NativeForm::Registry { name, .. } => format!("the registry server {}", Untrusted(name)),
        NativeForm::Package { kind, name, .. } => {
            format!("the {} package {}", kind.as_str(), Untrusted(name))
        }
        NativeForm::Remote { url, .. } => format!("the remote {}", Untrusted(url)),
        NativeForm::Bundled { runtime, path, .. } => {
            format!("the bundled {runtime} server at {}", Untrusted(path))
        }
    }
}

/// The identity the documents list as a server's source.
fn identity(input: &McpInput) -> String {
    match input {
        McpInput::Registry { name, .. } => name.clone(),
        McpInput::Npm { name, .. } => format!("npm:{name}"),
        McpInput::Pypi { name, .. } => format!("pypi:{name}"),
        McpInput::Oci { image, .. } => format!("oci:{image}"),
        McpInput::Remote { url } => url.clone(),
    }
}

/// The resolved table and what the document reports about it.
struct Resolution {
    form: NativeForm,
    pin: Option<pandra_project::Pin>,
    mcp: McpAdded,
    /// The warnings of the registry entry fetched, such as a deprecated version.
    warnings: Vec<pandra_protocol::Issue>,
}

/// Adds or updates the MCP server `request` names, first choosing it from the registry's
/// matches when the value is a search term.
pub(crate) async fn add_mcp(cx: &Context, request: &McpAdd) -> Result<AddDocument, OpError> {
    let term = match term_of(&request.input)? {
        // What cannot be edited is refused before anything is fetched, as the other adds do.
        Some(term) => open_project(cx, cx.current_dir()).map(|_| term)?,
        // A name never searches; a chosen server is not searched again.
        None => {
            return Box::pin(add_named(cx, request))
                .await
                .map_err(|error| with_search_step(request, error));
        }
    };
    let mut warnings = Vec::new();
    let chosen = choose(cx, &Net::new(cx), term, request, &mut warnings).await?;
    let mut document = Box::pin(add_named(cx, &chosen)).await?;
    document.warnings.extend(warnings);
    Ok(document)
}

/// Adds or updates the MCP server `request` names in full, under the project's lock, and brings
/// the lockfile up to date.
async fn add_named(cx: &Context, request: &McpAdd) -> Result<AddDocument, OpError> {
    let dir = cx.current_dir();
    let (_lock, project) = lock_project(cx, dir).await?;
    let (text, mut edit) = open_definition(dir)?;
    let existing = same_server(&project, &request.input);
    let name = match (existing, &request.name) {
        (Some(server), _) => server.name.clone(),
        (None, Some(name)) => name.clone(),
        (None, None) => derive_name(&request.input).ok_or_else(|| {
            OpError::new(
                ErrorCode::UsageError,
                "no table name can be derived; give one with --name",
            )
        })?,
    };
    if existing.is_none()
        && let Some(taken) = project
            .definition()
            .mcp_servers()
            .iter()
            .find(|entry| entry.server.name == name)
    {
        return Err(OpError::new(
            ErrorCode::McpNameTaken,
            format!(
                "[mcp-servers.{name}] already holds {}; choose another name with --name",
                summary(&taken.server.form)
            ),
        ));
    }
    // The lock entry counts only while the table still pins it, as `pandra lock` decides.
    let locked = project.lockfile().and_then(|lockfile| {
        lockfile.mcp_servers.iter().find(|locked| {
            locked.name == name
                && existing.is_some_and(|server| {
                    pandra_project::registry_change(&server.form, locked).is_none()
                })
        })
    });
    let net = Net::new(cx);
    // The entry and the rest of the lockfile update are one operation, read within one budget.
    let mut budget = cx.read_budget();
    let resolution = resolve(cx, &net, request, &name, existing, locked, &mut budget).await?;

    let component = ComponentRef::McpServer { name: name.clone() };
    let source = identity(&request.input);
    let mut document = mcp_document(&resolution);
    let change = ComponentChange {
        component: ComponentKind::McpServer,
        name: Some(name.to_string()),
        index: None,
        source: source.clone(),
        revision: None,
        version: form_version(&resolution.form),
        digest: resolution.pin.as_ref().map(|pin| pin.digest),
        hook: None,
    };
    match existing {
        None => {
            edit.add_mcp_server(&name, &resolution.form);
            document.added.push(change);
        }
        Some(server) => update_existing(
            &mut edit,
            &mut document,
            &Update {
                name: &name,
                server,
                resolution: &resolution,
                locked,
                explicit_method: request.method.is_some(),
                change,
                source,
            },
        ),
    }
    let edited = edit.to_text();
    let edited_project = project.with_definition(&edited, &RESERVED_ENV)?;
    let pinned: Vec<_> = resolution
        .pin
        .map(|pin| (component, pin))
        .into_iter()
        .collect();
    let prepinned = Prepinned {
        budget,
        ..Prepinned::components(cx, pinned)
    };
    let pending = resolve_lockfile(cx, &net, &edited_project, &LockMode::Sync, prepinned).await?;
    let update = write_edit(cx, dir, &text, &edited, pending).await?;
    document.lockfile = update.changes;
    document.skills = update.skills;
    document.plugins = update.plugins;
    document.previous_unavailable = update.previous_unavailable;
    document.base = update.base;
    document.warnings.extend(update.warnings);
    Ok(document)
}

/// The document of an added server, before the tables and the lockfile are changed.
fn mcp_document(resolution: &Resolution) -> AddDocument {
    AddDocument {
        schema_version: SCHEMA_VERSION.to_owned(),
        added: Vec::new(),
        updated: Vec::new(),
        unchanged: Vec::new(),
        lockfile: pandra_protocol::LockfileChanges::default(),
        skills: Vec::new(),
        plugins: Vec::new(),
        previous_unavailable: Vec::new(),
        base: None,
        mcp: Some(resolution.mcp.clone()),
        plugin_command: None,
        warnings: resolution.warnings.clone(),
    }
}

/// What updating a table the definition has already needs.
struct Update<'a> {
    name: &'a ServerName,
    server: &'a NativeServer,
    resolution: &'a Resolution,
    locked: Option<&'a pandra_project::LockedMcpServer>,
    explicit_method: bool,
    change: ComponentChange,
    source: String,
}

/// Updates the table of the same server in place when it would write another version or method,
/// and otherwise reports it unchanged, whatever the lockfile had; the lockfile's lines report the
/// pin.
fn update_existing(edit: &mut DefinitionEdit, document: &mut AddDocument, update: &Update<'_>) {
    let new_version = form_version(&update.resolution.form);
    let first_pin =
        matches!(update.server.form, NativeForm::Registry { .. }) && update.locked.is_none();
    let old_version = form_version(&update.server.form);
    let old_method = form_method(&update.server.form);
    let new_method = form_method(&update.resolution.form);
    // A short form that now names several methods is replaced by the full id kept, so the
    // table still builds.
    let was_short = old_method
        .as_deref()
        .is_some_and(|method| ["npm", "pypi", "oci", "remote"].contains(&method));
    // A first pin writes the method it selected, as `pandra lock` records it.
    let writes_method =
        new_method != old_method && (update.explicit_method || was_short || first_pin);
    if old_version == new_version && !writes_method {
        document.unchanged.push(update.change.clone());
    } else {
        edit.update_mcp_server(
            update.name,
            new_version.as_deref(),
            new_method.as_deref().filter(|_| writes_method),
        );
        let mut methods = (None, None);
        if let Some(mcp) = document.mcp.as_mut() {
            // A table without a matching pin selected the method it declares.
            if writes_method && mcp.previous_method.is_none() && update.locked.is_none() {
                mcp.previous_method = old_method.filter(|old| Some(old) != mcp.method.as_ref());
            }
            if mcp.previous_method.is_some() {
                methods = (mcp.previous_method.clone(), mcp.method.clone());
            }
        }
        document.updated.push(ComponentUpdate {
            component: ComponentKind::McpServer,
            name: Some(update.name.to_string()),
            index: None,
            source: update.source.clone(),
            old_source: update.source.clone(),
            old_ref: None,
            new_ref: None,
            // A registry server's version before is its pin's, so that a first pin, even of the
            // version the table declared, is a field of the update's diff; a package's is the
            // table's, which `pandra.lock` does not pin.
            old_version: match update.server.form {
                NativeForm::Registry { .. } => update.locked.map(|locked| locked.version.clone()),
                NativeForm::Package { .. }
                | NativeForm::Remote { .. }
                | NativeForm::Bundled { .. } => old_version,
            },
            new_version,
            old_method: methods.0,
            new_method: methods.1,
            old_revision: None,
            new_revision: None,
            old_digest: update.locked.map(|locked| locked.digest),
            new_digest: update.resolution.pin.as_ref().map(|pin| pin.digest),
            hook: None,
        });
    }
}

/// The version a form pins.
fn form_version(form: &NativeForm) -> Option<String> {
    match form {
        NativeForm::Registry { version, .. } => version.clone(),
        NativeForm::Package { version, .. } => Some(version.clone()),
        NativeForm::Remote { .. } | NativeForm::Bundled { .. } => None,
    }
}

/// The method a registry form selects.
fn form_method(form: &NativeForm) -> Option<String> {
    match form {
        NativeForm::Registry { method, .. } => method.clone(),
        NativeForm::Package { .. } | NativeForm::Remote { .. } | NativeForm::Bundled { .. } => None,
    }
}

/// Resolves the input to the table to write: a registry entry fetched, charged to `budget`, and
/// compiled, a package's version looked up, or a remote as given.
async fn resolve(
    cx: &Context,
    net: &Net<'_>,
    request: &McpAdd,
    name: &ServerName,
    existing: Option<&NativeServer>,
    locked: Option<&pandra_project::LockedMcpServer>,
    budget: &mut Budget,
) -> Result<Resolution, OpError> {
    let mcp = McpAdded {
        name: name.to_string(),
        method: None,
        previous_method: None,
        method_source: None,
        runs: None,
        unsupported: Vec::new(),
        files: None,
        renamed_inputs: None,
    };
    match &request.input {
        McpInput::Registry {
            name: registry,
            version,
        } => {
            let input = RegistryInput {
                name,
                registry,
                version: version.as_deref(),
                existing,
                locked,
            };
            resolve_registry_input(cx, net, request, &input, mcp, budget).await
        }
        McpInput::Npm {
            name: package,
            version,
        }
        | McpInput::Pypi {
            name: package,
            version,
        } => {
            let kind = if matches!(request.input, McpInput::Npm { .. }) {
                PackageKind::Npm
            } else {
                PackageKind::Pypi
            };
            let version = if let Some(version) = version {
                version.clone()
            } else {
                let step = add_version_step(cx, kind, package, request.name.as_ref());
                latest_version(cx, net, kind, package, Some(step)).await?
            };
            native(name, package_form(kind, package, version), mcp)
        }
        McpInput::Oci { image, version } => native(
            name,
            package_form(PackageKind::Oci, image, version.clone()),
            mcp,
        ),
        McpInput::Remote { url } => {
            let form = NativeForm::Remote {
                url: url.clone(),
                transport: RemoteKind::StreamableHttp,
                headers: Vec::new(),
                inputs: BTreeMap::new(),
            };
            native(name, form, mcp)
        }
    }
}

/// `pandra add --mcp KIND:PACKAGE@VERSION`, with `--name` when the command gave one and the file
/// `--config-file` chose: the step of a package its public registry lacks.
fn add_version_step(
    cx: &Context,
    kind: PackageKind,
    package: &str,
    name: Option<&ServerName>,
) -> Remediation {
    let mut args = vec![
        "add".to_owned(),
        "--mcp".to_owned(),
        format!("{}:{package}@{VERSION}", kind.as_str()),
    ];
    if let Some(name) = name {
        args.extend(["--name".to_owned(), name.to_string()]);
    }
    version_step(pandra_command(cx, args))
}

/// A registry name to resolve for the table `name`.
#[derive(Clone, Copy)]
struct RegistryInput<'a> {
    name: &'a ServerName,
    registry: &'a str,
    version: Option<&'a str>,
    existing: Option<&'a NativeServer>,
    locked: Option<&'a pandra_project::LockedMcpServer>,
}

/// Resolves a registry name: the entry fetched against the table's registry, charged to
/// `budget`, compiled with the method `--method`, the locked one, or the table's selects, asked
/// about on a terminal, and kept in the source store.
async fn resolve_registry_input(
    cx: &Context,
    net: &Net<'_>,
    request: &McpAdd,
    input: &RegistryInput<'_>,
    mcp: McpAdded,
    budget: &mut Budget,
) -> Result<Resolution, OpError> {
    let RegistryInput {
        name,
        registry,
        version,
        existing,
        locked,
    } = *input;
    let (registry_url, existing_method) = match existing.map(|server| &server.form) {
        Some(NativeForm::Registry {
            registry_url,
            method,
            ..
        }) => (registry_url.clone(), method.clone()),
        _ => (cx.default_registry_url().to_owned(), None),
    };
    // A re-add without --method keeps the locked selection.
    let previous: Option<&MethodId> = if request.method.is_none() {
        locked.map(|locked| &locked.method)
    } else {
        None
    };
    let selector = request
        .method
        .clone()
        .or_else(|| previous.map(|id| id.as_str().to_owned()))
        .or(existing_method);
    let mut warnings = Vec::new();
    // `pandra add` acts on the current directory, so its steps need not say where they run.
    let project_dir = cx.canonical_current_dir();
    let resolved = resolve_registry(
        cx,
        net,
        &RegistryRequest {
            server: name,
            name: registry,
            registry_url: &registry_url,
            version,
            method: selector.as_deref(),
            previous,
            ask: Ask::OnTerminal,
            // `pandra add` adds or updates the table itself, so no other step can help.
            not_found: None,
            project_dir: &project_dir,
            // The table this command checked is free, so the converted bundle goes there and its
            // manifest's name picks no table; a re-add's table holds the registry entry.
            add: Some(match existing {
                None => Table::Free(name),
                Some(_) => Table::Taken,
            }),
        },
        &mut warnings,
        budget,
    )
    .await?;
    SourceStore::open(cx.dirs()).put(&resolved.content())?;
    let selected = &resolved.server.default;
    let kind = selected.as_str().split(':').next().unwrap_or_default();
    let same_kind = resolved
        .server
        .methods
        .iter()
        .filter(|method| method.id.as_str().split(':').next() == Some(kind))
        .count();
    let written = if same_kind == 1 {
        kind.to_owned()
    } else {
        selected.as_str().to_owned()
    };
    let unsupported = unsupported_of(&resolved.server);
    let runs = resolved
        .server
        .methods
        .iter()
        .find(|method| method.id == *selected)
        .and_then(runs_of);
    let previous_method = locked
        .map(|locked| locked.method.as_str().to_owned())
        .filter(|old| old != selected.as_str());
    Ok(Resolution {
        form: NativeForm::Registry {
            name: registry.to_owned(),
            version: Some(resolved.entry.version.clone()),
            registry_url,
            method: Some(written),
            adjustments: BTreeMap::new(),
        },
        pin: Some(resolved.pin()),
        mcp: McpAdded {
            method: Some(selected.as_str().to_owned()),
            previous_method,
            method_source: Some(match (resolved.chosen, &request.method, &selector) {
                (true, ..) => McpMethodSource::Terminal,
                (false, Some(_), _) => McpMethodSource::Flag,
                (false, None, Some(_)) => McpMethodSource::Project,
                // Without a selector, the entry compiles only with one supported method.
                (false, None, None) => McpMethodSource::Only,
            }),
            runs,
            unsupported,
            ..mcp
        },
        warnings,
    })
}

/// The command line `method` runs, or `None` for a remote.
fn runs_of(method: &pandra_package::Method) -> Option<String> {
    match pandra_package::support(method).execution() {
        Some(pandra_package::Execution::Package(package)) => Some(runner_line(package)),
        _ => None,
    }
}

/// The methods of `server` that cannot be selected, with why.
fn unsupported_of(server: &pandra_package::McpServer) -> Vec<McpUnsupported> {
    server
        .methods
        .iter()
        .filter_map(|method| {
            let support = server.support_of(method);
            (!support.is_supported()).then(|| McpUnsupported {
                method: method.id.as_str().to_owned(),
                reasons: support
                    .unsupported()
                    .iter()
                    .map(ToString::to_string)
                    .collect(),
            })
        })
        .collect()
}

/// A package form of `kind` at `version`, with no arguments, variables, or inputs.
fn package_form(kind: PackageKind, package: &str, version: String) -> NativeForm {
    NativeForm::Package {
        kind,
        name: package.to_owned(),
        version,
        args: Vec::new(),
        env: Vec::new(),
        inputs: BTreeMap::new(),
    }
}

/// The resolution of a package or remote form, refused when `pandra build` would refuse it.
fn native(name: &ServerName, form: NativeForm, mcp: McpAdded) -> Result<Resolution, OpError> {
    let server = NativeServer {
        name: name.clone(),
        required: false,
        form,
    };
    let compiled =
        compile_native(&server).map_err(|error| pandra_project::BuildError::McpServer {
            name: name.clone(),
            error,
        })?;
    // A server that compiled has a default method.
    let runs = compiled.select(None).ok().and_then(runs_of);
    Ok(Resolution {
        form: server.form,
        pin: None,
        mcp: McpAdded { runs, ..mcp },
        warnings: Vec::new(),
    })
}
