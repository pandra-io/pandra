//! `agent.json`: the manifest, its canonical bytes, and its validation (specification sections 3, 5,
//! and 6).

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Deserializer, Serialize, Serializer, de};

use crate::digest::Digest;
use crate::display::Untrusted;
use crate::hex::is_full_commit;
use crate::hook::{Hook, MAX_HOOKS, check_matchers};
use crate::jcs::{self, JcsError, MAX_JSON_BYTES};
use crate::mcp::{McpError, McpServer, is_oci_path_component, is_semver};
use crate::names::{AgentName, EnvVarName, Namespace, ServerName, SkillName};
use crate::path::is_device_name;
use crate::uri::{
    Authority, GIT_PREFIX, HTTPS_PREFIX, OCI_PREFIX, SSH_PREFIX, UriHost, is_dns_label, is_uri_text,
};

/// The `$schema` value of specification version 0.1.0.
pub const SCHEMA_0_1_0: &str = "https://pandra.io/schemas/agent-package/0.1.0.schema.json";

/// The specification version a manifest declares, from the built-in list (never fetched).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SchemaVersion {
    /// Specification 0.1.0.
    V0_1_0,
}

impl SchemaVersion {
    fn as_str(self) -> &'static str {
        match self {
            Self::V0_1_0 => SCHEMA_0_1_0,
        }
    }
}

impl Serialize for SchemaVersion {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for SchemaVersion {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        match value.as_str() {
            SCHEMA_0_1_0 => Ok(Self::V0_1_0),
            _ => Err(de::Error::custom(format!(
                "unsupported $schema `{value}`; supported: `{SCHEMA_0_1_0}`"
            ))),
        }
    }
}

/// `agent.json`.
///
/// Empty collections and default values are skipped when serializing, and [`Manifest::from_bytes`]
/// rejects bytes that write them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Manifest {
    /// The specification version.
    #[serde(rename = "$schema")]
    pub schema: SchemaVersion,
    /// The agent's name.
    pub name: AgentName,
    /// The agent's version, an exact Semantic Versioning 2.0.0 version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// A short description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The home page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub homepage: Option<String>,
    /// The source repository.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
    /// An SPDX license expression.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub license: Option<String>,
    /// The authors, `Name <email>` recommended.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub authors: Vec<String>,
    /// The skill names, sorted byte-wise.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<SkillName>,
    /// The skills that have a namespace, by namespace; each list is sorted byte-wise.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub namespaces: BTreeMap<Namespace, Vec<SkillName>>,
    /// The MCP servers, keyed by the name the harness sees.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub mcp_servers: BTreeMap<ServerName, McpServer>,
    /// The environment variables the agent expects.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<EnvVarName, EnvDeclaration>,
    /// The hooks, in the order of the producer's input (section 3.2).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hooks: Vec<Hook>,
    /// Build provenance.
    #[serde(default, skip_serializing_if = "provenance_is_empty")]
    pub provenance: Option<Provenance>,
    /// Tool-specific data under reverse-domain keys.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extensions: BTreeMap<String, serde_json::Value>,
}

/// An empty `provenance` object is omitted like an absent one, so one content has one manifest.
#[expect(
    clippy::ref_option,
    reason = "serde's skip_serializing_if passes a reference to the field"
)]
fn provenance_is_empty(provenance: &Option<Provenance>) -> bool {
    provenance
        .as_ref()
        .is_none_or(|p| p.source.is_none() && p.base.is_none() && p.dependencies.is_empty())
}

/// An environment variable declaration (section 5): a variable the agent expects, without a value.
///
/// A declaration carries no value, so a package never sets a variable in the agent's environment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EnvDeclaration {
    /// What the variable is for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Whether the agent needs the variable; written only when `true`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_required: bool,
    /// Whether the value is a secret; written only when `true`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_secret: bool,
}

/// Build provenance (section 6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Provenance {
    /// The project the package was built from, when it is in a Git repository.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<SourceProvenance>,
    /// The package this one was built on, when it was not part of the same project.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<BaseProvenance>,
    /// One entry for every external source of a component.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dependencies: Vec<Dependency>,
}

/// The Git repository a package was built from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceProvenance {
    /// `git+` followed by the repository URL.
    pub uri: String,
    /// The full commit.
    pub revision: String,
    /// The project's directory inside the repository, omitted at the root.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

/// The package a package was built on (section 6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BaseProvenance {
    /// `git+` followed by the repository URL, or `oci://` followed by the registry and repository.
    pub uri: String,
    /// The package digest of the base.
    pub digest: Digest,
    /// The full commit, for a base built from a Git repository.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    /// The base project's directory inside the repository, omitted at the root.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

/// An external source of one component.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Dependency {
    /// Which component the source provides.
    pub component: Component,
    /// The skill's name, for skills.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<SkillName>,
    /// The position in the definition's list, for instructions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index: Option<u32>,
    /// The plugin's name, for a plugin's directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin: Option<Namespace>,
    /// `git+` followed by the repository URL, or the URL of an HTTP source.
    pub uri: String,
    /// The full commit, for Git sources.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    /// The path inside the source that was used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// The digest of the materialized content.
    pub digest: Digest,
}

/// The kind of component a dependency provides.
///
/// The variants are declared in the byte order of their serialized names, which is the order
/// dependencies sort in, so the derived `Ord` is the sort order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Component {
    /// The whole directory of a plugin whose hooks the package has.
    Hooks,
    /// An instructions file.
    Instructions,
    /// The prompt.
    Prompt,
    /// A skill.
    Skill,
}

/// The rule a manifest field breaks.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FieldProblem {
    /// The version is not an exact Semantic Versioning 2.0.0 version.
    #[error("must be an exact SemVer 2.0.0 version, such as `1.2.0`, without a `v` prefix")]
    NotSemver,
    /// The license is not a valid SPDX expression.
    #[error("is not a valid SPDX expression: {}", Untrusted(.0))]
    License(String),
    /// A list that must be strictly sorted is not, or repeats an entry.
    #[error("must be sorted and without duplicates")]
    NotSorted,
    /// The value is not `git+` followed by an `https://` or `ssh://` URL, as an absolute RFC 3986
    /// URI with a host.
    #[error(
        "must be `git+` followed by an `https://` or `ssh://` URL, as an absolute RFC 3986 URI with a host"
    )]
    NotGitUri,
    /// The value is not an `https://` URL, as an absolute RFC 3986 URI with a host.
    #[error("must be an `https://` URL, as an absolute RFC 3986 URI with a host")]
    NotHttpsUri,
    /// The value is not a full commit (40 or 64 lowercase hexadecimal characters).
    #[error("must be a full commit of 40 or 64 lowercase hexadecimal characters")]
    NotCommit,
    /// A revision is present on a non-Git source, or missing on a Git source.
    #[error("must be present exactly for `git+` URIs")]
    RevisionMismatch,
    /// The path is absolute or has an empty, `.`, or `..` segment.
    #[error("must be a relative path without empty, `.`, or `..` segments")]
    NotRelativePath,
    /// A dependency has a `name`, `index`, or `plugin` that its component does not take, or lacks
    /// the one it needs.
    #[error(
        "needs `name` for a skill, `index` for instructions, `plugin` for hooks, and none of them otherwise"
    )]
    NameOrIndex,
    /// An extension key is not a reverse-domain name.
    #[error("must be a reverse-domain name of two or more dot-separated segments")]
    ExtensionKey,
    /// A skill name, a namespace, or the name of a server with `registry`, is a Windows device
    /// name, which cannot name the directory it becomes.
    #[error("is a Windows device name, which cannot name the directory it becomes")]
    DeviceName,
    /// The value is not `oci://` followed by a registry and a repository.
    #[error(
        "must be `oci://` followed by a registry host and a repository name, in lowercase, without a tag, digest, query, or user information"
    )]
    NotOciUri,
    /// A base named by an `oci://` URI has a `revision` or a `path`.
    #[error("must be absent for an `oci://` URI")]
    OciBaseField,
    /// A namespace lists no skill.
    #[error("must list at least one skill")]
    NamespaceEmpty,
    /// A namespace lists a name that `skills` does not have.
    #[error("must be one of the names in `skills`")]
    SkillUnlisted,
    /// A skill is listed under two namespaces.
    #[error("is already in another namespace")]
    SkillInTwoNamespaces,
    /// Two namespaces are equal when ASCII case is ignored.
    #[error("equals another namespace when ASCII case is ignored")]
    NamespaceCase,
    /// A hook breaks a rule of section 3.2; the text says which.
    #[error("{0}")]
    Hook(String),
    /// `hooks` holds more than [`MAX_HOOKS`] hooks.
    #[error("holds more than {MAX_HOOKS} hooks")]
    TooManyHooks,
}

/// Why `agent.json` bytes are not a valid manifest.
#[derive(Debug, thiserror::Error)]
pub enum ManifestError {
    /// The bytes exceed [`MAX_JSON_BYTES`].
    #[error("manifest is {len} bytes, more than the {max} allowed")]
    TooLarge {
        /// The size of the input.
        len: usize,
        /// The most bytes allowed.
        max: usize,
    },
    /// The bytes are not canonical JSON.
    #[error(transparent)]
    Json(#[from] JcsError),
    /// The JSON does not have the shape of a manifest (unknown field, wrong type, bad name).
    #[error("invalid manifest at {}: {}", Untrusted(.path), Untrusted(.message))]
    Shape {
        /// The location of the value, such as `mcpServers.git.default`.
        path: String,
        /// What the deserializer reported, which can quote the manifest. It is kept as text rather
        /// than as the error's source, so that a caller printing the source chain never shows it
        /// raw.
        message: String,
    },
    /// A field breaks a rule.
    #[error("{} {problem}", Untrusted(.field))]
    Field {
        /// The path of the field, such as `provenance.dependencies[1].revision`.
        field: String,
        /// The rule it breaks.
        problem: FieldProblem,
    },
    /// An MCP server is invalid; the reason is the source.
    #[error("mcpServers.{} is invalid", Untrusted(.server))]
    Mcp {
        /// The server's name.
        server: ServerName,
        /// The reason.
        #[source]
        source: McpError,
    },
    /// The bytes are valid but not what a producer would write, for example because they spell out
    /// a default value or an empty collection.
    #[error("manifest is not its own canonical serialization")]
    NotCanonical,
}

fn field(path: impl Into<String>, problem: FieldProblem) -> ManifestError {
    ManifestError::Field {
        field: path.into(),
        problem,
    }
}

impl Manifest {
    /// Parses and validates `agent.json` bytes.
    ///
    /// The bytes must be canonical JSON and equal [`Manifest::to_bytes`] of the parsed manifest, so
    /// a manifest that writes a default value or an empty collection is rejected.
    ///
    /// # Errors
    ///
    /// Returns the first problem found: size, canonical JSON, shape, a broken rule, and finally
    /// [`ManifestError::NotCanonical`].
    pub fn from_bytes(bytes: &[u8]) -> Result<Manifest, ManifestError> {
        if bytes.len() > MAX_JSON_BYTES {
            return Err(ManifestError::TooLarge {
                len: bytes.len(),
                max: MAX_JSON_BYTES,
            });
        }
        let value = jcs::parse_canonical(bytes)?;
        let manifest: Manifest =
            serde_path_to_error::deserialize(value).map_err(|e| ManifestError::Shape {
                path: e.path().to_string(),
                message: e.inner().to_string(),
            })?;
        manifest.validate()?;
        if manifest.to_bytes() != bytes {
            return Err(ManifestError::NotCanonical);
        }
        Ok(manifest)
    }

    /// Returns the canonical bytes of `agent.json`.
    ///
    /// # Panics
    ///
    /// Never in practice: every key is a string, which always serializes.
    pub fn to_bytes(&self) -> Vec<u8> {
        jcs::to_canonical_vec(self).expect("a manifest has string keys, which always serialize")
    }

    /// Returns the namespace of `skill`, or `None` when it has none.
    ///
    /// Each call scans `namespaces`, so a loop over the skills of a package builds the map once
    /// instead, as the check of a package's paths does.
    pub fn namespace_of(&self, skill: &SkillName) -> Option<&Namespace> {
        // A scan, not a binary search, so that it is right for a manifest built in code before
        // `validate` ran.
        self.namespaces
            .iter()
            .find(|(_, skills)| skills.contains(skill))
            .map(|(namespace, _)| namespace)
    }

    /// Each skill that has a namespace, by name, with its namespace: built once, so that a check
    /// over every path of a package looks each one up instead of scanning `namespaces`.
    pub fn skill_namespaces(&self) -> BTreeMap<&str, &Namespace> {
        self.namespaces
            .iter()
            .flat_map(|(namespace, skills)| {
                skills.iter().map(move |skill| (skill.as_str(), namespace))
            })
            .collect()
    }

    /// Checks `namespaces`: every namespace can name a directory, and every list names listed
    /// skills, each once in the whole map.
    fn check_namespaces(&self) -> Result<(), ManifestError> {
        let mut folded = BTreeSet::new();
        let mut placed = BTreeSet::new();
        for (namespace, skills) in &self.namespaces {
            let at = format!("namespaces.{namespace}");
            // A namespace may contain dots, and Windows reads the part before the first one.
            let stem = namespace
                .as_str()
                .split_once('.')
                .map_or(namespace.as_str(), |(stem, _)| stem);
            if is_device_name(stem) {
                return Err(field(at, FieldProblem::DeviceName));
            }
            if !folded.insert(namespace.as_str().to_ascii_lowercase()) {
                return Err(field(at, FieldProblem::NamespaceCase));
            }
            if skills.is_empty() {
                return Err(field(at, FieldProblem::NamespaceEmpty));
            }
            if let Some(i) = skills.windows(2).position(|w| w[0] >= w[1]) {
                return Err(field(format!("{at}[{}]", i + 1), FieldProblem::NotSorted));
            }
            for (i, skill) in skills.iter().enumerate() {
                // `skills` is sorted: `validate` checked it before calling this.
                if self.skills.binary_search(skill).is_err() {
                    return Err(field(format!("{at}[{i}]"), FieldProblem::SkillUnlisted));
                }
                if !placed.insert(skill) {
                    return Err(field(
                        format!("{at}[{i}]"),
                        FieldProblem::SkillInTwoNamespaces,
                    ));
                }
            }
        }
        Ok(())
    }

    /// Checks `hooks`: their count, each hook's rules in order, then every matcher, each distinct
    /// text parsed once.
    fn check_hooks(&self) -> Result<(), ManifestError> {
        if self.hooks.len() > MAX_HOOKS {
            return Err(field("hooks", FieldProblem::TooManyHooks));
        }
        let at = |i: usize| format!("hooks[{i}]");
        for (i, hook) in self.hooks.iter().enumerate() {
            hook.check()
                .map_err(|rule| field(at(i), FieldProblem::Hook(rule)))?;
        }
        // A hook without a matcher counts as `""`, which needs no check, so the index is the hook's.
        let matchers = self.hooks.iter().map(|hook| {
            hook.matcher
                .as_ref()
                .map_or("", crate::hook::Matcher::as_str)
        });
        check_matchers(matchers)
            .map_err(|(i, error)| field(at(i), FieldProblem::Hook(error.to_string())))
    }

    /// Checks the rules that the shape alone does not, including every MCP server.
    ///
    /// # Errors
    ///
    /// Returns the first rule broken, naming the field.
    pub fn validate(&self) -> Result<(), ManifestError> {
        if let Some(version) = &self.version {
            check_version(version).map_err(|problem| field("version", problem))?;
        }
        if let Some(license) = &self.license {
            check_license(license).map_err(|problem| field("license", problem))?;
        }
        if let Some(i) = self.skills.windows(2).position(|w| w[0] >= w[1]) {
            return Err(field(format!("skills[{}]", i + 1), FieldProblem::NotSorted));
        }
        // A skill is stored under `skills/<name>/`, and a server with `registry` or `bundle`
        // under `mcp/<name>/`, so these names are path segments.
        if let Some(i) = self
            .skills
            .iter()
            .position(|skill| is_device_name(skill.as_str()))
        {
            return Err(field(format!("skills[{i}]"), FieldProblem::DeviceName));
        }
        self.check_namespaces()?;
        for (server, mcp) in &self.mcp_servers {
            if (mcp.registry.is_some() || mcp.bundle.is_some()) && is_device_name(server.as_str()) {
                return Err(field(
                    format!("mcpServers.{server}"),
                    FieldProblem::DeviceName,
                ));
            }
            mcp.validate().map_err(|source| ManifestError::Mcp {
                server: server.clone(),
                source,
            })?;
        }
        self.check_hooks()?;
        if let Some(provenance) = &self.provenance {
            provenance.validate()?;
        }
        for key in self.extensions.keys() {
            if !is_reverse_domain(key) {
                return Err(field(
                    format!("extensions.{key}"),
                    FieldProblem::ExtensionKey,
                ));
            }
        }
        Ok(())
    }
}

/// Checks that `version` is an exact Semantic Versioning 2.0.0 version, the rule for the
/// manifest's `version`.
///
/// # Errors
///
/// Returns [`FieldProblem::NotSemver`].
pub fn check_version(version: &str) -> Result<(), FieldProblem> {
    if is_semver(version) {
        Ok(())
    } else {
        Err(FieldProblem::NotSemver)
    }
}

/// Checks that `expression` is an SPDX license expression as the manifest's `license` allows it.
///
/// The syntax is strict and the identifiers are those of the 3.29.0 list, but deprecated
/// identifiers stay valid, including the `GPL-2.0+` spellings the list deprecates. Section 1
/// allows list identifiers and `LicenseRef-` only, not the document and addition references SPDX
/// also defines.
///
/// # Errors
///
/// Returns [`FieldProblem::License`] with the reason.
pub fn check_license(expression: &str) -> Result<(), FieldProblem> {
    let mode = spdx::ParseMode {
        allow_deprecated: true,
        allow_postfix_plus_on_gpl: true,
        ..spdx::ParseMode::STRICT
    };
    let parsed = spdx::Expression::parse_mode(expression, mode)
        .map_err(|e| FieldProblem::License(format!("{} at byte {}", e.reason, e.span.start)))?;
    for requirement in parsed.requirements() {
        let req = &requirement.req;
        let document_ref = matches!(
            &req.license,
            spdx::LicenseItem::Other(r) if r.doc_ref.is_some()
        );
        if document_ref || matches!(req.addition, Some(spdx::AdditionItem::Other(_))) {
            return Err(FieldProblem::License(
                "`DocumentRef-` and `AdditionRef-` are not allowed".into(),
            ));
        }
    }
    Ok(())
}

/// The kind of source a provenance URI names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UriKind {
    /// A Git source: `git+` followed by an `https://` or `ssh://` URL.
    Git,
    /// An HTTP source: an `https://` URL.
    Https,
    /// A package in a registry, which only a base is: `oci://`, a registry host with an optional
    /// port, and a repository.
    Oci,
}

/// Checks the provenance URI rule of section 6 for a source of the given `kind`: an absolute RFC
/// 3986 URI with a host, no fragment, and no credentials.
///
/// # Errors
///
/// Returns [`FieldProblem::NotGitUri`], [`FieldProblem::NotHttpsUri`], or
/// [`FieldProblem::NotOciUri`] by `kind`.
pub fn check_provenance_uri(uri: &str, kind: UriKind) -> Result<(), FieldProblem> {
    let (ok, problem) = match kind {
        UriKind::Git => (
            uri.strip_prefix(GIT_PREFIX)
                .is_some_and(|url| is_url_with_host(url, GIT_URL_SCHEMES)),
            FieldProblem::NotGitUri,
        ),
        UriKind::Https => (
            is_url_with_host(uri, HTTPS_URL_SCHEMES),
            FieldProblem::NotHttpsUri,
        ),
        UriKind::Oci => (is_oci_uri(uri), FieldProblem::NotOciUri),
    };
    if ok { Ok(()) } else { Err(problem) }
}

/// Whether `key` has two or more dot-separated segments of `[A-Za-z0-9-]`.
fn is_reverse_domain(key: &str) -> bool {
    key.contains('.')
        && key.split('.').all(|segment| {
            !segment.is_empty()
                && segment
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

/// The beginnings of the URL in a Git source's URI, after `git+`.
const GIT_URL_SCHEMES: &[&str] = &[HTTPS_PREFIX, SSH_PREFIX];
/// The beginning of an HTTP source's URI.
const HTTPS_URL_SCHEMES: &[&str] = &[HTTPS_PREFIX];

/// Reports whether `url` begins with one of `schemes` and has a host that is a DNS name or an IPv6
/// address between `[` and `]`, an optional port of digits, then only URI characters other than
/// `[` and `]`, and no fragment. It carries no credentials: only an `ssh://` URL may have user
/// information, and then only a user name, without a password.
///
/// This is the rule for provenance URIs (section 6), without the `git+` of a Git source; it also
/// serves for other URLs that must name a host and carry nothing else, such as `https://` and
/// `http://` links.
pub fn is_url_with_host(url: &str, schemes: &[&str]) -> bool {
    let Some((authority, tail)) = schemes
        .iter()
        .find_map(|scheme| url.strip_prefix(scheme))
        .and_then(Authority::split)
    else {
        return false;
    };
    let credentials_ok = match authority.userinfo {
        None => true,
        // An `@` with nothing before it names no user.
        Some(user) => url.starts_with(SSH_PREFIX) && !user.is_empty() && !user.contains(':'),
    };
    let host_ok = is_dns_name_or_ipv6(authority.host);
    is_uri_text(url, b"[]") && credentials_ok && host_ok && !tail.contains(['#', '[', ']'])
}

/// Reports whether `host` is an IPv6 address or a DNS name of valid labels.
fn is_dns_name_or_ipv6(host: UriHost<'_>) -> bool {
    match host {
        UriHost::Ipv6(_) => true,
        UriHost::Name(name) => name.split('.').all(is_dns_label),
    }
}

/// Reports whether `uri` is `oci://` followed by a registry host with an optional port and a
/// repository name as the OCI distribution specification defines it, in lowercase, with no user
/// information, tag, digest, query, or fragment (section 6).
fn is_oci_uri(uri: &str) -> bool {
    let Some((authority, tail)) = uri.strip_prefix(OCI_PREFIX).and_then(Authority::split) else {
        return false;
    };
    let host_ok = is_dns_name_or_ipv6(authority.host);
    // Unlike the other provenance URIs, a `:` must be followed by a port.
    let port_ok = authority.port.is_none_or(|digits| !digits.is_empty());
    // A tag, a digest, a query, and a fragment all fail the component grammar.
    let repository_ok = tail
        .strip_prefix('/')
        .is_some_and(|repository| repository.split('/').all(is_oci_path_component));
    !uri.bytes().any(|b| b.is_ascii_uppercase())
        && authority.userinfo.is_none()
        && host_ok
        && port_ok
        && repository_ok
}

/// Reports whether `path` is a relative path with no empty, `.`, or `..` segment, and neither starts
/// with `\` nor with a drive letter and `:`, so that it stays inside the directory it is joined to
/// on every platform. Provenance paths (section 6) follow it.
pub fn is_relative_path(path: &str) -> bool {
    let bytes = path.as_bytes();
    let absolute = path.starts_with('\\')
        || (bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':');
    !absolute
        && path
            .split('/')
            .all(|segment| !matches!(segment, "" | "." | ".."))
}

/// The sort key of a dependency: component, then name, plugin, or index, borrowed to avoid
/// copies; a dependency has only the one its component takes.
fn sort_key(
    d: &Dependency,
) -> (
    Component,
    Option<&SkillName>,
    Option<&Namespace>,
    Option<u32>,
) {
    (d.component, d.name.as_ref(), d.plugin.as_ref(), d.index)
}

/// Checks where a package was built from or on in a Git repository (`source`, or a `git+` base):
/// a Git URI, a full commit, and a relative path, each reported as a field below `prefix`.
fn check_git_location(
    prefix: &str,
    uri: &str,
    revision: Option<&str>,
    path: Option<&str>,
) -> Result<(), ManifestError> {
    let at = |name: &str| format!("{prefix}.{name}");
    check_provenance_uri(uri, UriKind::Git).map_err(|problem| field(at("uri"), problem))?;
    match revision {
        Some(revision) if is_full_commit(revision) => {}
        Some(_) => return Err(field(at("revision"), FieldProblem::NotCommit)),
        None => return Err(field(at("revision"), FieldProblem::RevisionMismatch)),
    }
    if path.is_some_and(|p| !is_relative_path(p)) {
        return Err(field(at("path"), FieldProblem::NotRelativePath));
    }
    Ok(())
}

impl Provenance {
    fn validate(&self) -> Result<(), ManifestError> {
        if let Some(source) = &self.source {
            check_git_location(
                "provenance.source",
                &source.uri,
                Some(&source.revision),
                source.path.as_deref(),
            )?;
        }
        if let Some(base) = &self.base {
            if base.uri.starts_with(GIT_PREFIX) {
                check_git_location(
                    "provenance.base",
                    &base.uri,
                    base.revision.as_deref(),
                    base.path.as_deref(),
                )?;
            } else {
                let at = |name: &str| format!("provenance.base.{name}");
                check_provenance_uri(&base.uri, UriKind::Oci)
                    .map_err(|problem| field(at("uri"), problem))?;
                if base.revision.is_some() {
                    return Err(field(at("revision"), FieldProblem::OciBaseField));
                }
                if base.path.is_some() {
                    return Err(field(at("path"), FieldProblem::OciBaseField));
                }
            }
        }
        for (i, dependency) in self.dependencies.iter().enumerate() {
            let at = |name: &str| format!("provenance.dependencies[{i}].{name}");
            let takes_name = dependency.component == Component::Skill;
            let takes_index = dependency.component == Component::Instructions;
            let takes_plugin = dependency.component == Component::Hooks;
            if dependency.name.is_some() != takes_name
                || dependency.index.is_some() != takes_index
                || dependency.plugin.is_some() != takes_plugin
            {
                return Err(field(
                    format!("provenance.dependencies[{i}]"),
                    FieldProblem::NameOrIndex,
                ));
            }
            let git = dependency.uri.starts_with(GIT_PREFIX);
            let kind = if git { UriKind::Git } else { UriKind::Https };
            check_provenance_uri(&dependency.uri, kind)
                .map_err(|problem| field(at("uri"), problem))?;
            match (&dependency.revision, git) {
                (Some(revision), true) if !is_full_commit(revision) => {
                    return Err(field(at("revision"), FieldProblem::NotCommit));
                }
                (Some(_), true) | (None, false) => {}
                _ => return Err(field(at("revision"), FieldProblem::RevisionMismatch)),
            }
            if dependency
                .path
                .as_deref()
                .is_some_and(|p| !is_relative_path(p))
            {
                return Err(field(at("path"), FieldProblem::NotRelativePath));
            }
        }
        // Entries sort by component, then by name, plugin, or index; a repeat is out of order too.
        if let Some(i) = self
            .dependencies
            .windows(2)
            .position(|w| sort_key(&w[0]) >= sort_key(&w[1]))
        {
            return Err(field(
                format!("provenance.dependencies[{}]", i + 1),
                FieldProblem::NotSorted,
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_license_uses_the_mode_the_spec_names() {
        for (license, ok) in [
            ("MIT OR Apache-2.0", true),
            ("Not-A-License", false),
            ("LicenseRef-acme", true),
            ("GPL-2.0", true),
            ("GPL-2.0+", true),
            // Only the lax parser accepts `/` for OR.
            ("MIT/Apache-2.0", false),
            ("LicenseRef-acme WITH AdditionRef-x", false),
            ("DocumentRef-x:LicenseRef-y", false),
        ] {
            let result = check_license(license);
            assert_eq!(result.is_ok(), ok, "{license}");
            if let Err(problem) = result {
                assert!(matches!(problem, FieldProblem::License(_)), "{license}");
            }
        }
    }

    #[test]
    fn oci_uris_name_a_registry_and_a_repository() {
        // One row per check: a tag, a digest, an upper-case letter in the host and in the
        // repository, user information, no repository, an empty repository, a port without digits,
        // an empty component, another scheme, no host, and a host that is not a DNS name. A query
        // or a fragment fails the component grammar as a tag does.
        for bad in [
            "oci://ghcr.io/acme/reviewer:1.2.0",
            "oci://ghcr.io/acme/reviewer@sha256:9b1e9b1e9b1e9b1e9b1e9b1e9b1e9b1e9b1e9b1e9b1e9b1e9b1e9b1e9b1e9b1e",
            "oci://GHCR.io/acme/reviewer",
            "oci://ghcr.io/Acme/reviewer",
            "oci://user@ghcr.io/acme/reviewer",
            "oci://ghcr.io",
            "oci://ghcr.io/",
            "oci://ghcr.io:/acme/reviewer",
            "oci://ghcr.io/acme//reviewer",
            "https://ghcr.io/acme/reviewer",
            "oci:///acme/reviewer",
            "oci://ghcr_io/acme/reviewer",
        ] {
            assert_eq!(
                check_provenance_uri(bad, UriKind::Oci),
                Err(FieldProblem::NotOciUri),
                "{bad}"
            );
        }
        for good in [
            "oci://ghcr.io/acme/reviewer",
            "oci://localhost:5000/a/b",
            "oci://registry.example.com/team/sub/agent_x",
            "oci://ghcr.io/a--b.c__d",
            "oci://[::1]:5000/a",
        ] {
            assert_eq!(check_provenance_uri(good, UriKind::Oci), Ok(()), "{good}");
        }
    }

    #[test]
    fn provenance_uris_have_the_allowed_schemes_and_hosts() {
        // One row per check: a character RFC 3986 does not allow, a scheme other than `git+https`
        // and `git+ssh`, no host, a fragment, an authority RFC 3986 does not allow (a port that is
        // not digits, as in the scp-style `host:path`, and a second `@`), and a host that is
        // neither a DNS name nor an IPv6 address: one with `_`, which RFC 3986 allows, an
        // `IPvFuture` literal, and another IP literal.
        for bad in [
            "git+ https://github.com/acme/agents",
            "git+file:///repo",
            "git+https:///acme/agents",
            "git+https://github.com/acme/agents#main",
            "git+ssh://git@github.com:acme/agents",
            "git+https://a@b@github.com/acme",
            "git+https://acme_corp.example/agents",
            "git+https://[v1.x]/acme",
            "git+https://[zz]/acme",
            // Provenance URIs carry no credentials: no user information on `https`, and at most a
            // user name, never a password, on `ssh`.
            "git+https://user@github.com/acme/agents",
            "git+ssh://git:pw@github.com/acme/agents",
            "git+ssh://git:@github.com/acme/agents",
            "git+ssh://@github.com/acme/agents",
            "https://github.com/acme/agents",
        ] {
            assert_eq!(
                check_provenance_uri(bad, UriKind::Git),
                Err(FieldProblem::NotGitUri),
                "{bad}"
            );
        }
        for good in [
            "git+ssh://git@github.com/acme/agents",
            "git+ssh://git@[2001:db8::1]:2222/acme/agents",
            "git+https://GitHub.com/acme/agents",
        ] {
            assert_eq!(check_provenance_uri(good, UriKind::Git), Ok(()), "{good}");
        }
        // An HTTP source needs the `https` scheme and `[` only around an IP literal, and any path,
        // even none, is allowed.
        for bad in [
            "http://example.com/a",
            "https://example.com/?a=[",
            "https://user@example.com/a",
            "git+https://example.com/a",
        ] {
            assert_eq!(
                check_provenance_uri(bad, UriKind::Https),
                Err(FieldProblem::NotHttpsUri),
                "{bad}"
            );
        }
        for good in ["https://example.com", "https://h/x?q=1"] {
            assert_eq!(check_provenance_uri(good, UriKind::Https), Ok(()), "{good}");
        }
    }
}
