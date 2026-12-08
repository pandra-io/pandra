//! The typed view of a method body and whether this specification can run it (section 4.1).

use std::collections::BTreeMap;
use std::fmt;

use super::bundle::BundleExecution;
use super::input::{InputDecl, InputFormat, InputProblem};
use super::method::{Method, MethodId};
use super::template::Template;
use super::version::is_semver;
use crate::digest::Digest;
use crate::display::Untrusted;

mod read;

pub(super) use read::read;

/// The `npm` runner, and the only `runtimeHint` allowed for `npm`.
pub(super) const NPX: &str = "npx";
/// The `pypi` runner, and the only `runtimeHint` allowed for `pypi`.
pub(super) const UVX: &str = "uvx";
/// The `oci` runner, and the only `runtimeHint` allowed for `oci`.
pub(super) const DOCKER: &str = "docker";

/// The most characters in an OCI tag.
const MAX_OCI_TAG_CHARS: usize = 128;
/// The fewest hex digits in an OCI digest (128 bits), as the distribution reference grammar
/// requires.
const MIN_OCI_DIGEST_HEX_CHARS: usize = 32;
/// The most characters in an npm package name.
const MAX_NPM_NAME_CHARS: usize = 214;
/// The environment variables every runner reads as its own configuration, in uppercase.
const RUNNER_ENV_NAMES: &[&str] = &[
    "PATH",
    "HOME",
    "TMPDIR",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "NO_PROXY",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
];
/// The beginnings of the environment variables every runner reads as its own configuration: the
/// dynamic loader's and the XDG base directories.
const RUNNER_ENV_PREFIXES: &[&str] = &["LD_", "DYLD_", "XDG_"];
/// The environment variables that tools the `npm` and `pypi` runners start while building a
/// package from source read as their own configuration, in uppercase: those of shells, make, C
/// compilers and linkers, pkg-config, the Rust compiler, and node-gyp, which runs the `PYTHON`
/// interpreter.
const BUILD_ENV_NAMES: &[&str] = &[
    "BASH_ENV",
    "ENV",
    "MAKE",
    "MAKEFLAGS",
    "MFLAGS",
    "GNUMAKEFLAGS",
    "CC",
    "CXX",
    "CPP",
    "LD",
    "AR",
    "CFLAGS",
    "CXXFLAGS",
    "CPPFLAGS",
    "LDFLAGS",
    "LDSHARED",
    "ARCHFLAGS",
    "PKG_CONFIG",
    "PKG_CONFIG_PATH",
    "RUSTC",
    "RUSTC_WRAPPER",
    "RUSTFLAGS",
    "PYTHON",
];
/// The beginnings of the environment variables those build tools read: those of Git, Cargo,
/// `CMake`, and node-gyp.
const BUILD_ENV_PREFIXES: &[&str] = &["GIT_", "CARGO_", "CMAKE_", "GYP_"];

/// The fields of a `server.json` `Input`, which arguments, environment variables, headers, and
/// variables share.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InputFields {
    /// What the input is for.
    pub description: Option<String>,
    /// Whether the input needs a value (`isRequired`).
    pub is_required: bool,
    /// Whether the value is a secret (`isSecret`).
    pub is_secret: bool,
    /// The value used when the user gives none.
    pub default: Option<String>,
    /// The only values allowed, or empty for any value.
    pub choices: Vec<String>,
    /// The `format` as written; `None` means `string`.
    pub format: Option<InputFormat>,
    /// The `value` as written: fixed by the author when it contains no placeholder, and otherwise
    /// a template that refers to `variables`.
    pub value: Option<String>,
    /// The inputs that `value` refers to, by name. Always empty in a variable itself.
    pub variables: BTreeMap<String, InputFields>,
}

impl InputFields {
    /// Returns the value the author fixed: a `value` that contains no placeholder, whatever
    /// `variables` declares (section 4.3). A malformed `value` is not fixed; it is reported as a
    /// malformed template.
    pub(super) fn fixed(&self) -> Option<&str> {
        self.value.as_deref().filter(|value| {
            Template::parse(value).is_ok_and(|template| template.placeholders().next().is_none())
        })
    }
}

/// A `server.json` `PositionalArgument` or `NamedArgument`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Argument {
    /// A value inserted on the command line as is.
    Positional {
        /// The name that identifies the argument (`valueHint`), which is not on the command line.
        value_hint: Option<String>,
        /// The input fields.
        fields: InputFields,
    },
    /// A `--flag=value` argument.
    Named {
        /// The flag, including its leading dashes.
        name: String,
        /// The input fields.
        fields: InputFields,
    },
}

/// A `server.json` `KeyValueInput`: an environment variable or a header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyValue {
    /// The name of the environment variable or header.
    pub name: String,
    /// The input fields.
    pub fields: InputFields,
}

/// The `registryType` of a package.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum RegistryType {
    /// `npm`, run with `npx`.
    Npm,
    /// `pypi`, run with `uvx`.
    Pypi,
    /// `oci`, run with `docker`.
    Oci,
    /// Any other type, which makes the method unsupported.
    Other(String),
}

impl RegistryType {
    /// Reports whether the runner of any known type reads the environment variable `name` as its
    /// own configuration, as the package rules check for one type (section 4.1): a variable that
    /// reaches a harness's whole environment reaches every runner it starts, whatever the
    /// server's own type.
    pub fn configures_any_runner(name: &str) -> bool {
        [Self::Npm, Self::Pypi, Self::Oci]
            .iter()
            .any(|known| known.configures_runner(name))
    }

    /// Returns the type that `registryType` names.
    fn from_name(name: &str) -> Self {
        [Self::Npm, Self::Pypi, Self::Oci]
            .into_iter()
            .find(|known| known.as_str() == name)
            .unwrap_or_else(|| Self::Other(name.to_owned()))
    }

    /// Returns the `runtimeHint` and `registryBaseUrl` allowed for this type, or `None` for a type
    /// without a runner.
    fn defaults(&self) -> Option<(&'static str, &'static str)> {
        match self {
            Self::Npm => Some((NPX, "https://registry.npmjs.org")),
            Self::Pypi => Some((UVX, "https://pypi.org")),
            Self::Oci => Some((DOCKER, "https://docker.io")),
            Self::Other(_) => None,
        }
    }

    /// Returns the type as written in `registryType`.
    pub fn as_str(&self) -> &str {
        match self {
            Self::Npm => "npm",
            Self::Pypi => "pypi",
            Self::Oci => "oci",
            Self::Other(name) => name,
        }
    }

    /// Reports whether the runner of this type, or a tool it starts while installing the package,
    /// reads the environment variable `name` as its own configuration (section 4.1), compared
    /// ignoring ASCII case, so that a value set for the server could select another registry,
    /// daemon, interpreter, or compiler, or run code before the package does.
    pub(crate) fn configures_runner(&self, name: &str) -> bool {
        // The names the type adds, the beginnings of names, and the names under those beginnings
        // that the runner does not read.
        let (exact, beginnings, except): (&[&str], &[&str], &[&str]) = match self {
            // `PREFIX` is npm's global prefix, which also places its global npmrc.
            Self::Npm => (
                &["PREFIX"],
                &["NODE_", "NPM_CONFIG_", "COREPACK_"],
                &["NODE_ENV"],
            ),
            Self::Pypi => (&["VIRTUAL_ENV"], &["UV_", "PIP_", "PYTHON"], &[]),
            // A Docker-compatible CLI run as `docker`, such as Podman, reads the `CONTAINER*`
            // and registry names to choose its service, registries, and credentials.
            Self::Oci => (
                &[
                    "CONTAINER_HOST",
                    "CONTAINER_CONNECTION",
                    "CONTAINER_SSHKEY",
                    "REGISTRY_AUTH_FILE",
                ],
                &["DOCKER_", "BUILDKIT_", "CONTAINERS_"],
                &[],
            ),
            Self::Other(_) => (&[], &[], &[]),
        };
        let upper = name.to_ascii_uppercase();
        let listed = |list: &[&str]| list.contains(&upper.as_str());
        let prefixed = |list: &[&str]| list.iter().any(|prefix| upper.starts_with(prefix));
        // `npx` and `uvx` may build the package from source, which `docker run` never does.
        let builds_from_source = matches!(self, Self::Npm | Self::Pypi);
        listed(RUNNER_ENV_NAMES)
            || prefixed(RUNNER_ENV_PREFIXES)
            || listed(exact)
            || (prefixed(beginnings) && !listed(except))
            || (builds_from_source && (listed(BUILD_ENV_NAMES) || prefixed(BUILD_ENV_PREFIXES)))
    }

    /// Reports whether `identifier` is a name this type defines: an npm package name, a `pypi`
    /// project name, or an `oci` repository name with an optional tag or digest (section 4.1).
    /// None of these grammars allows `=` or whitespace, and no name starts with `-`, so the runner
    /// never reads an identifier as one of its options. A type without a runner accepts any
    /// identifier.
    pub(super) fn defines_identifier(&self, identifier: &str) -> bool {
        match self {
            Self::Npm => is_npm_name(identifier),
            Self::Pypi => is_pypi_name(identifier),
            Self::Oci => is_oci_reference(identifier),
            Self::Other(_) => true,
        }
    }
}

/// Reports whether `name` is an npm package name, optionally scoped, that does not start with `-`:
/// `^(?:@[a-z0-9-~][a-z0-9-._~]*/)?[a-z0-9-~][a-z0-9-._~]*$`, at most 214 characters. npm allows a
/// leading `-`, which section 4.1 does not, since `npx` would read it as an option; a scoped name
/// starts with `@`, so its scope and name may start with `-`.
fn is_npm_name(name: &str) -> bool {
    /// Reports whether `part` is a scope or a name without its scope.
    fn is_part(part: &str) -> bool {
        let mut bytes = part.bytes();
        bytes
            .next()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-~".contains(&b))
            && bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-._~".contains(&b))
    }
    let unscoped = match name.strip_prefix('@') {
        Some(scoped) => match scoped.split_once('/') {
            Some((scope, unscoped)) if is_part(scope) => unscoped,
            _ => return false,
        },
        None => name,
    };
    // Every byte is ASCII once `is_part` passes, so bytes count characters.
    !name.starts_with('-') && is_part(unscoped) && name.len() <= MAX_NPM_NAME_CHARS
}

/// Reports whether `name` is a `pypi` project name as PEP 508 defines it:
/// `^([A-Za-z0-9]|[A-Za-z0-9][A-Za-z0-9._-]*[A-Za-z0-9])$`.
fn is_pypi_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    bytes.first().is_some_and(u8::is_ascii_alphanumeric)
        && bytes.last().is_some_and(u8::is_ascii_alphanumeric)
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(b))
}

/// Reports whether `reference` follows the OCI distribution reference grammar:
/// `[<domain>/]<path>[:<tag>][@<digest>]`.
fn is_oci_reference(reference: &str) -> bool {
    let ImageRef { name, tag, digest } = ImageRef::parse(reference);
    let path = match name.split_once('/') {
        // A first component that is not a domain is part of the path.
        Some((domain, path)) if is_oci_domain(domain) => path,
        _ => name,
    };
    path.split('/').all(is_oci_path_component)
        && tag.is_none_or(is_oci_tag)
        && digest.is_none_or(is_oci_digest)
}

/// Reports whether `domain` is a registry host with an optional port: dot-separated components
/// of `[a-zA-Z0-9]` with inner `-`, or an IPv6 address in brackets, then `:` and digits.
fn is_oci_domain(domain: &str) -> bool {
    let (host_ok, port) = if let Some(rest) = domain.strip_prefix('[') {
        let Some((address, port)) = rest.split_once(']') else {
            return false;
        };
        let address_ok =
            !address.is_empty() && address.bytes().all(|b| b.is_ascii_hexdigit() || b == b':');
        (address_ok, port)
    } else {
        let (host, port) = domain
            .find(':')
            .map_or((domain, ""), |index| domain.split_at(index));
        let component_ok = |component: &str| {
            let bytes = component.as_bytes();
            bytes.first().is_some_and(u8::is_ascii_alphanumeric)
                && bytes.last().is_some_and(u8::is_ascii_alphanumeric)
                && bytes
                    .iter()
                    .all(|b| b.is_ascii_alphanumeric() || *b == b'-')
        };
        (host.split('.').all(component_ok), port)
    };
    let port_ok = port.is_empty()
        || port
            .strip_prefix(':')
            .is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()));
    host_ok && port_ok
}

/// Reports whether `component` is a repository path component as the OCI distribution
/// specification defines it: `[a-z0-9]+(?:(?:[._]|__|[-]+)[a-z0-9]+)*`.
pub fn is_oci_path_component(component: &str) -> bool {
    let bytes = component.as_bytes();
    let alphanumeric = |b: &u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    let mut index = 0;
    loop {
        let run = bytes[index..]
            .iter()
            .take_while(|b| alphanumeric(b))
            .count();
        if run == 0 {
            return false;
        }
        index += run;
        let separator = match bytes[index..] {
            [] => return true,
            [b'_', b'_', ..] => 2,
            [b'.' | b'_', ..] => 1,
            [b'-', ..] => bytes[index..].iter().take_while(|b| **b == b'-').count(),
            _ => return false,
        };
        index += separator;
    }
}

/// Reports whether `tag` is an OCI tag: `[A-Za-z0-9_][A-Za-z0-9_.-]{0,127}`.
pub fn is_oci_tag(tag: &str) -> bool {
    let word = |b: &u8| b.is_ascii_alphanumeric() || *b == b'_';
    let bytes = tag.as_bytes();
    bytes.first().is_some_and(word)
        && bytes.iter().all(|b| word(b) || b".-".contains(b))
        && bytes.len() <= MAX_OCI_TAG_CHARS
}

/// Reports whether `digest` is a digest as the reference grammar writes it:
/// `[A-Za-z][A-Za-z0-9]*(?:[-_+.][A-Za-z][A-Za-z0-9]*)*:[0-9a-fA-F]{32,}`.
fn is_oci_digest(digest: &str) -> bool {
    let Some((algorithm, hex)) = digest.split_once(':') else {
        return false;
    };
    let component_ok = |component: &str| {
        let bytes = component.as_bytes();
        bytes.first().is_some_and(u8::is_ascii_alphabetic)
            && bytes.iter().all(u8::is_ascii_alphanumeric)
    };
    algorithm.split(['-', '_', '+', '.']).all(component_ok)
        && hex.len() >= MIN_OCI_DIGEST_HEX_CHARS
        && hex.bytes().all(|b| b.is_ascii_hexdigit())
}

impl fmt::Display for RegistryType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The typed view of a supported package method, which only [`Support::execution`] returns, so
/// that nothing expands a method [`support`] has not accepted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageExecution {
    registry_type: RegistryType,
    identifier: String,
    version: Option<String>,
    package_arguments: Vec<Argument>,
    environment_variables: Vec<KeyValue>,
}

impl PackageExecution {
    /// Returns the registry the package comes from.
    pub fn registry_type(&self) -> &RegistryType {
        &self.registry_type
    }

    /// Returns the package name, or for `oci` the image reference, as written.
    pub fn identifier(&self) -> &str {
        &self.identifier
    }

    /// Returns the package version, as written.
    pub fn version(&self) -> Option<&str> {
        self.version.as_deref()
    }

    /// Returns the arguments passed to the package.
    pub fn package_arguments(&self) -> &[Argument] {
        &self.package_arguments
    }

    /// Returns the environment variables the package receives.
    pub fn environment_variables(&self) -> &[KeyValue] {
        &self.environment_variables
    }
}

/// The `type` of a remote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteTransport {
    /// `streamable-http`.
    StreamableHttp,
    /// `sse`.
    Sse,
    /// Any other type, which makes the method unsupported.
    Other(String),
}

impl RemoteTransport {
    /// Returns the transport that `type` names.
    fn from_name(name: &str) -> Self {
        [Self::StreamableHttp, Self::Sse]
            .into_iter()
            .find(|known| known.as_str() == name)
            .unwrap_or_else(|| Self::Other(name.to_owned()))
    }

    /// Returns the type as written.
    pub fn as_str(&self) -> &str {
        match self {
            Self::StreamableHttp => "streamable-http",
            Self::Sse => "sse",
            Self::Other(name) => name,
        }
    }
}

impl fmt::Display for RemoteTransport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The typed view of a supported remote method, which only [`Support::execution`] returns, so that
/// nothing expands a method [`support`] has not accepted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteExecution {
    transport: RemoteTransport,
    url: String,
    headers: Vec<KeyValue>,
    variables: BTreeMap<String, InputFields>,
}

impl RemoteExecution {
    /// A remote with only `url` and its `variables`, no headers: what decides where a server
    /// connects. It is built only inside this crate, so nothing else expands a method `support`
    /// has not accepted.
    pub(crate) fn url_only(url: &str, variables: BTreeMap<String, InputFields>) -> Self {
        Self {
            transport: RemoteTransport::StreamableHttp,
            url: url.to_owned(),
            headers: Vec::new(),
            variables,
        }
    }

    /// Returns the transport.
    pub fn transport(&self) -> &RemoteTransport {
        &self.transport
    }

    /// Returns the URL template, as written.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// Returns the headers sent with each request.
    pub fn headers(&self) -> &[KeyValue] {
        &self.headers
    }

    /// Returns the inputs that the URL refers to, by name.
    pub fn variables(&self) -> &BTreeMap<String, InputFields> {
        &self.variables
    }
}

/// The typed view of a supported method body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Execution {
    /// A local package.
    Package(PackageExecution),
    /// A remote endpoint.
    Remote(RemoteExecution),
    /// A bundled server's code (section 4.5).
    Bundle(BundleExecution),
}

/// A reason a method cannot be run, which consumers report instead of selecting the method.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Unsupported {
    /// A `registryType` other than `npm`, `pypi`, and `oci`.
    RegistryType(String),
    /// A package transport other than `stdio`.
    PackageTransport(String),
    /// A remote transport other than `streamable-http` and `sse`.
    RemoteTransport(String),
    /// A `runtimeHint` other than the default of the registry type.
    RuntimeHint(String),
    /// A `registryBaseUrl` other than the default of the registry type.
    RegistryBaseUrl(String),
    /// Non-empty `runtimeArguments`.
    RuntimeArguments,
    /// A `fileSha256`.
    FileSha256,
    /// An argument with `isRepeated: true`.
    RepeatedArgument,
    /// An `identifier` that is not a name its registry type defines, which a runner could read as
    /// one of its own options.
    Identifier {
        /// The registry type whose names the identifier must follow.
        registry_type: RegistryType,
        /// The `identifier`, as written.
        identifier: String,
    },
    /// A package that is not pinned to one exact version.
    UnpinnedVersion {
        /// The `identifier`, as written.
        identifier: String,
        /// The `version`, as written.
        version: Option<String>,
    },
    /// An npm `version` ending in `.tgz`, `.tar`, or `.tar.gz` in any letter case, which npm reads
    /// as a local file, as written.
    TarballVersion(String),
    /// An environment variable of an `oci` package whose value holds a secret input, by the
    /// variable's name, with the effective secrecy of section 4.3; Docker keeps environment
    /// values in the container configuration.
    SecretInOciEnvVar(String),
    /// An environment variable name that does not match `[A-Za-z_][A-Za-z0-9_]*`, which no
    /// runner can pass on reliably: `docker run -e A=x` would set a value of its own.
    EnvVarName(String),
    /// An environment variable, as written, that the runner, or a tool it starts while installing
    /// the package, reads as its own configuration, such as `npm_config_registry`, `DOCKER_HOST`,
    /// or `CC`, whoever supplies its value.
    RunnerEnvVar(String),
    /// A header `name` that is not an HTTP token (RFC 9110, section 5.6.2), which no request can
    /// carry as written.
    HeaderName(String),
    /// A header that the HTTP client sets itself, such as `Host` or `Transfer-Encoding`, or that
    /// the MCP client sets for its transport, such as `Mcp-Session-Id`, by its name as written; a
    /// fixed `Host` could send the request to another virtual host.
    ClientHeader(String),
    /// Two environment variables with this `name`, which one process cannot both receive.
    DuplicateEnvVar(String),
    /// Two headers whose names are equal ignoring ASCII case, as HTTP compares them; the name is
    /// the later one as written.
    DuplicateHeader(String),
    /// An id that another method of the same server also has, which the registry allows and no
    /// selection or grant could tell apart; only [`McpServer::support_of`](super::McpServer)
    /// reports it, since it needs the other methods.
    DuplicateId(MethodId),
    /// A field that the specification does not define, by its path, such as
    /// `packageArguments[0].foo`.
    UnknownField(String),
    /// A break of the rules on input names, secrets, or placeholders (section 4.3).
    Input(InputProblem),
    /// `${WORKSPACE}` in a remote's URL, a header value, or the value of a variable either
    /// refers to, which would send the workspace's path to the server; `place` names where.
    WorkspaceInRemote {
        /// Where: `url`, `header <name>`, or `variable <name>`.
        place: String,
    },
    /// A field that the specification or the `server.json` schema defines, by its path, that is
    /// missing where it is required or has a value the schema does not allow. It is the only
    /// reason given for such a body, which is read no further.
    Malformed(String),
}

impl fmt::Display for Unsupported {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Most reasons name one value of the method, which is shown inert between two texts.
        let (before, value, after): (&str, &str, &str) = match self {
            Self::RuntimeArguments => return f.write_str("runtime arguments are not supported"),
            Self::FileSha256 => return f.write_str("`fileSha256` is not supported"),
            Self::RepeatedArgument => return f.write_str("repeated arguments are not supported"),
            Self::Input(problem) => return problem.fmt(f),
            Self::WorkspaceInRemote { .. } => {
                return f.write_str("${WORKSPACE} cannot be used in a remote URL or header");
            }
            Self::Identifier {
                registry_type,
                identifier,
            } => {
                let name = match registry_type {
                    RegistryType::Npm => "an npm package name",
                    RegistryType::Pypi => "a PyPI project name",
                    RegistryType::Oci => "an OCI repository name with an optional tag or digest",
                    RegistryType::Other(_) => "a name its registry type defines",
                };
                return write!(f, "identifier \"{}\" is not {name}", Untrusted(identifier));
            }
            Self::UnpinnedVersion {
                identifier,
                version,
            } => {
                write!(f, "package {}", Untrusted(identifier))?;
                if let Some(version) = version {
                    write!(f, " (version {})", Untrusted(version))?;
                }
                return f.write_str(" is not pinned to one exact version");
            }
            Self::RegistryType(name) => ("registry type `", name, "` has no runner"),
            Self::PackageTransport(name) => (
                "package transport `",
                name,
                "` is not supported, only `stdio`",
            ),
            Self::RemoteTransport(name) => ("remote transport `", name, "` is not supported"),
            Self::RuntimeHint(hint) => ("runtime hint `", hint, "` is not the default runner"),
            Self::RegistryBaseUrl(url) => {
                ("registry base URL ", url, " is not the default registry")
            }
            Self::TarballVersion(version) => (
                "npm version ",
                version,
                " ends in `.tgz`, `.tar`, or `.tar.gz`, which npm reads as a local file",
            ),
            Self::SecretInOciEnvVar(_) => {
                return f.write_str("a secret input in an environment variable of an oci package");
            }
            Self::EnvVarName(name) => (
                "environment variable name \"",
                name,
                "\" does not match [A-Za-z_][A-Za-z0-9_]*",
            ),
            Self::RunnerEnvVar(name) => (
                "environment variable ",
                name,
                " is configuration the runner reads itself",
            ),
            Self::HeaderName(name) => ("header name \"", name, "\" is not an HTTP token"),
            Self::ClientHeader(name) => {
                ("header ", name, " is set by the HTTP or MCP client itself")
            }
            Self::DuplicateEnvVar(name) => {
                ("environment variable ", name, " is set more than once")
            }
            Self::DuplicateHeader(name) => {
                ("header ", name, " is set more than once, ignoring case")
            }
            Self::DuplicateId(id) => ("method ", id.as_str(), " is listed more than once"),
            Self::UnknownField(field) => ("field `", field, "` is not defined"),
            Self::Malformed(field) => (
                "field `",
                field,
                "` is missing, has the wrong type, or has a value the schema does not allow",
            ),
        };
        write!(f, "{before}{}{after}", Untrusted(value))
    }
}

/// Whether a method can be run: the reasons it cannot, or the typed view to expand, and the
/// method's inputs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Support {
    /// The typed view of the body, present exactly when `unsupported` is empty.
    execution: Option<Execution>,
    /// Every reason the method cannot be run, without repeats.
    unsupported: Vec<Unsupported>,
    /// The inputs of the method, by name.
    inputs: BTreeMap<String, InputDecl>,
}

impl Support {
    /// Reports whether the method can be run.
    pub fn is_supported(&self) -> bool {
        self.unsupported.is_empty()
    }

    /// Returns every reason the method cannot be run, without repeats; empty when it can.
    pub fn unsupported(&self) -> &[Unsupported] {
        &self.unsupported
    }

    /// Returns the typed view to expand with [`expand_package`](crate::expand_package) or
    /// [`expand_remote`](crate::expand_remote), or `None` when the method cannot be run.
    pub fn execution(&self) -> Option<&Execution> {
        self.execution.as_ref()
    }

    /// Returns the inputs of the method by name (section 4.3), from every place a method can use
    /// one, supported or not. The occurrences of a name are one input, declared by the first and
    /// with the effective secrecy; [`Unsupported::Input`] reports occurrences that disagree. A
    /// body that breaks the schema ([`Unsupported::Malformed`]) is not read, so it has none.
    pub fn inputs(&self) -> &BTreeMap<String, InputDecl> {
        &self.inputs
    }

    /// Returns this support with `reason` added, so that the method cannot be run; a reason found
    /// outside the body, such as an id shared with another method of the server.
    pub(super) fn and_unsupported(mut self, reason: Unsupported) -> Self {
        if !self.unsupported.contains(&reason) {
            self.unsupported.push(reason);
        }
        self.execution = None;
        self
    }
}

/// Builds the typed view of `method` and decides whether it can be run (section 4.1).
///
/// The body is read once, checking the constraints that its definition in the `server.json`
/// schema of 2025-12-11 (`Package` or `RemoteTransport`) puts on the fields it defines. Only a
/// supported method has a typed view, so it is the only kind that can be expanded. The first field
/// of each object, in key order, that the specification does not define is reported as
/// [`Unsupported::UnknownField`], the others are ignored, and every break of the rules on input
/// names, secrets, and placeholders (section 4.3) is reported as [`Unsupported::Input`].
///
/// A field that the specification or the `server.json` schema defines and that has a value of the
/// wrong JSON type or is missing where it is required, or an argument `type` or input `format`
/// outside its enumeration, makes the body unreadable (section 4.2): the result is
/// [`Unsupported::Malformed`], naming the first field found at fault, and no inputs. The other
/// breaks of the schema leave the body readable, because a reason of section 4.1 already makes the
/// method unsupported: the pattern of `fileSha256`, a `version` that cannot be pinned, and a
/// transport or remote `type` other than the supported ones. The pattern of a transport's `url`
/// applies to the expanded URL instead (section 4.3), which
/// [`expand_remote`](crate::expand_remote) checks, and the schema's `format` keywords, such as
/// `uri`, are annotations and are not checked.
pub fn support(method: &Method) -> Support {
    read(method).support
}

/// An OCI image reference split as `<name>[:<tag>][@<digest>]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ImageRef<'a> {
    /// The repository, with its registry host and port.
    pub(super) name: &'a str,
    /// The tag, without its `:`.
    pub(super) tag: Option<&'a str>,
    /// The digest, without its `@`.
    pub(super) digest: Option<&'a str>,
}

impl<'a> ImageRef<'a> {
    /// Splits `reference`; a `:` before the last `/` belongs to a registry port, not a tag.
    pub(super) fn parse(reference: &'a str) -> Self {
        let (rest, digest) = match reference.split_once('@') {
            Some((rest, digest)) => (rest, Some(digest)),
            None => (reference, None),
        };
        let (name, tag) = match rest.rsplit_once(':') {
            Some((name, tag)) if !tag.contains('/') => (name, Some(tag)),
            _ => (rest, None),
        };
        Self { name, tag, digest }
    }

    /// Reports whether the reference pins one image: by a SHA-256 digest with no tag or `version`,
    /// or by an exact semantic version as the tag or `version`, which agree when both are given.
    fn is_pinned(self, version: Option<&str>) -> bool {
        match (self.tag, self.digest) {
            (None, Some(digest)) => version.is_none() && digest.parse::<Digest>().is_ok(),
            (Some(_), Some(_)) => false,
            (Some(tag), None) => is_semver_tag(tag) && version.is_none_or(|version| version == tag),
            (None, None) => version.is_some_and(is_semver_tag),
        }
    }
}

/// Reports whether `version` is one exact semantic version that is also an OCI tag: without build
/// metadata, since tags do not allow `+`, and at most 128 characters.
fn is_semver_tag(version: &str) -> bool {
    version.len() <= MAX_OCI_TAG_CHARS && !version.contains('+') && is_semver(version)
}

/// The parts of a package body that use inputs but that a supported method lacks, so that the
/// typed view leaves them out: runtime arguments, and the `url` and `headers` of a transport other
/// than `stdio`.
#[derive(Debug, Default)]
pub(super) struct UnsupportedParts {
    /// `runtimeArguments`.
    pub(super) runtime_arguments: Vec<Argument>,
    /// The transport's `url`.
    pub(super) url: Option<String>,
    /// The transport's `headers`.
    pub(super) headers: Vec<KeyValue>,
}

#[cfg(test)]
mod tests;
