//! The `[mcp-servers.<name>]` tables (mcp.md, Forms): exactly one of the registry, package,
//! remote, and bundled forms, read into [`NativeServer`]s.

use std::collections::BTreeMap;

use pandra_mcp::{
    DEFAULT_REGISTRY_URL, InputAdjustment, NativeForm, NativeInput, NativeServer, PackageKind,
    RegistryError, RemoteKind, check_package_version, is_input_name, normalize_registry_url,
};
use pandra_package::bundle::Runtime;
use pandra_package::{EnvVarName, InputFormat, PackagePath, ServerName, Template, file_system_key};

use super::parse::{Field, TableAt, Walker, start};
use super::source::local_path;
use super::{McpServerEntry, ProblemKind};

/// The keys of an MCP Registry reference.
const REGISTRY_KEYS: &[&str] = &[
    "registry",
    "version",
    "registry-url",
    "method",
    "inputs",
    "required",
];
/// The keys of a package.
const PACKAGE_KEYS: &[&str] = &[
    "package", "name", "version", "args", "env", "inputs", "required",
];
/// The keys of a remote.
const REMOTE_KEYS: &[&str] = &["url", "transport", "headers", "inputs", "required"];
/// The keys of a bundled server.
const BUNDLED_KEYS: &[&str] = &[
    "runtime", "path", "entry", "args", "env", "inputs", "required",
];
/// The keys of an input of a package, remote, or bundled server.
const INPUT_KEYS: &[&str] = &[
    "description",
    "required",
    "secret",
    "default",
    "choices",
    "format",
];
/// The characters of a version range, which a registry version cannot contain.
const RANGE_CHARACTERS: &[char] = &['*', '^', '~', '>', '<', '=', ','];

/// Reads `[mcp-servers]`: every key a server name and every value one of the four forms.
pub(super) fn mcp_servers(walker: &mut Walker<'_>, field: &Field<'_>) -> Vec<McpServerEntry> {
    let Some(servers) = walker.table(field) else {
        return Vec::new();
    };
    let mut parsed = Vec::new();
    for entry in walker.entries(&servers.path, servers.table) {
        let name = walker.key_name::<ServerName>(&entry);
        let Some(at) = walker.table(&entry) else {
            continue;
        };
        let before = walker.problem_count();
        let form = server(walker, &at);
        if let (Some(name), Some((required, form))) = (name, form)
            && walker.problem_count() == before
        {
            parsed.push(McpServerEntry {
                server: NativeServer {
                    name,
                    required,
                    form,
                },
                location: walker.locate(at.offset),
            });
        }
    }
    parsed
}

/// Reads one server table into its `required` and form.
fn server(walker: &mut Walker<'_>, at: &TableAt<'_>) -> Option<(bool, NativeForm)> {
    if let Some(command) = walker
        .entries(&at.path, at.table)
        .into_iter()
        .find(|field| field.key.get() == "command")
    {
        walker.refused(
            &command,
            "command is allowed only in the user's configuration",
        );
        return None;
    }
    let present: Vec<&str> = ["registry", "package", "url", "runtime"]
        .into_iter()
        .filter(|key| at.table.contains_key(key))
        .collect();
    let [form] = present.as_slice() else {
        walker.invalid(
            at.offset,
            &at.path,
            "must have exactly one of registry, package, url, or runtime",
        );
        return None;
    };
    let keys = match *form {
        "registry" => REGISTRY_KEYS,
        "package" => PACKAGE_KEYS,
        "runtime" => BUNDLED_KEYS,
        _ => REMOTE_KEYS,
    };
    let rules = if *form == "runtime" {
        Rules::Bundled
    } else {
        Rules::Native
    };
    let mut required = false;
    let mut values = Values::default();
    for field in walker.fields(&at.path, at.table, keys) {
        match field.key.get() {
            "required" => required = walker.boolean(&field).unwrap_or_default(),
            "registry" | "name" | "url" => values.name = walker.string(&field).map(str::to_owned),
            "version" => values.version = Some(field),
            "registry-url" => {
                values.registry_url = walker.checked(&field, |url| {
                    normalize_registry_url(url).map_err(|error| match error {
                        RegistryError::InvalidBase { reason, .. } => reason.to_owned(),
                        other => other.to_string(),
                    })
                });
            }
            "method" => values.method = walker.string(&field).map(str::to_owned),
            "package" => values.kind = walker.checked(&field, package_kind),
            "runtime" => values.runtime = walker.checked(&field, runtime),
            "path" => values.path = walker.checked(&field, server_path),
            "entry" => values.entry = walker.checked(&field, entry),
            "args" if rules == Rules::Bundled => values.args = templates(walker, &field),
            "args" => values.args = walker.strings(&field),
            "env" => values.env = env(walker, &field, rules),
            "transport" => values.transport = walker.checked(&field, transport),
            "headers" => values.headers = headers(walker, &field),
            "inputs" => values.inputs = Some(field),
            // `fields` returns only the keys of the form.
            _ => {}
        }
    }
    let form = match *form {
        "registry" => registry(walker, values)?,
        "package" => package(walker, at, values)?,
        "runtime" => bundled_form(walker, at, values)?,
        _ => remote(walker, values)?,
    };
    Some((required, form))
}

/// The rules a server table's values follow beyond their types.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Rules {
    /// A registry, package, or remote form's.
    Native,
    /// A bundled server's: its `args` and `env` values are templates that an MCP Bundle client
    /// reads too, and its inputs take no `choices`.
    Bundled,
}

/// The values of a server table, gathered before its form is built.
#[derive(Default)]
struct Values<'doc> {
    name: Option<String>,
    version: Option<Field<'doc>>,
    registry_url: Option<String>,
    method: Option<String>,
    kind: Option<PackageKind>,
    runtime: Option<Runtime>,
    path: Option<String>,
    entry: Option<String>,
    args: Vec<String>,
    env: Vec<(EnvVarName, String)>,
    transport: Option<RemoteKind>,
    headers: Vec<(String, String)>,
    inputs: Option<Field<'doc>>,
}

fn registry(walker: &mut Walker<'_>, values: Values<'_>) -> Option<NativeForm> {
    let version = match &values.version {
        Some(field) => Some(walker.checked(field, |version| {
            if version.is_empty()
                || version.contains(RANGE_CHARACTERS)
                || version.chars().any(|c| c.is_whitespace() || c.is_control())
            {
                Err("must be an exact version".to_owned())
            } else {
                Ok(version.to_owned())
            }
        })?),
        None => None,
    };
    let mut adjustments = BTreeMap::new();
    if let Some(field) = &values.inputs
        && let Some(inputs) = walker.table(field)
    {
        for input in walker.entries(&inputs.path, inputs.table) {
            let Some(at) = walker.table(&input) else {
                continue;
            };
            let mut adjustment = InputAdjustment::default();
            for key in walker.entries(&at.path, at.table) {
                match key.key.get() {
                    "description" => {
                        adjustment.description = walker.string(&key).map(str::to_owned);
                    }
                    "default" => adjustment.default = walker.string(&key).map(str::to_owned),
                    _ => walker.refused(&key, "new inputs cannot be added to a registry server"),
                }
            }
            adjustments.insert(input.key.get().to_owned(), adjustment);
        }
    }
    Some(NativeForm::Registry {
        name: values.name?,
        version,
        registry_url: values
            .registry_url
            .unwrap_or_else(|| DEFAULT_REGISTRY_URL.to_owned()),
        method: values.method,
        adjustments,
    })
}

fn package(walker: &mut Walker<'_>, at: &TableAt<'_>, values: Values<'_>) -> Option<NativeForm> {
    let kind = values.kind?;
    if !at.table.contains_key("name") {
        walker.missing(at.offset, &format!("{}.name", at.path));
    }
    let Some(version_field) = &values.version else {
        walker.missing(at.offset, &format!("{}.version", at.path));
        return None;
    };
    let version = walker.checked(version_field, |version| {
        check_package_version(kind, version)
            .map(|()| version.to_owned())
            .map_err(|expected| format!("must be {expected}"))
    })?;
    let inputs = native_inputs(walker, values.inputs.as_ref(), Rules::Native);
    Some(NativeForm::Package {
        kind,
        name: values.name?,
        version,
        args: values.args,
        env: values.env,
        inputs,
    })
}

fn remote(walker: &mut Walker<'_>, values: Values<'_>) -> Option<NativeForm> {
    let inputs = native_inputs(walker, values.inputs.as_ref(), Rules::Native);
    Some(NativeForm::Remote {
        url: values.name?,
        transport: values.transport.unwrap_or(RemoteKind::StreamableHttp),
        headers: values.headers,
        inputs,
    })
}

fn bundled_form(
    walker: &mut Walker<'_>,
    at: &TableAt<'_>,
    values: Values<'_>,
) -> Option<NativeForm> {
    for key in ["path", "entry"] {
        if !at.table.contains_key(key) {
            walker.missing(at.offset, &format!("{}.{key}", at.path));
        }
    }
    let inputs = native_inputs(walker, values.inputs.as_ref(), Rules::Bundled);
    Some(NativeForm::Bundled {
        runtime: values.runtime?,
        path: values.path?,
        entry: values.entry?,
        args: values.args,
        env: values.env,
        inputs,
    })
}

/// Reads the `inputs` of a package, remote, or bundled server; a bundled server's input takes no
/// `choices`, which an MCP Bundle cannot hold.
fn native_inputs(
    walker: &mut Walker<'_>,
    field: Option<&Field<'_>>,
    rules: Rules,
) -> BTreeMap<String, NativeInput> {
    let mut inputs = BTreeMap::new();
    let Some(table) = field.and_then(|field| walker.table(field)) else {
        return inputs;
    };
    for input in walker.entries(&table.path, table.table) {
        let name = input.key.get();
        if !is_input_name(name) {
            walker.invalid_key(&input, "an input name must match [a-z][a-z0-9_]*");
        }
        let Some(at) = walker.table(&input) else {
            continue;
        };
        let mut declared = NativeInput::default();
        for key in walker.fields(&at.path, at.table, INPUT_KEYS) {
            match key.key.get() {
                "description" => declared.description = walker.string(&key).map(str::to_owned),
                "required" => declared.required = walker.boolean(&key).unwrap_or_default(),
                "secret" => declared.secret = walker.boolean(&key).unwrap_or_default(),
                "default" => declared.default = walker.string(&key).map(str::to_owned),
                "choices" if rules == Rules::Bundled => walker.refused(
                    &key,
                    "a bundled server's input takes no choices, which an MCP Bundle cannot hold",
                ),
                "choices" => declared.choices = walker.strings(&key),
                "format" => {
                    declared.format = walker
                        .checked(&key, |format| {
                            InputFormat::from_name(format).ok_or_else(|| {
                                "must be `string`, `number`, `boolean`, or `filepath`".to_owned()
                            })
                        })
                        .unwrap_or_default();
                }
                // `fields` returns only the keys listed in `INPUT_KEYS`.
                _ => {}
            }
        }
        inputs.insert(name.to_owned(), declared);
    }
    inputs
}

/// Reads `env.<VAR>`: names that are environment variable names, values strings, and for a
/// bundled server templates that [`Template::parse_bundled`] accepts.
fn env(walker: &mut Walker<'_>, field: &Field<'_>, rules: Rules) -> Vec<(EnvVarName, String)> {
    let Some(table) = walker.table(field) else {
        return Vec::new();
    };
    let mut env = Vec::new();
    for variable in walker.entries(&table.path, table.table) {
        let name = walker.key_name::<EnvVarName>(&variable);
        let value = if rules == Rules::Bundled {
            walker.checked(&variable, |value| bundled_template(value).map(|()| value))
        } else {
            walker.string(&variable)
        };
        if let (Some(name), Some(value)) = (name, value) {
            env.push((name, value.to_owned()));
        }
    }
    env
}

/// Reads a bundled server's `args`: strings that [`Template::parse_bundled`] accepts.
fn templates(walker: &mut Walker<'_>, field: &Field<'_>) -> Vec<String> {
    let Some(array) = field.item.as_array() else {
        walker.invalid_value(field, "must be an array of strings");
        return Vec::new();
    };
    let mut strings = Vec::new();
    for (i, value) in array.iter().enumerate() {
        let checked = value
            .as_str()
            .ok_or_else(|| "must be a string".to_owned())
            .and_then(|text| bundled_template(text).map(|()| text));
        match checked {
            Ok(text) => strings.push(text.to_owned()),
            Err(reason) => walker.invalid_entry(start(value.span()), &field.path, i, reason),
        }
    }
    strings
}

/// Accepts a bundled server's argument or environment value.
fn bundled_template(text: &str) -> Result<(), String> {
    Template::parse_bundled(text)
        .map(|_| ())
        .map_err(|error| error.to_string())
}

fn runtime(name: &str) -> Result<Runtime, String> {
    Runtime::from_name(name).ok_or_else(|| "must be `node`, `uv`, or `binary`".to_owned())
}

/// Accepts a bundled server's `path`: a local path whose lexical normalization, each `..`
/// removing the segment before it, names a directory strictly inside the project directory, and
/// that passes through no directory a file system may store as `.git`, compared as
/// [`file_system_key`] gives it, which `pandra add --mcp` would otherwise replace with a
/// bundle's files.
fn server_path(path: &str) -> Result<String, String> {
    let path = local_path(path)?;
    let mut depth = 0_usize;
    for segment in path.split('/') {
        match segment {
            _ if file_system_key(segment) == ".git" => {
                return Err("must not name or pass through a directory named `.git`".to_owned());
            }
            "" | "." => {}
            ".." => {
                depth = depth
                    .checked_sub(1)
                    .ok_or_else(|| INSIDE_THE_PROJECT.to_owned())?;
            }
            _ => depth += 1,
        }
    }
    if depth == 0 {
        return Err(INSIDE_THE_PROJECT.to_owned());
    }
    Ok(path)
}

/// Why a bundled server's `path` is refused when it is not strictly inside the project.
const INSIDE_THE_PROJECT: &str =
    "must name a directory inside the project directory, other than the project directory itself";

/// Accepts a bundled server's `entry`: a package path, relative to the server's directory.
fn entry(entry: &str) -> Result<String, String> {
    PackagePath::try_new(entry)
        .map(|_| entry.to_owned())
        .map_err(|error| format!("must be a package path below `path`: it {}", error.problem))
}

/// Reads `headers.<Name>`, whose values are strings; `support` checks the names.
fn headers(walker: &mut Walker<'_>, field: &Field<'_>) -> Vec<(String, String)> {
    let Some(table) = walker.table(field) else {
        return Vec::new();
    };
    walker
        .entries(&table.path, table.table)
        .into_iter()
        .filter_map(|header| {
            let value = walker.string(&header)?;
            Some((header.key.get().to_owned(), value.to_owned()))
        })
        .collect()
}

fn package_kind(kind: &str) -> Result<PackageKind, String> {
    PackageKind::from_name(kind).ok_or_else(|| "must be `npm`, `pypi`, or `oci`".to_owned())
}

fn transport(kind: &str) -> Result<RemoteKind, String> {
    RemoteKind::from_name(kind).ok_or_else(|| "must be `streamable-http` or `sse`".to_owned())
}

impl Walker<'_> {
    /// Records that `field` is a key the table does not take here, for `reason`.
    pub(super) fn refused(&mut self, field: &Field<'_>, reason: &'static str) {
        self.push(
            field.key_offset(),
            &field.path,
            ProblemKind::Refused(reason),
        );
    }
}
