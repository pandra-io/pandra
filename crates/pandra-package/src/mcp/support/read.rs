//! Reading a method body once: its typed view, the reasons it cannot be run, and the parts its
//! producer would not have written.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::mem;

use serde_json::{Map, Value};

use super::{
    Argument, Execution, ImageRef, InputFields, KeyValue, PackageExecution, RegistryType,
    RemoteExecution, RemoteTransport, Support, Unsupported, UnsupportedParts,
};
use crate::mcp::input::{InputFormat, Sites, Table};
use crate::mcp::method::{BodyProblem, Method, MethodBody};
use crate::mcp::version::{is_npm_version, is_pep440};
use crate::names::EnvVarName;

/// The keys of a `server.json` `Input`.
const INPUT_KEYS: &[&str] = &[
    "choices",
    "default",
    "description",
    "format",
    "isRequired",
    "isSecret",
    "placeholder",
    "value",
];
/// The keys a `PositionalArgument` adds to `Input`.
const POSITIONAL_KEYS: &[&str] = &["isRepeated", "type", "valueHint", "variables"];
/// The keys a `NamedArgument` adds to `Input`.
const NAMED_KEYS: &[&str] = &["isRepeated", "name", "type", "variables"];
/// The keys a `KeyValueInput` adds to `Input`.
const KEY_VALUE_KEYS: &[&str] = &["name", "variables"];
/// The keys of a `Package`.
const PACKAGE_KEYS: &[&str] = &[
    "environmentVariables",
    "fileSha256",
    "identifier",
    "packageArguments",
    "registryBaseUrl",
    "registryType",
    "runtimeArguments",
    "runtimeHint",
    "transport",
    "version",
];
/// The keys of a `StdioTransport`.
const STDIO_KEYS: &[&str] = &["type"];
/// The keys of a `StreamableHttpTransport` or `SseTransport`, also read for a transport `type`
/// that the schema does not know, whose method is unsupported anyway.
const HTTP_TRANSPORT_KEYS: &[&str] = &["headers", "type", "url"];
/// The keys of a `RemoteTransport`, in any of its forms.
const REMOTE_KEYS: &[&str] = &["headers", "type", "url", "variables"];
/// The headers an HTTP client sets itself, which route or frame the request, and those the MCP
/// client sets for its transport, which carry the session and the protocol version, in lowercase.
const CLIENT_HEADERS: &[&str] = &[
    "host",
    "connection",
    "content-length",
    "keep-alive",
    "proxy-connection",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
    "mcp-session-id",
    "mcp-protocol-version",
    "last-event-id",
];

/// What reading a method body found.
#[derive(Debug)]
pub(in crate::mcp) struct Reading {
    /// The typed view and the reasons the method cannot be run.
    pub(in crate::mcp) support: Support,
    /// The parts of the body its producer would not have written, in the order read: fields
    /// written with their default and empty collections.
    pub(in crate::mcp) problems: Vec<BodyProblem>,
}

/// Reads `method`'s body once, for both [`support`](super::support) and
/// [`McpServer::validate`](crate::mcp::McpServer::validate).
pub(in crate::mcp) fn read(method: &Method) -> Reading {
    // A bundle's manifest was checked when it was read, so its method always runs.
    if let MethodBody::Bundle(execution) = &method.body {
        return Reading {
            support: Support {
                execution: Some(Execution::Bundle(execution.as_ref().clone())),
                unsupported: Vec::new(),
                inputs: execution.manifest().inputs().clone(),
            },
            problems: Vec::new(),
        };
    }
    let mut reader = Reader {
        unsupported: Vec::new(),
        noted: HashSet::new(),
        problems: Vec::new(),
        unsupported_parts: UnsupportedParts::default(),
    };
    let (execution, table) = match reader.body(&method.body) {
        Ok(read) => read,
        Err(Malformed(field)) => {
            return Reading {
                support: Support {
                    execution: None,
                    unsupported: vec![Unsupported::Malformed(field)],
                    inputs: BTreeMap::new(),
                },
                problems: Vec::new(),
            };
        }
    };
    for problem in table.problems {
        reader.note(Unsupported::Input(problem));
    }
    if let Execution::Remote(remote) = &execution {
        for place in workspace_places(remote) {
            reader.note(Unsupported::WorkspaceInRemote { place });
        }
    }
    let unsupported = reader.unsupported;
    Reading {
        support: Support {
            execution: unsupported.is_empty().then_some(execution),
            unsupported,
            inputs: table.decls,
        },
        problems: reader.problems,
    }
}

/// Where a remote holds `${WORKSPACE}`: its URL, a header value, or the value of a variable either
/// refers to, fixed values included.
fn workspace_places(remote: &RemoteExecution) -> Vec<String> {
    let has = |text: Option<&str>| text.is_some_and(|text| text.contains(WORKSPACE_TOKEN));
    let mut places = Vec::new();
    if remote.url.contains(WORKSPACE_TOKEN) {
        places.push("url".to_owned());
    }
    for header in &remote.headers {
        if has(header.fields.value.as_deref()) || has(header.fields.default.as_deref()) {
            places.push(format!("header {}", header.name));
        }
    }
    let variables = remote.variables.iter().chain(
        remote
            .headers
            .iter()
            .flat_map(|header| &header.fields.variables),
    );
    for (name, fields) in variables {
        if has(fields.value.as_deref()) || has(fields.default.as_deref()) {
            places.push(format!("variable {name}"));
        }
    }
    places
}

/// Pandra's own placeholder for the session's workspace.
const WORKSPACE_TOKEN: &str = "${WORKSPACE}";

/// Reports whether `name` is an HTTP token (RFC 9110, section 5.6.2): one or more letters, digits,
/// and ``!#$%&'*+-.^_`|~``.
fn is_http_token(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
}

/// Reports whether `version` ends in `.tgz`, `.tar`, or `.tar.gz` in any letter case, which npm
/// reads as the path of a local tarball rather than a version.
fn is_tarball_name(version: &str) -> bool {
    let version = version.to_ascii_lowercase();
    [".tgz", ".tar", ".tar.gz"]
        .iter()
        .any(|suffix| version.ends_with(suffix))
}

/// Returns the path of `key` inside the object at `path`, where the body itself is `""`.
fn child(path: &str, key: &str) -> String {
    if path.is_empty() {
        key.to_owned()
    } else {
        format!("{path}.{key}")
    }
}

/// The path of a field the schema defines that is missing where it is required or has a value
/// the schema does not allow, which stops the reading of a body.
#[derive(Debug)]
struct Malformed(String);

/// Returns the optional string at `key` of `map`, at `path`.
fn text<'v>(
    map: &'v Map<String, Value>,
    path: &str,
    key: &str,
) -> Result<Option<&'v str>, Malformed> {
    match map.get(key) {
        None => Ok(None),
        Some(Value::String(text)) => Ok(Some(text)),
        Some(_) => Err(Malformed(child(path, key))),
    }
}

/// Returns the string at `key` of `map`, which the schema requires.
fn required_text<'v>(
    map: &'v Map<String, Value>,
    path: &str,
    key: &str,
) -> Result<&'v str, Malformed> {
    text(map, path, key)?.ok_or_else(|| Malformed(child(path, key)))
}

/// Returns `value`, at `path`, as an object.
fn object<'v>(value: &'v Value, path: &str) -> Result<&'v Map<String, Value>, Malformed> {
    value.as_object().ok_or_else(|| Malformed(path.to_owned()))
}

/// One pass over a method body, collecting what it finds.
struct Reader {
    /// The reasons the method cannot be run, in the order found, without repeats.
    unsupported: Vec<Unsupported>,
    /// The reasons so far, so that a repeat is found without scanning `unsupported`.
    noted: HashSet<Unsupported>,
    /// The parts a producer would not have written.
    problems: Vec<BodyProblem>,
    /// The parts of a package that use inputs but that the typed view leaves out.
    unsupported_parts: UnsupportedParts,
}

impl Reader {
    /// Reads `body`, its typed view and its inputs.
    fn body(&mut self, body: &MethodBody) -> Result<(Execution, Table), Malformed> {
        // The inputs come from what the typed view reads, as in expansion, so the two cannot
        // differ.
        match body {
            MethodBody::Package(body) => {
                let package = self.package(body)?;
                let parts = mem::take(&mut self.unsupported_parts);
                let sites = Sites::whole_package(&package, &parts);
                let table = Table::collect(&sites);
                // Docker keeps environment values in the container configuration, so no
                // variable may hold a secret, however its secrecy arises.
                if package.registry_type == RegistryType::Oci {
                    for name in sites.secret_env_vars(&table.decls) {
                        self.note(Unsupported::SecretInOciEnvVar(name.to_owned()));
                    }
                }
                Ok((Execution::Package(package), table))
            }
            MethodBody::Remote(body) => {
                let remote = self.remote(body)?;
                let table = Table::collect(&Sites::remote(&remote));
                Ok((Execution::Remote(remote), table))
            }
            MethodBody::Bundle(_) => unreachable!("`read` returns a bundle's reading before this"),
        }
    }

    /// Reads a `Package` body and applies the support rules of section 4.1.
    fn package(&mut self, body: &Map<String, Value>) -> Result<PackageExecution, Malformed> {
        let registry_type = RegistryType::from_name(required_text(body, "", "registryType")?);
        let identifier = required_text(body, "", "identifier")?.to_owned();
        // An empty `version` and `latest`, which the schema forbids, are never pinned.
        let version = text(body, "", "version")?.map(str::to_owned);
        let runtime_hint = text(body, "", "runtimeHint")?;
        let registry_base_url = text(body, "", "registryBaseUrl")?;
        // Any `fileSha256` makes the method unsupported, so its pattern is not checked.
        let file_sha256 = text(body, "", "fileSha256")?;
        let transport = self.local_transport(body)?;
        let package_arguments = self.items(body, "", "packageArguments", Self::argument)?;
        let runtime_arguments = self.items(body, "", "runtimeArguments", Self::argument)?;
        let environment_variables =
            self.items(body, "", "environmentVariables", Self::key_value)?;
        self.unknown_keys(body, "", &[PACKAGE_KEYS]);

        if let RegistryType::Other(name) = &registry_type {
            self.note(Unsupported::RegistryType(name.clone()));
        }
        if !registry_type.defines_identifier(&identifier) {
            self.note(Unsupported::Identifier {
                registry_type: registry_type.clone(),
                identifier: identifier.clone(),
            });
        }
        if transport != "stdio" {
            self.note(Unsupported::PackageTransport(transport));
        }
        if let Some((default_hint, default_base_url)) = registry_type.defaults() {
            if let Some(hint) = runtime_hint.filter(|hint| *hint != default_hint) {
                self.note(Unsupported::RuntimeHint(hint.to_owned()));
            }
            if let Some(url) = registry_base_url.filter(|url| *url != default_base_url) {
                self.note(Unsupported::RegistryBaseUrl(url.to_owned()));
            }
        }
        if !runtime_arguments.is_empty() {
            self.note(Unsupported::RuntimeArguments);
        }
        if file_sha256.is_some() {
            self.note(Unsupported::FileSha256);
        }
        let version_ref = version.as_deref();
        let pinned = match &registry_type {
            RegistryType::Npm => version_ref.is_some_and(is_npm_version),
            RegistryType::Pypi => version_ref.is_some_and(is_pep440),
            RegistryType::Oci => ImageRef::parse(&identifier).is_pinned(version_ref),
            // Pinning is defined only for the types that have a runner.
            RegistryType::Other(_) => true,
        };
        if registry_type == RegistryType::Npm
            && let Some(version) = version_ref.filter(|version| is_tarball_name(version))
        {
            self.note(Unsupported::TarballVersion(version.to_owned()));
        }
        if !pinned {
            self.note(Unsupported::UnpinnedVersion {
                identifier: identifier.clone(),
                version: version.clone(),
            });
        }
        for variable in &environment_variables {
            if variable.name.parse::<EnvVarName>().is_err() {
                self.note(Unsupported::EnvVarName(variable.name.clone()));
            }
            if registry_type.configures_runner(&variable.name) {
                self.note(Unsupported::RunnerEnvVar(variable.name.clone()));
            }
        }
        self.note_duplicates(
            &environment_variables,
            str::to_owned,
            Unsupported::DuplicateEnvVar,
        );
        self.unsupported_parts.runtime_arguments = runtime_arguments;
        Ok(PackageExecution {
            registry_type,
            identifier,
            version,
            package_arguments,
            environment_variables,
        })
    }

    /// Reads a package's `transport` and returns its `type`.
    fn local_transport(&mut self, body: &Map<String, Value>) -> Result<String, Malformed> {
        let path = "transport";
        let value = body.get(path).ok_or_else(|| Malformed(path.to_owned()))?;
        let transport = object(value, path)?;
        let kind = required_text(transport, path, "type")?.to_owned();
        if kind == "stdio" {
            self.unknown_keys(transport, path, &[STDIO_KEYS]);
            return Ok(kind);
        }
        let url = text(transport, path, "url")?.map(str::to_owned);
        if url.is_none() && matches!(kind.as_str(), "streamable-http" | "sse") {
            return Err(Malformed(child(path, "url")));
        }
        let headers = self.items(transport, path, "headers", Self::key_value)?;
        self.note_headers(&headers);
        self.unknown_keys(transport, path, &[HTTP_TRANSPORT_KEYS]);
        self.unsupported_parts.url = url;
        self.unsupported_parts.headers = headers;
        Ok(kind)
    }

    /// Reads a `RemoteTransport` body.
    fn remote(&mut self, body: &Map<String, Value>) -> Result<RemoteExecution, Malformed> {
        let transport = RemoteTransport::from_name(required_text(body, "", "type")?);
        let url = required_text(body, "", "url")?.to_owned();
        let headers = self.items(body, "", "headers", Self::key_value)?;
        self.note_headers(&headers);
        let variables = self.variables(body, "")?;
        self.unknown_keys(body, "", &[REMOTE_KEYS]);
        if let RemoteTransport::Other(name) = &transport {
            self.note(Unsupported::RemoteTransport(name.clone()));
        }
        Ok(RemoteExecution {
            transport,
            url,
            headers,
            variables,
        })
    }

    /// Reads each item of the array at `key` with `read`, which gets the item and its path.
    fn items<T>(
        &mut self,
        map: &Map<String, Value>,
        path: &str,
        key: &str,
        mut read: impl FnMut(&mut Self, &Value, &str) -> Result<T, Malformed>,
    ) -> Result<Vec<T>, Malformed> {
        let key_path = child(path, key);
        self.array(map, path, key)?
            .iter()
            .enumerate()
            .map(|(index, item)| read(self, item, &format!("{key_path}[{index}]")))
            .collect()
    }

    /// Reads one `PositionalArgument` or `NamedArgument`.
    fn argument(&mut self, value: &Value, path: &str) -> Result<Argument, Malformed> {
        let map = object(value, path)?;
        let kind = required_text(map, path, "type")?;
        let fields = self.input_with_variables(map, path)?;
        if self.flag(map, path, "isRepeated")? {
            self.note(Unsupported::RepeatedArgument);
        }
        match kind {
            "positional" => {
                let value_hint = text(map, path, "valueHint")?.map(str::to_owned);
                // The schema requires `valueHint` or `value`.
                if value_hint.is_none() && fields.value.is_none() {
                    return Err(Malformed(child(path, "valueHint")));
                }
                self.unknown_keys(map, path, &[INPUT_KEYS, POSITIONAL_KEYS]);
                Ok(Argument::Positional { value_hint, fields })
            }
            "named" => {
                let name = required_text(map, path, "name")?.to_owned();
                self.unknown_keys(map, path, &[INPUT_KEYS, NAMED_KEYS]);
                Ok(Argument::Named { name, fields })
            }
            _ => Err(Malformed(child(path, "type"))),
        }
    }

    /// Reads one `KeyValueInput`: an environment variable or a header.
    fn key_value(&mut self, value: &Value, path: &str) -> Result<KeyValue, Malformed> {
        let map = object(value, path)?;
        let name = required_text(map, path, "name")?.to_owned();
        let fields = self.input_with_variables(map, path)?;
        self.unknown_keys(map, path, &[INPUT_KEYS, KEY_VALUE_KEYS]);
        Ok(KeyValue { name, fields })
    }

    /// Reads the `Input` fields of `map` and its `variables`.
    fn input_with_variables(
        &mut self,
        map: &Map<String, Value>,
        path: &str,
    ) -> Result<InputFields, Malformed> {
        let mut fields = self.input(map, path)?;
        fields.variables = self.variables(map, path)?;
        Ok(fields)
    }

    /// Reads the optional `variables` of `map`, whose values are `Input` objects without
    /// `variables` of their own.
    fn variables(
        &mut self,
        map: &Map<String, Value>,
        path: &str,
    ) -> Result<BTreeMap<String, InputFields>, Malformed> {
        let key_path = child(path, "variables");
        let Some(value) = map.get("variables") else {
            return Ok(BTreeMap::new());
        };
        let variables = object(value, &key_path)?;
        if variables.is_empty() {
            self.problems.push(BodyProblem::Empty(key_path.clone()));
        }
        variables
            .iter()
            .map(|(name, value)| {
                let path = child(&key_path, name);
                let map = object(value, &path)?;
                let fields = self.input(map, &path)?;
                self.unknown_keys(map, &path, &[INPUT_KEYS]);
                Ok((name.clone(), fields))
            })
            .collect()
    }

    /// Reads the `Input` fields of `map`, leaving `variables` empty.
    fn input(&mut self, map: &Map<String, Value>, path: &str) -> Result<InputFields, Malformed> {
        let format = text(map, path, "format")?
            .map(|name| {
                InputFormat::from_name(name).ok_or_else(|| Malformed(child(path, "format")))
            })
            .transpose()?;
        if format == Some(InputFormat::String) {
            self.problems
                .push(BodyProblem::DefaultValue(child(path, "format")));
        }
        // `placeholder` is defined but has no part in running the method.
        text(map, path, "placeholder")?;
        let choices = self
            .array(map, path, "choices")?
            .iter()
            .enumerate()
            .map(|(index, choice)| {
                choice
                    .as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| Malformed(format!("{}[{index}]", child(path, "choices"))))
            })
            .collect::<Result<_, _>>()?;
        Ok(InputFields {
            description: text(map, path, "description")?.map(str::to_owned),
            is_required: self.flag(map, path, "isRequired")?,
            is_secret: self.flag(map, path, "isSecret")?,
            default: text(map, path, "default")?.map(str::to_owned),
            choices,
            format,
            value: text(map, path, "value")?.map(str::to_owned),
            variables: BTreeMap::new(),
        })
    }

    /// Returns the boolean at `key`, `false` when absent; writing `false` is noted as a default.
    fn flag(&mut self, map: &Map<String, Value>, path: &str, key: &str) -> Result<bool, Malformed> {
        match map.get(key) {
            None => Ok(false),
            Some(Value::Bool(flag)) => {
                if !flag {
                    self.problems
                        .push(BodyProblem::DefaultValue(child(path, key)));
                }
                Ok(*flag)
            }
            Some(_) => Err(Malformed(child(path, key))),
        }
    }

    /// Returns the array at `key`, empty when absent; writing an empty array is noted.
    fn array<'v>(
        &mut self,
        map: &'v Map<String, Value>,
        path: &str,
        key: &str,
    ) -> Result<&'v [Value], Malformed> {
        match map.get(key) {
            None => Ok(&[]),
            Some(Value::Array(items)) => {
                if items.is_empty() {
                    self.problems.push(BodyProblem::Empty(child(path, key)));
                }
                Ok(items)
            }
            Some(_) => Err(Malformed(child(path, key))),
        }
    }

    /// Records the first key of `map`, in key order, that none of `known` lists as an unknown
    /// field.
    ///
    /// One is enough to make the method unsupported, and reporting each would copy `path`, which
    /// can hold a long variable name, once per key.
    fn unknown_keys(&mut self, map: &Map<String, Value>, path: &str, known: &[&[&str]]) {
        if let Some(key) = map
            .keys()
            .find(|key| !known.iter().any(|keys| keys.contains(&key.as_str())))
        {
            self.note(Unsupported::UnknownField(child(path, key)));
        }
    }

    /// Notes header names that are not HTTP tokens or name a header the client sets, and headers
    /// whose names are equal ignoring ASCII case, as HTTP compares them. A value or default with a
    /// control character is left to expansion, which refuses to build such a header from any
    /// source.
    fn note_headers(&mut self, headers: &[KeyValue]) {
        for header in headers {
            if !is_http_token(&header.name) {
                self.note(Unsupported::HeaderName(header.name.clone()));
            }
            if CLIENT_HEADERS
                .iter()
                .any(|client| header.name.eq_ignore_ascii_case(client))
            {
                self.note(Unsupported::ClientHeader(header.name.clone()));
            }
        }
        self.note_duplicates(
            headers,
            str::to_ascii_lowercase,
            Unsupported::DuplicateHeader,
        );
    }

    /// Records `reason` for each of `items` whose name, as `key` compares it, an earlier one has.
    fn note_duplicates(
        &mut self,
        items: &[KeyValue],
        key: fn(&str) -> String,
        reason: fn(String) -> Unsupported,
    ) {
        let mut seen = BTreeSet::new();
        for item in items {
            if !seen.insert(key(&item.name)) {
                self.note(reason(item.name.clone()));
            }
        }
    }

    /// Records a reason the method cannot be run, once.
    fn note(&mut self, reason: Unsupported) {
        if self.noted.insert(reason.clone()) {
            self.unsupported.push(reason);
        }
    }
}
