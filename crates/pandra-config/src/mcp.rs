//! `[mcp.<name>]`: values for the inputs of an agent's MCP server, a switch to another of its
//! methods, or a replacement of the server (configuration.md, MCP configurations).

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::str::FromStr as _;

use pandra_mcp::{CommandServer, PackageKind, RemoteKind, check_package_version};
use pandra_package::{EnvVarName, Template};
use pandra_protocol::SecretName;
use toml_edit::{Item, TableLike};

use crate::model::resolve_path;
use crate::model::segment;
use crate::read::{NAME_GRAMMAR, Rule, VARIABLE_NAME, Walk};
use crate::{Located, ValueSpec};

/// `[mcp.<name>]`: input values, a method switch, or a replacement (configuration.md MCP
/// configurations). Its name is its key in `Configuration.mcp`, and its location that entry's
/// `Located`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpConfiguration {
    /// `inputs.<input>`: the value source of each input, by the input's name.
    pub inputs: BTreeMap<String, Located<ValueSpec>>,
    /// `method`, or a replacement, at the line of its first key.
    pub change: Option<Located<ServerChange>>,
}

/// What an MCP configuration changes about the agent's server besides its input values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerChange {
    /// Another of the server's execution methods, as written: a full id or a short form.
    Method(String),
    /// Another definition that replaces the server.
    Replace(Replacement),
}

/// A replacement of an agent's server, written as `pandra.toml` writes the form but without
/// input declarations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Replacement {
    /// An npm, `PyPI`, or OCI package at an exact version.
    Package {
        /// The package type.
        kind: PackageKind,
        /// The package name; for `oci`, the repository.
        name: String,
        /// The exact version.
        version: String,
        /// The arguments after the package, as templates.
        args: Vec<String>,
        /// The environment variables, with templates as values.
        env: Vec<(EnvVarName, String)>,
    },
    /// A remote endpoint.
    Remote {
        /// The URL template.
        url: String,
        /// The transport.
        transport: RemoteKind,
        /// The headers in order, with templates as values.
        headers: Vec<(String, String)>,
    },
    /// A program the user chooses.
    Command(CommandServer),
}

/// A whole-header template: exactly one `{}` and no other braces.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeaderTemplate(String);

/// What a header template takes, as a validation message says it.
const TEMPLATE_GRAMMAR: &str = "a template with exactly one {} and no other braces";

impl HeaderTemplate {
    /// Checks `text` against the template grammar.
    ///
    /// # Errors
    ///
    /// What a template must be, when `text` is not one.
    pub fn try_new(text: &str) -> Result<Self, &'static str> {
        // A header value cannot carry a line break or another control character but a tab, and
        // the template is written into the request the proxy sends.
        if text.chars().any(|c| c.is_control() && c != '\t') {
            return Err("a header value without control characters");
        }
        let braces = text.matches(['{', '}']).count();
        if braces == 2 && text.contains("{}") {
            Ok(Self(text.to_owned()))
        } else {
            Err(TEMPLATE_GRAMMAR)
        }
    }

    /// The template as written.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The header value: the template with `{}` replaced by `value`.
    pub fn apply(&self, value: &str) -> String {
        self.0.replacen("{}", value, 1)
    }
}

/// The keys that name a replacement's form, in the order the forms are checked.
const FORM_KEYS: [&str; 3] = ["package", "url", "command"];

/// The keys each form takes besides `inputs`.
fn form_keys(form: &str) -> &'static [&'static str] {
    match form {
        "package" => &["package", "name", "version", "args", "env"],
        "url" => &["url", "transport", "headers"],
        _ => &["command", "args", "env"],
    }
}

/// The keys of a replacement's form, each with its dotted key, item, and line.
type Fields<'d> = BTreeMap<&'d str, (String, &'d Item, u32)>;

/// A template value of a replacement: where it is written, and whether a secret may appear in
/// it.
struct Site {
    key: String,
    line: u32,
    text: String,
    takes_secrets: bool,
    remote: bool,
}

impl Walk<'_> {
    /// Reads `[mcp.<name>]` at `line`. Problems go to the walk, and the configuration is `None`
    /// when its change cannot be read.
    pub(crate) fn mcp(
        &mut self,
        name: &str,
        table: &dyn TableLike,
        line: u32,
        dir: &Path,
        home: &Path,
    ) -> Option<McpConfiguration> {
        let prefix = format!("mcp.{}", segment(name));
        let forms: Vec<&str> = FORM_KEYS
            .into_iter()
            .filter(|key| table.contains_key(key))
            .collect();
        if forms.len() > 1 {
            self.invalid(prefix, line, "one of package, url, or command");
            return None;
        }
        let form = forms.first().copied();
        let mut inputs = BTreeMap::new();
        let mut method = None;
        let mut fields = BTreeMap::new();
        for (key, item, key_line) in self.entries(table) {
            let field_key = format!("{prefix}.{}", segment(key));
            match key {
                "inputs" => inputs = self.mcp_inputs(&field_key, key_line, item),
                "method" if form.is_none() => {
                    method = self
                        .string(&field_key, key_line, item)
                        .map(|text| self.located(ServerChange::Method(text), key_line));
                }
                _ if form.is_some_and(|form| form_keys(form).contains(&key)) => {
                    fields.insert(key, (field_key, item, key_line));
                }
                _ => self.issue(field_key, key_line, Rule::UnknownKey),
            }
        }
        let change = match form {
            None => method,
            Some(form) => {
                let first_line = fields.values().map(|(_, _, line)| *line).min()?;
                let mut sites = Vec::new();
                let replacement =
                    self.replacement(form, &prefix, line, &fields, &mut sites, dir, home);
                let written: BTreeSet<&str> = table
                    .get("inputs")
                    .and_then(Item::as_table_like)
                    .map_or_default(|written| written.iter().map(|(key, _)| key).collect());
                self.check_sites(name, &sites, &inputs, &written);
                Some(self.located(ServerChange::Replace(replacement?), first_line))
            }
        };
        Some(McpConfiguration { inputs, change })
    }

    /// Reads `inputs`: each value a literal or `{ secret = NAME }` with an optional `format`.
    fn mcp_inputs(
        &mut self,
        key: &str,
        line: u32,
        item: &Item,
    ) -> BTreeMap<String, Located<ValueSpec>> {
        let mut inputs = BTreeMap::new();
        let Some(table) = self.table(key, line, item) else {
            return inputs;
        };
        for (input, item, input_line) in self.entries(table) {
            let input_key = format!("{key}.{}", segment(input));
            let spec = if let Some(text) = item.as_str() {
                Some(ValueSpec::Literal(text.to_owned()))
            } else {
                self.secret_source(&input_key, input_line, item)
            };
            if let Some(spec) = spec {
                inputs.insert(input.to_owned(), self.located(spec, input_line));
            }
        }
        inputs
    }

    /// `{ secret = NAME }` or `{ secret = NAME, format = TEMPLATE }`.
    fn secret_source(&mut self, key: &str, line: u32, item: &Item) -> Option<ValueSpec> {
        let Some(table) = item.as_table_like() else {
            self.shape(key, line, "a string or a table { secret = NAME }");
            return None;
        };
        let mut name = None;
        let mut format = None;
        let mut problems = false;
        for (field, item, field_line) in self.entries(table) {
            let field_key = format!("{key}.{}", segment(field));
            match field {
                "secret" => match self
                    .string(&field_key, field_line, item)
                    .map(|text| SecretName::try_new(&text))
                {
                    Some(Ok(parsed)) => name = Some(parsed),
                    Some(Err(_)) => {
                        self.issue(field_key, field_line, NAME_GRAMMAR);
                        problems = true;
                    }
                    None => problems = true,
                },
                "format" => match self
                    .string(&field_key, field_line, item)
                    .map(|text| HeaderTemplate::try_new(&text))
                {
                    Some(Ok(template)) => format = Some((template, field_key, field_line)),
                    Some(Err(expected)) => {
                        self.invalid(field_key, field_line, expected);
                        problems = true;
                    }
                    None => problems = true,
                },
                _ => {
                    self.issue(field_key, field_line, Rule::UnknownKey);
                    problems = true;
                }
            }
        }
        let Some(name) = name else {
            if let Some((_, format_key, format_line)) = format {
                self.invalid(
                    format_key,
                    format_line,
                    "a format only on a { secret = } source",
                );
            } else if !problems {
                self.issue(format!("{key}.secret"), line, Rule::MissingKey);
            }
            return None;
        };
        if problems {
            return None;
        }
        Some(ValueSpec::Secret {
            name,
            format: format.map(|(template, _, _)| template),
        })
    }

    /// Reads the replacement of form `form` from its `fields`, adding the templates it holds to
    /// `sites`.
    #[expect(
        clippy::too_many_arguments,
        reason = "one call site, and each argument is a different part of the walk"
    )]
    fn replacement(
        &mut self,
        form: &str,
        prefix: &str,
        line: u32,
        fields: &Fields<'_>,
        sites: &mut Vec<Site>,
        dir: &Path,
        home: &Path,
    ) -> Option<Replacement> {
        let args = fields
            .get("args")
            .and_then(|(key, item, line)| {
                let args = self.strings(key, *line, item)?;
                sites.extend(args.iter().map(|text| Site {
                    key: key.clone(),
                    line: *line,
                    text: text.clone(),
                    takes_secrets: false,
                    remote: false,
                }));
                Some(args)
            })
            .unwrap_or_default();
        let env = fields
            .get("env")
            .map_or_default(|(key, item, line)| self.replacement_env(key, *line, item, sites));
        match form {
            "package" => self.package_replacement(prefix, line, fields, args, env),
            "url" => {
                let (url_key, url_item, url_line) = &fields["url"];
                let url = self.string(url_key, *url_line, url_item)?;
                sites.push(Site {
                    key: url_key.clone(),
                    line: *url_line,
                    text: url.clone(),
                    takes_secrets: false,
                    remote: true,
                });
                let transport = match fields.get("transport") {
                    Some((key, item, line)) => self.transport(key, *line, item)?,
                    None => RemoteKind::StreamableHttp,
                };
                let headers = fields
                    .get("headers")
                    .map_or_default(|(key, item, line)| self.headers(key, *line, item, sites));
                Some(Replacement::Remote {
                    url,
                    transport,
                    headers,
                })
            }
            _ => {
                let (key, item, line) = &fields["command"];
                let program = self.program(key, *line, item, dir, home)?;
                Some(Replacement::Command(CommandServer { program, args, env }))
            }
        }
    }

    /// Reads a package replacement: its type, name, and exact version.
    fn package_replacement(
        &mut self,
        prefix: &str,
        line: u32,
        fields: &Fields<'_>,
        args: Vec<String>,
        env: Vec<(String, String)>,
    ) -> Option<Replacement> {
        let (kind_key, kind_item, kind_line) = &fields["package"];
        let kind = self.package_kind(kind_key, *kind_line, kind_item);
        let name = if let Some((key, item, line)) = fields.get("name") {
            self.string(key, *line, item)
        } else {
            self.issue(format!("{prefix}.name"), line, Rule::MissingKey);
            None
        };
        let version = if let Some((key, item, line)) = fields.get("version") {
            self.string(key, *line, item)
        } else {
            self.invalid(
                format!("{prefix}.version"),
                line,
                "an exact version (`pandra config mcp set` resolves one)",
            );
            None
        };
        let (kind, name, version) = (kind?, name?, version?);
        if let Err(expected) = check_package_version(kind, &version) {
            let (key, _, line) = &fields["version"];
            self.invalid(key.as_str(), *line, expected);
            return None;
        }
        // The names were checked as they were read.
        let env = env
            .into_iter()
            .filter_map(|(name, value)| Some((EnvVarName::from_str(&name).ok()?, value)))
            .collect();
        Some(Replacement::Package {
            kind,
            name,
            version,
            args,
            env,
        })
    }

    /// Reads `command`: a bare name stays for the lookup on `PATH` when the run starts, and a path
    /// written in the file resolves against the file's directory, as every path in it does.
    fn program(
        &mut self,
        key: &str,
        line: u32,
        item: &Item,
        dir: &Path,
        home: &Path,
    ) -> Option<String> {
        let program = self.string(key, line, item)?;
        if program.trim().is_empty() {
            self.invalid(key, line, "a program name or path");
            return None;
        }
        if !program.contains('/') {
            return Some(program);
        }
        Some(
            resolve_path(dir, Path::new(&program), home)
                .to_string_lossy()
                .into_owned(),
        )
    }

    /// Reads `env.<VAR>` of a replacement.
    fn replacement_env(
        &mut self,
        key: &str,
        line: u32,
        item: &Item,
        sites: &mut Vec<Site>,
    ) -> Vec<(String, String)> {
        let Some(table) = self.table(key, line, item) else {
            return Vec::new();
        };
        let mut env = Vec::new();
        for (name, item, variable_line) in self.entries(table) {
            let variable_key = format!("{key}.{}", segment(name));
            if EnvVarName::from_str(name).is_err() {
                self.issue(variable_key, variable_line, VARIABLE_NAME);
                continue;
            }
            if let Some(value) = self.string(&variable_key, variable_line, item) {
                sites.push(Site {
                    key: variable_key,
                    line: variable_line,
                    text: value.clone(),
                    takes_secrets: true,
                    remote: false,
                });
                env.push((name.to_owned(), value));
            }
        }
        env
    }

    /// Reads `headers.<Name>` of a remote replacement.
    fn headers(
        &mut self,
        key: &str,
        line: u32,
        item: &Item,
        sites: &mut Vec<Site>,
    ) -> Vec<(String, String)> {
        let Some(table) = self.table(key, line, item) else {
            return Vec::new();
        };
        let mut headers = Vec::new();
        for (name, item, header_line) in self.entries(table) {
            let header_key = format!("{key}.{}", segment(name));
            if let Some(value) = self.string(&header_key, header_line, item) {
                sites.push(Site {
                    key: header_key,
                    line: header_line,
                    text: value.clone(),
                    takes_secrets: true,
                    remote: true,
                });
                headers.push((name.to_owned(), value));
            }
        }
        headers
    }

    fn package_kind(&mut self, key: &str, line: u32, item: &Item) -> Option<PackageKind> {
        let choices = PackageKind::ALL.map(|kind| (kind.as_str(), kind));
        self.choice(key, line, item, &choices, "npm, pypi, or oci")
    }

    fn transport(&mut self, key: &str, line: u32, item: &Item) -> Option<RemoteKind> {
        let choices = RemoteKind::ALL.map(|kind| (kind.as_str(), kind));
        self.choice(key, line, item, &choices, "streamable-http or sse")
    }

    /// Checks the templates of a replacement: well formed, no `${WORKSPACE}` in a remote's URL or
    /// headers, every placeholder an input of the configuration, and secret inputs only in `env`
    /// and headers. One issue per site.
    fn check_sites(
        &mut self,
        server: &str,
        sites: &[Site],
        inputs: &BTreeMap<String, Located<ValueSpec>>,
        written: &BTreeSet<&str>,
    ) {
        for site in sites {
            let Ok(template) = Template::parse(&site.text) else {
                self.invalid(
                    site.key.clone(),
                    site.line,
                    "a template whose braces are placeholders or doubled",
                );
                continue;
            };
            let rule = if site.remote && template.uses_workspace() {
                Some(Rule::WorkspaceInRemote {
                    server: server.to_owned(),
                })
            } else {
                template
                    .placeholders()
                    .find_map(|name| match inputs.get(name) {
                        // An input written with an invalid source has its own issue already.
                        None if written.contains(name) => None,
                        None => Some(Rule::UndefinedReference {
                            kind: "input",
                            name: name.to_owned(),
                        }),
                        Some(spec)
                            if !site.takes_secrets
                                && matches!(spec.value, ValueSpec::Secret { .. }) =>
                        {
                            Some(Rule::InvalidValue {
                                expected: "a secret input only in env or headers",
                            })
                        }
                        Some(_) => None,
                    })
            };
            if let Some(rule) = rule {
                self.issue(site.key.clone(), site.line, rule);
            }
        }
    }
}
