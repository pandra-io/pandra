//! Expanding a planned server's inputs into its command, arguments, and headers, what a harness
//! cannot take from it, and the lines that show a server.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use pandra_config::{Configuration, Located, McpConfiguration, ValueSpec};
use pandra_fs::{EnvVars, find_program};
use pandra_harness::{Adapter, RemoteKind};
use pandra_mcp::PackageKind;
use pandra_package::bundle::Runtime;
use pandra_package::{
    Execution, Expanded, InputDecl, InputValue, Piece, RegistryRef, RegistryType, RemoteTransport,
    Untrusted, bundle_command_line, expand_bundle, expand_package, expand_remote, shown_url,
};
use pandra_protocol::{
    McpDestination, McpDestinationKind, McpIdentityDocument, McpIdentityKind, ValueOrigin,
    ValueOriginKind,
};

use super::{
    EffectiveServer, InputValueSource, PlannedExecution, PlannedInput, SecretHeaders, ServerDisplay,
};
use crate::mcp_registry::command_line;
use crate::server_block::{Destination, REPLACED_REMOTE, Row, RowLabel, mcp_server_text};

/// Where the texts of `expanded` and `program` hold `${`, as a place for the details and words
/// for the message. A harness that expands `${NAME}` does so in the command, every argument,
/// environment value, and header value it receives, against its own environment, so such a text
/// would let package text, or a path the user chose, read the harness's variables. A value with a
/// secret in it reaches the harness as a placeholder or a variable reference instead, except that
/// with the proxy off it expands a header's value once more, so the text around a secret in a
/// header counts then.
pub(crate) fn dollar_brace_places(
    expanded: &ExpandedServer,
    program: Option<&str>,
    secret_headers: SecretHeaders,
) -> Vec<(String, String)> {
    let mut places: Vec<(String, String)> = Vec::new();
    if program.is_some_and(|program| program.contains("${")) {
        places.push(("command".to_owned(), "the runner's path".to_owned()));
    }
    let texts: Vec<(String, String, &Expanded, bool)> = match expanded {
        ExpandedServer::Package { args, env, .. } => {
            if args.iter().any(|arg| arg.contains("${")) {
                places.push(("args".to_owned(), "an argument".to_owned()));
            }
            env.iter()
                .map(|(name, value)| {
                    (
                        format!("env.{name}"),
                        format!("environment variable {}", Untrusted(name)),
                        value,
                        false,
                    )
                })
                .collect()
        }
        ExpandedServer::Remote { headers, .. } => headers
            .iter()
            .map(|(name, value)| {
                (
                    format!("headers.{name}"),
                    format!("header {}", Untrusted(name)),
                    value,
                    secret_headers == SecretHeaders::InEnvironment,
                )
            })
            .collect(),
    };
    for (place, what, value, expanded_again) in texts {
        let text_holds = |text: &str| text.contains("${");
        let holds = match value.to_text() {
            Some(text) => text_holds(&text),
            None => {
                expanded_again
                    && value.pieces().iter().any(|piece| match piece {
                        Piece::Text(text) => text_holds(text),
                        Piece::Opaque { .. } => false,
                    })
            }
        };
        if holds {
            places.push((place, what));
        }
    }
    places
}

/// Where a `[runners]` value points: a bare name on `PATH`, otherwise a path resolved as the file
/// writes it (relative to its directory, `~/` expanded).
pub(super) fn configured_runner(
    config: &Configuration,
    written: &Path,
    env: &EnvVars,
    home: &Path,
) -> Option<PathBuf> {
    if written.as_os_str().as_encoded_bytes().contains(&b'/') {
        Some(config.resolve_path_in(written, home))
    } else {
        find_program(&written.to_string_lossy(), env)
    }
}

/// The runner of a registry type and the hint for installing it.
pub(super) fn runner_of(registry_type: &RegistryType) -> Option<(&'static str, &'static str)> {
    let (kind, hint) = match registry_type {
        RegistryType::Npm => (PackageKind::Npm, "install Node.js (npx comes with it)"),
        RegistryType::Pypi => (PackageKind::Pypi, "install uv: https://docs.astral.sh/uv/"),
        RegistryType::Oci => (PackageKind::Oci, "install Docker, or set [runners] docker"),
        RegistryType::Other(_) => return None,
    };
    Some((kind.runner(), hint))
}

/// The runner of a bundled server's runtime, keyed in `[runners]` by the runtime's name, and the
/// hint for installing it; `None` for a `binary` server, whose entry point is its program.
pub(super) fn runtime_runner(runtime: Runtime) -> Option<(&'static str, &'static str)> {
    match runtime {
        Runtime::Node => Some(("node", "install Node.js, or set [runners] node")),
        Runtime::Uv => Some((
            "uv",
            "install uv (https://docs.astral.sh/uv/), or set [runners] uv",
        )),
        Runtime::Binary => None,
    }
}

/// A server's method expanded with its values; a command is a package's shape.
#[derive(Debug)]
pub(crate) enum ExpandedServer {
    Package {
        /// The program a bundled server's runtime names, `node`, `uv`, or the entry point under
        /// the server's directory; `None` for a package or a command, whose program the plan
        /// holds.
        program: Option<String>,
        args: Vec<String>,
        env: Vec<(String, Expanded)>,
    },
    Remote {
        kind: RemoteKind,
        url: String,
        headers: Vec<(String, Expanded)>,
    },
}

/// Where each input of `declared` takes its value from: the assigned configuration's source
/// (unless the author fixes the value), else the author's fixed value, the default, or nothing.
pub(crate) fn planned_inputs(
    declared: &BTreeMap<String, InputDecl>,
    assigned: Option<(&str, &McpConfiguration)>,
    config: Option<&Configuration>,
) -> BTreeMap<String, PlannedInput> {
    declared
        .iter()
        .map(|(input, decl)| {
            let spec = assigned
                .and_then(|(_, configuration)| configuration.inputs.get(input))
                .filter(|_| decl.fixed.is_none());
            let source = match (spec, assigned) {
                (Some(spec), Some((name, _))) => configured_source(name, input, spec, config),
                _ if decl.fixed.is_some() => InputValueSource::Fixed,
                _ if decl.default.is_some() => InputValueSource::Default,
                _ => InputValueSource::Missing,
            };
            let planned = PlannedInput {
                decl: decl.clone(),
                source,
            };
            (input.clone(), planned)
        })
        .collect()
}

/// The values expansion takes: a configured literal as text, a secret as an opaque piece; fixed
/// values and defaults are the package's, which expansion applies itself.
fn values_of(inputs: &BTreeMap<String, PlannedInput>) -> BTreeMap<String, InputValue> {
    inputs
        .iter()
        .filter_map(|(name, input)| {
            let value = match &input.source {
                InputValueSource::Literal { value, .. } => InputValue::Text(value.clone()),
                InputValueSource::Secret { .. } | InputValueSource::Provided { .. } => {
                    InputValue::Opaque
                }
                InputValueSource::Fixed | InputValueSource::Default | InputValueSource::Missing => {
                    return None;
                }
            };
            Some((name.clone(), value))
        })
        .collect()
}

/// Where a configured value comes from, at its key in `[mcp.<mcp_name>]`.
fn configured_source(
    mcp_name: &str,
    input: &str,
    spec: &Located<ValueSpec>,
    config: Option<&Configuration>,
) -> InputValueSource {
    let origin = ValueOrigin {
        kind: ValueOriginKind::File,
        key: Some(format!("mcp.{mcp_name}.inputs.{input}")),
        file: Some(spec.at.file.to_string_lossy().into_owned()),
        line: Some(spec.at.line),
    };
    match &spec.value {
        ValueSpec::Literal(value) => InputValueSource::Literal {
            value: value.clone(),
            origin: Some(origin),
        },
        ValueSpec::Secret { name, format } => InputValueSource::Secret {
            name: name.clone(),
            format: format.clone(),
            source: config
                .and_then(|config| config.secret(name))
                .expect("the reader refuses a reference to an undefined secret")
                .value
                .source
                .clone(),
            origin,
        },
    }
}

/// What a harness cannot take from an MCP server as it is planned, by the harness's name.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Undeliverable {
    /// The harness, when it has no SSE.
    sse: Option<&'static str>,
    /// The harness, when it replaces an argument `~` or a leading `~/` with the home directory.
    tilde: Option<&'static str>,
    /// The harness, when it keeps a remote server's headers in a file.
    headers_in_file: Option<&'static str>,
}

impl Undeliverable {
    /// What `adapter`'s harness cannot take.
    pub(crate) fn of(adapter: &dyn Adapter) -> Self {
        let rules = adapter.rules();
        let harness = adapter.display_name();
        Self {
            sse: (!rules.sse_servers).then_some(harness),
            tilde: rules.tilde_args_expanded.then_some(harness),
            headers_in_file: rules.secret_headers_in_file.then_some(harness),
        }
    }

    /// The harness that keeps a remote server's headers in a file, if this one does.
    pub(crate) fn headers_in_file(&self) -> Option<&'static str> {
        self.headers_in_file
    }

    /// The places and the problems of a remote server's headers that hold a secret, which a
    /// harness that keeps its headers in a file would write to the disk with the secret proxy
    /// off.
    pub(crate) fn secret_header_places(
        &self,
        expanded: &ExpandedServer,
        secret_headers: SecretHeaders,
    ) -> Vec<(String, String)> {
        let (Some(harness), ExpandedServer::Remote { headers, .. }, SecretHeaders::InEnvironment) =
            (self.headers_in_file, expanded, secret_headers)
        else {
            return Vec::new();
        };
        headers
            .iter()
            .filter(|(_, value)| {
                value
                    .pieces()
                    .iter()
                    .any(|piece| matches!(piece, Piece::Opaque { .. }))
            })
            .map(|(name, _)| {
                (
                    format!("headers.{name}"),
                    format!(
                        "header {} holds a secret, which {harness} would keep in a file with the \
                         secret proxy off; turn the secret proxy on to send it",
                        Untrusted(name)
                    ),
                )
            })
            .collect()
    }

    /// The place and the problem of a remote server whose transport the harness lacks.
    pub(crate) fn transport_places(&self, execution: &PlannedExecution) -> Vec<(String, String)> {
        match (execution, self.sse) {
            (PlannedExecution::Method(Execution::Remote(remote)), Some(harness))
                if *remote.transport() == RemoteTransport::Sse =>
            {
                vec![(
                    "transport".to_owned(),
                    format!("it connects over SSE, which {harness} does not support"),
                )]
            }
            _ => Vec::new(),
        }
    }

    /// The problem of a client server's command the harness would rewrite as it does an
    /// argument.
    pub(crate) fn command_problem(&self, command: &str) -> Option<String> {
        let harness = self.tilde?;
        starts_at_home(command).then(|| {
            format!(
                "its command starts with \"~\", which {harness} would replace with the home \
                 directory, so it cannot be sent as written"
            )
        })
    }

    /// The places and the problems of the arguments the harness would rewrite.
    pub(crate) fn argument_places(&self, expanded: &ExpandedServer) -> Vec<(String, String)> {
        match expanded {
            ExpandedServer::Package { args, .. } => self.tilde_args(args),
            ExpandedServer::Remote { .. } => Vec::new(),
        }
    }

    /// The places and the problems of the arguments `args` of a local server that the harness
    /// would rewrite.
    pub(crate) fn tilde_args(&self, args: &[String]) -> Vec<(String, String)> {
        let Some(harness) = self.tilde else {
            return Vec::new();
        };
        args.iter()
            .enumerate()
            .filter(|(_, arg)| starts_at_home(arg))
            .map(|(index, _)| {
                (
                    format!("args[{index}]"),
                    format!(
                        "argument {} starts with \"~\", which {harness} would replace with the \
                         home directory, so it cannot be sent as written",
                        index + 1
                    ),
                )
            })
            .collect()
    }
}

/// Whether `text` starts with `~` as a path does, which a harness that expands it would replace
/// with the home directory.
fn starts_at_home(text: &str) -> bool {
    text == "~" || text.starts_with("~/")
}

/// Expands `execution` with the values of `inputs` for the workspace `workspace`, with a bundled
/// server's directory as `${SERVER_ROOT}`, as every output shows it.
pub(crate) fn expand_in(
    execution: &PlannedExecution,
    inputs: &BTreeMap<String, PlannedInput>,
    workspace: &str,
) -> Result<ExpandedServer, pandra_package::ExpandError> {
    expand_at(execution, inputs, workspace, "${SERVER_ROOT}")
}

/// [`expand_in`], with `server_root` for a bundled server's directory.
pub(crate) fn expand_at(
    execution: &PlannedExecution,
    inputs: &BTreeMap<String, PlannedInput>,
    workspace: &str,
    server_root: &str,
) -> Result<ExpandedServer, pandra_package::ExpandError> {
    let values = values_of(inputs);
    Ok(match execution {
        PlannedExecution::Command(command) => {
            let expanded = command.expand(&values, workspace)?;
            ExpandedServer::Package {
                program: None,
                args: expanded.args,
                env: expanded.env,
            }
        }
        PlannedExecution::Method(Execution::Package(package)) => {
            let expanded = expand_package(package, &values, workspace)?;
            ExpandedServer::Package {
                program: None,
                args: expanded.args,
                env: expanded.env_vars,
            }
        }
        PlannedExecution::Method(Execution::Remote(remote)) => {
            let expanded = expand_remote(remote, &values, workspace)?;
            ExpandedServer::Remote {
                kind: match remote.transport() {
                    RemoteTransport::Sse => RemoteKind::Sse,
                    _ => RemoteKind::StreamableHttp,
                },
                url: expanded.url,
                headers: expanded.headers,
            }
        }
        PlannedExecution::Method(Execution::Bundle(bundle)) => {
            let expanded = expand_bundle(bundle, &values, workspace, server_root)?;
            ExpandedServer::Package {
                program: Some(expanded.program),
                args: expanded.args,
                env: expanded.env_vars,
            }
        }
    })
}

/// What messages show for `server`: what it is, and where it runs or connects with the values
/// of `inputs`, as [`destination_of`] shows it.
pub(crate) fn display(
    server: &EffectiveServer,
    expanded: Option<&ExpandedServer>,
    inputs: &BTreeMap<String, PlannedInput>,
) -> ServerDisplay {
    let (identity, registry) = match &server.execution {
        PlannedExecution::Command(command) => {
            (format!("command {}", Untrusted(&command.program)), None)
        }
        // A replacement's remote comes from the user's configuration, not the package.
        PlannedExecution::Method(Execution::Remote(_)) if server.replaced => {
            (REPLACED_REMOTE.to_owned(), None)
        }
        PlannedExecution::Method(execution) => mcp_server_text(&method_identity(
            server
                .shown
                .as_ref()
                .expect("a method's server is shown")
                .registry
                .as_ref(),
            Some(execution),
        )),
    };
    ServerDisplay {
        identity,
        registry,
        destination: destination_of(&server.execution, server.method.as_str(), expanded, inputs),
    }
}

/// Where a server whose method is `method` runs or connects, as outputs show it with the values
/// of `inputs`: a package's or a bundled server's command line as
/// [`pandra_package::shown_command_line`] writes it; a command's program with its arguments as
/// `expanded` has them, or as written; and a remote's URL as [`pandra_package::shown_url`]
/// expands it, or as written.
pub(crate) fn destination_of(
    execution: &PlannedExecution,
    method: &str,
    expanded: Option<&ExpandedServer>,
    inputs: &BTreeMap<String, PlannedInput>,
) -> Destination {
    let local = |command: Vec<String>| McpDestination {
        kind: McpDestinationKind::Local,
        url: None,
        origin: None,
        command: Some(command),
    };
    let place = match execution {
        PlannedExecution::Command(command) => {
            let args = match expanded {
                Some(ExpandedServer::Package { args, .. }) => args,
                _ => &command.args,
            };
            local(
                std::iter::once(command.program.clone())
                    .chain(args.iter().cloned())
                    .collect(),
            )
        }
        // Values past the bound, which the run refuses, are left out.
        PlannedExecution::Method(Execution::Package(package)) => local(
            command_line(package, &values_of(inputs))
                .or_else(|_| command_line(package, &BTreeMap::new()))
                .expect("planning checked the fixed arguments against the bound")
                .args()
                .to_vec(),
        ),
        PlannedExecution::Method(Execution::Bundle(bundle)) => local(
            bundle_command_line(bundle, &values_of(inputs))
                .or_else(|_| bundle_command_line(bundle, &BTreeMap::new()))
                .expect("planning checked the fixed arguments against the bound"),
        ),
        // The URL alone, so a header without a value yet does not hide where it connects; the
        // caller works out the origin where it needs one.
        PlannedExecution::Method(Execution::Remote(remote)) => McpDestination {
            kind: McpDestinationKind::Remote,
            url: Some(
                shown_url(remote, &values_of(inputs), "")
                    .unwrap_or_else(|_| remote.url().to_owned()),
            ),
            origin: None,
            command: None,
        },
    };
    Destination {
        place,
        method: method.to_owned(),
        supported: true,
    }
}

/// The row messages show for `input`: `Input:` with `<name>`, then `(optional)` and `(secret)`
/// where they hold, then `: <description>`, package text escaped. `pandra run` and
/// `config setup` both show it, so an input reads the same in both.
pub(crate) fn input_row(input: &str, decl: &InputDecl) -> Row {
    let marks = match (decl.is_required, decl.is_secret) {
        (true, false) => "",
        (true, true) => " (secret)",
        (false, false) => " (optional)",
        (false, true) => " (optional, secret)",
    };
    let description = decl
        .description
        .as_deref()
        .map_or_default(|description| format!(": {}", Untrusted(description)));
    Row::one(
        RowLabel::Input,
        format!("{}{marks}{description}", Untrusted(input)),
    )
}

/// The inputs of `inputs` that the configuration or the prompt gives a value, which the
/// allowed-server record keeps as placeholders.
pub(crate) fn supplied_of(inputs: &BTreeMap<String, PlannedInput>) -> BTreeSet<String> {
    inputs
        .iter()
        .filter(|(_, input)| {
            matches!(
                input.source,
                InputValueSource::Literal { .. }
                    | InputValueSource::Secret { .. }
                    | InputValueSource::Provided { .. }
            )
        })
        .map(|(name, _)| name.clone())
        .collect()
}

/// What a server with the MCP Registry entry `registry`, running `execution`, is; a server with
/// neither is a remote the package defines.
pub(super) fn identity_document(
    registry: Option<&RegistryRef>,
    execution: Option<&PlannedExecution>,
) -> McpIdentityDocument {
    match execution {
        Some(PlannedExecution::Command(command)) if registry.is_none() => McpIdentityDocument {
            kind: McpIdentityKind::Command,
            name: Some(command.program.clone()),
            registry: None,
            version: None,
            runtime: None,
            digest: None,
        },
        Some(PlannedExecution::Method(execution)) => method_identity(registry, Some(execution)),
        Some(PlannedExecution::Command(_)) | None => method_identity(registry, None),
    }
}

/// [`identity_document`] of a server that runs one of its methods, `execution`, when it has one.
pub(crate) fn method_identity(
    registry: Option<&RegistryRef>,
    execution: Option<&Execution>,
) -> McpIdentityDocument {
    match (registry, execution) {
        (Some(registry), _) => McpIdentityDocument {
            kind: McpIdentityKind::Registry,
            name: Some(registry.name.clone()),
            registry: Some(registry.url.clone()),
            version: Some(registry.version.clone()),
            runtime: None,
            digest: None,
        },
        (None, Some(Execution::Package(package))) => McpIdentityDocument {
            kind: match package.registry_type() {
                RegistryType::Pypi => McpIdentityKind::Pypi,
                RegistryType::Oci => McpIdentityKind::Oci,
                RegistryType::Npm | RegistryType::Other(_) => McpIdentityKind::Npm,
            },
            name: Some(package.identifier().to_owned()),
            registry: None,
            version: package.version().map(str::to_owned),
            runtime: None,
            digest: None,
        },
        (None, Some(Execution::Bundle(bundle))) => McpIdentityDocument {
            kind: McpIdentityKind::Bundle,
            name: None,
            registry: None,
            version: None,
            runtime: Some(bundle.manifest().runtime().into()),
            digest: Some(*bundle.digest()),
        },
        (None, Some(Execution::Remote(_)) | None) => McpIdentityDocument {
            kind: McpIdentityKind::Remote,
            name: None,
            registry: None,
            version: None,
            runtime: None,
            digest: None,
        },
    }
}
