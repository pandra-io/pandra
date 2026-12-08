//! The typed forms of an `[mcp-servers.<name>]` table.

use std::collections::BTreeMap;

use pandra_package::bundle::Runtime;
use pandra_package::{
    Digest, EnvVarName, InputFormat, ServerName, is_npm_version, is_oci_tag, is_pep440, is_semver,
};

/// One `[mcp-servers.<name>]` table of `pandra.toml`, or a replacement in `config.toml`, as typed
/// values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeServer {
    /// The name the harness sees.
    pub name: ServerName,
    /// Whether the agent cannot do its job without the server.
    pub required: bool,
    /// Where the server comes from.
    pub form: NativeForm,
}

/// The four forms a definition can declare.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NativeForm {
    /// An MCP Registry entry.
    Registry {
        /// The server's name in the registry.
        name: String,
        /// The exact version, or `None` for the newest when locking.
        version: Option<String>,
        /// The registry's base URL, normalized, the default filled.
        registry_url: String,
        /// The default method: a full id or a short form.
        method: Option<String>,
        /// Changes to the entry's inputs, by input name.
        adjustments: BTreeMap<String, InputAdjustment>,
    },
    /// An npm, `PyPI`, or OCI package run over stdio.
    Package {
        /// The package type.
        kind: PackageKind,
        /// The package name; for `oci`, the repository.
        name: String,
        /// The exact version; for `oci`, a semantic version tag or `sha256:<hex>`.
        version: String,
        /// The arguments after the package, each one positional argument.
        args: Vec<String>,
        /// The environment variables.
        env: Vec<(EnvVarName, String)>,
        /// The inputs the arguments and variables refer to.
        inputs: BTreeMap<String, NativeInput>,
    },
    /// A remote endpoint.
    Remote {
        /// The URL template.
        url: String,
        /// The transport.
        transport: RemoteKind,
        /// The headers, in order.
        headers: Vec<(String, String)>,
        /// The inputs the URL and headers refer to.
        inputs: BTreeMap<String, NativeInput>,
    },
    /// Code the agent carries in a directory of its project, run by a runtime over stdio.
    Bundled {
        /// The runtime that runs the entry point.
        runtime: Runtime,
        /// The server's directory, relative to the project directory and strictly inside it.
        path: String,
        /// The entry point, a package path relative to `path`.
        entry: String,
        /// The arguments after the entry point, each a template `Template::parse_bundled` reads.
        args: Vec<String>,
        /// The environment variables, their values as the arguments are.
        env: Vec<(EnvVarName, String)>,
        /// The inputs the arguments and variables refer to; none has `choices`.
        inputs: BTreeMap<String, NativeInput>,
    },
}

/// The package types a definition can name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackageKind {
    /// An npm package, run with `npx`.
    Npm,
    /// A `PyPI` project, run with `uvx`.
    Pypi,
    /// An OCI image, run with `docker`.
    Oci,
}

impl PackageKind {
    /// Every package type, in the order the specification lists them.
    pub const ALL: [Self; 3] = [Self::Npm, Self::Pypi, Self::Oci];

    /// The package type that `name` names, or `None` for a name no form allows.
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == name)
    }

    /// The `registryType` and the `package` value: `npm`, `pypi`, or `oci`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Npm => "npm",
            Self::Pypi => "pypi",
            Self::Oci => "oci",
        }
    }

    /// The runner that starts the package: `npx`, `uvx`, or `docker`.
    pub fn runner(self) -> &'static str {
        match self {
            Self::Npm => "npx",
            Self::Pypi => "uvx",
            Self::Oci => "docker",
        }
    }
}

/// The transports of a remote server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteKind {
    /// Streamable HTTP, the default.
    StreamableHttp,
    /// Server-sent events.
    Sse,
}

impl RemoteKind {
    /// Every transport, the default first.
    pub const ALL: [Self; 2] = [Self::StreamableHttp, Self::Sse];

    /// The transport that `name` names, or `None` for a name no form allows.
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == name)
    }

    /// The `type` value: `streamable-http` or `sse`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::StreamableHttp => "streamable-http",
            Self::Sse => "sse",
        }
    }
}

/// An input a package, remote, or bundled form declares.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NativeInput {
    /// What the input is for.
    pub description: Option<String>,
    /// Whether the input needs a value.
    pub required: bool,
    /// Whether the value is a secret.
    pub secret: bool,
    /// The value used when the user gives none.
    pub default: Option<String>,
    /// The only values allowed, or empty for any value.
    pub choices: Vec<String>,
    /// The form a value must have.
    pub format: InputFormat,
}

/// A change a registry form makes to one of the entry's inputs.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct InputAdjustment {
    /// A description replacing the entry's.
    pub description: Option<String>,
    /// A default replacing the entry's; never for a secret input.
    pub default: Option<String>,
}

/// Reports whether `text` is the name of an input a package or remote form declares:
/// `[a-z][a-z0-9_]*`.
pub fn is_input_name(text: &str) -> bool {
    let mut bytes = text.bytes();
    bytes.next().is_some_and(|b| b.is_ascii_lowercase())
        && bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// Checks that `version` is an exact version of a package of `kind`: a semantic version for npm,
/// a PEP 440 version for `PyPI`, and a `sha256:` digest or an exact semantic version tag for OCI.
///
/// # Errors
///
/// What the version must be, as a message after "must be" says it.
pub fn check_package_version(kind: PackageKind, version: &str) -> Result<(), &'static str> {
    let exact = match kind {
        PackageKind::Npm => is_npm_version(version),
        PackageKind::Pypi => is_pep440(version),
        PackageKind::Oci => {
            version.parse::<Digest>().is_ok() || (is_semver(version) && is_oci_tag(version))
        }
    };
    if exact {
        return Ok(());
    }
    Err(match kind {
        PackageKind::Npm => "an exact SemVer version",
        PackageKind::Pypi => "an exact PEP 440 version",
        PackageKind::Oci => "an sha256: digest or an exact SemVer tag",
    })
}
