//! The inputs of a method, the rules on their names and secrecy, and where placeholders may refer
//! (specification section 4.3).

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::{fmt, mem};

use super::support::{
    Argument, InputFields, KeyValue, PackageExecution, RemoteExecution, UnsupportedParts,
};
use super::template::{Template, TemplateError};
use crate::display::Untrusted;

/// One input of a method: what users are told about it and which values it takes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InputDecl {
    /// What the input is for, from the first occurrence that has a description.
    pub description: Option<String>,
    /// Whether the input needs a value.
    pub is_required: bool,
    /// Whether the value is a secret, as written or because an environment variable or header
    /// that contains the input is secret.
    pub is_secret: bool,
    /// The value used when the user gives none.
    pub default: Option<String>,
    /// The only values allowed, or empty for any value.
    pub choices: Vec<String>,
    /// The form a value must have.
    pub format: InputFormat,
    /// The value fixed by the author, as written, which users cannot change: a `value` with no
    /// placeholder.
    pub fixed: Option<String>,
}

impl InputDecl {
    /// Returns what one occurrence declares, with its secrecy as written.
    fn from_fields(fields: &InputFields) -> Self {
        Self {
            description: fields.description.clone(),
            is_required: fields.is_required,
            is_secret: fields.is_secret,
            default: fields.default.clone(),
            choices: fields.choices.clone(),
            format: fields.format.unwrap_or_default(),
            fixed: fields.fixed().map(str::to_owned),
        }
    }

    /// Reports whether `other` declares the same input: everything but the description agrees.
    fn agrees_with(&self, other: &Self) -> bool {
        self.is_required == other.is_required
            && self.is_secret == other.is_secret
            && self.format == other.format
            && self.choices == other.choices
            && self.fixed == other.fixed
            && self.default == other.default
    }
}

/// The `format` of an input.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum InputFormat {
    /// Any text, the default.
    #[default]
    String,
    /// A JSON number.
    Number,
    /// `true` or `false`.
    Boolean,
    /// A path on the user's file system.
    Filepath,
}

impl InputFormat {
    /// Returns the format that `format` names, or `None` for a name the schema does not allow.
    pub fn from_name(name: &str) -> Option<Self> {
        [Self::String, Self::Number, Self::Boolean, Self::Filepath]
            .into_iter()
            .find(|format| format.as_str() == name)
    }

    /// Returns the format as written in `format`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::String => "string",
            Self::Number => "number",
            Self::Boolean => "boolean",
            Self::Filepath => "filepath",
        }
    }
}

impl fmt::Display for InputFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A way a method breaks the rules on input names, secrets, or placeholders.
///
/// Where a problem names an argument, environment variable, or header that is not itself an
/// input, `name` is its name or `valueHint`, or for a positional argument without one, its path
/// such as `packageArguments[0]`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, thiserror::Error)]
pub enum InputProblem {
    /// Two occurrences of one name differ in requiredness, secrecy, format, choices, fixed value,
    /// or default.
    #[error(
        "input `{}` is declared more than once with different requiredness, secrecy, format, choices, fixed value, or default",
        Untrusted(.name)
    )]
    Conflict {
        /// The input's name.
        name: String,
    },
    /// A variable has the name of an argument, environment variable, or header that is itself an
    /// input.
    #[error(
        "variable `{}` has the name of an argument, environment variable, or header that is itself an input",
        Untrusted(.name)
    )]
    VariableNamesInput {
        /// The shared name.
        name: String,
    },
    /// A secret input is used in an argument.
    #[error("secret input `{}` is used in an argument", Untrusted(.name))]
    SecretInArgument {
        /// The input's name.
        name: String,
    },
    /// A secret input is used in a URL.
    #[error("secret input `{}` is used in a URL", Untrusted(.name))]
    SecretInUrl {
        /// The input's name.
        name: String,
    },
    /// A secret input has a `default`.
    #[error("secret input `{}` has a default", Untrusted(.name))]
    SecretWithDefault {
        /// The input's name.
        name: String,
    },
    /// A secret input has a `value` fixed by the author.
    #[error("secret input `{}` has a value fixed by the author", Untrusted(.name))]
    SecretFixed {
        /// The input's name.
        name: String,
    },
    /// A placeholder refers to no input it may refer to.
    #[error("placeholder `{{{}}}` refers to no input", Untrusted(.name))]
    UnknownPlaceholder {
        /// The text between the braces.
        name: String,
    },
    /// A `value` or URL is not a well-formed template.
    #[error("template `{}` is malformed: {error}", Untrusted(.text))]
    MalformedTemplate {
        /// The template as written.
        text: String,
        /// Why, with the offset of the brace at fault.
        error: TemplateError,
    },
}

/// What an argument, environment variable, or header is, with its name.
#[derive(Debug, Clone, Copy)]
pub(super) enum ElementKind<'a> {
    /// A positional argument, with its `valueHint`.
    Positional(Option<&'a str>),
    /// A named argument, with its flag.
    Named(&'a str),
    /// An environment variable.
    EnvVar(&'a str),
    /// A header.
    Header(&'a str),
}

impl<'a> ElementKind<'a> {
    /// Returns the name users know the element by, if it has one.
    fn name(self) -> Option<&'a str> {
        match self {
            Self::Positional(value_hint) => value_hint,
            Self::Named(name) | Self::EnvVar(name) | Self::Header(name) => Some(name),
        }
    }
}

/// An argument, environment variable, or header: one value that may use inputs.
#[derive(Debug)]
pub(super) struct Element<'a> {
    /// What it is.
    pub(super) kind: ElementKind<'a>,
    /// Its input fields.
    pub(super) fields: &'a InputFields,
    /// Its path, such as `packageArguments[0]`, which names it in problems when it has no name.
    path: String,
    /// The input the element itself is: its name, unless its `value` is a template, one that
    /// contains a placeholder or is malformed. It is decided once, since deciding parses the
    /// `value`.
    pub(super) input: Option<&'a str>,
}

impl<'a> Element<'a> {
    /// Returns the element of `kind` with `fields` at `path`.
    fn new(kind: ElementKind<'a>, fields: &'a InputFields, path: String) -> Self {
        // A `value` with a placeholder, or a malformed one, is a template over the element's
        // variables; otherwise the element is itself an input, whose value the author may have
        // fixed.
        let template = fields.value.is_some() && fields.fixed().is_none();
        Self {
            kind,
            fields,
            path,
            input: kind.name().filter(|_| !template),
        }
    }

    /// Reports whether the element is an argument, whose value goes on the command line.
    pub(super) fn is_argument(&self) -> bool {
        matches!(
            self.kind,
            ElementKind::Positional(_) | ElementKind::Named(_)
        )
    }

    /// Reports whether the element's value holds a secret: it is marked secret, is itself a secret
    /// input, or contains one.
    fn holds_secret(&self, secret: &BTreeSet<&str>) -> bool {
        self.fields.is_secret
            || self.input.is_some_and(|name| secret.contains(name))
            || self
                .fields
                .variables
                .keys()
                .any(|name| secret.contains(name.as_str()))
    }

    /// Returns the name that problems use for the element.
    fn label(&self) -> &str {
        self.kind.name().unwrap_or(&self.path)
    }
}

/// The parts of a method that use inputs.
#[derive(Debug, Default)]
pub(super) struct Sites<'a> {
    /// The arguments, environment variables, and headers, in body order.
    pub(super) elements: Vec<Element<'a>>,
    /// The URL template, if the method has one.
    pub(super) url: Option<&'a str>,
    /// A remote's `variables`, which its URL declares.
    url_variables: Option<&'a BTreeMap<String, InputFields>>,
}

impl<'a> Sites<'a> {
    /// Returns every part of a package that uses inputs. A supported method has no runtime
    /// arguments and a `stdio` transport, so expansion passes empty `unsupported` parts.
    pub(super) fn whole_package(
        execution: &'a PackageExecution,
        unsupported: &'a UnsupportedParts,
    ) -> Self {
        let mut sites = Self {
            url: unsupported.url.as_deref(),
            ..Self::default()
        };
        sites.arguments("packageArguments", execution.package_arguments());
        sites.arguments("runtimeArguments", &unsupported.runtime_arguments);
        sites.key_values(
            ElementKind::EnvVar,
            "environmentVariables",
            execution.environment_variables(),
        );
        sites.key_values(ElementKind::Header, "headers", &unsupported.headers);
        sites
    }

    /// Returns the names of the environment variables whose value holds a secret, with the
    /// effective secrecy that `decls` records (section 4.3).
    pub(super) fn secret_env_vars(&self, decls: &BTreeMap<String, InputDecl>) -> Vec<&'a str> {
        let secret: BTreeSet<&str> = decls
            .iter()
            .filter(|(_, decl)| decl.is_secret)
            .map(|(name, _)| name.as_str())
            .collect();
        self.elements
            .iter()
            .filter_map(|element| match element.kind {
                ElementKind::EnvVar(name) if element.holds_secret(&secret) => Some(name),
                _ => None,
            })
            .collect()
    }

    /// Returns the parts of a remote: its URL, its variables, and its headers.
    pub(super) fn remote(execution: &'a RemoteExecution) -> Self {
        let mut sites = Self {
            url: Some(execution.url()),
            url_variables: Some(execution.variables()),
            ..Self::default()
        };
        sites.key_values(ElementKind::Header, "headers", execution.headers());
        sites
    }

    /// Adds the arguments of the array at `key`.
    fn arguments(&mut self, key: &str, arguments: &'a [Argument]) {
        for (index, argument) in arguments.iter().enumerate() {
            let (kind, fields) = match argument {
                Argument::Positional { value_hint, fields } => {
                    (ElementKind::Positional(value_hint.as_deref()), fields)
                }
                Argument::Named { name, fields } => (ElementKind::Named(name), fields),
            };
            self.elements
                .push(Element::new(kind, fields, format!("{key}[{index}]")));
        }
    }

    /// Adds the environment variables or headers of the array at `key`.
    fn key_values(
        &mut self,
        kind: fn(&'a str) -> ElementKind<'a>,
        key: &str,
        items: &'a [KeyValue],
    ) {
        for (index, item) in items.iter().enumerate() {
            self.elements.push(Element::new(
                kind(&item.name),
                &item.fields,
                format!("{key}[{index}]"),
            ));
        }
    }
}

/// The inputs of some parts of a method and the problems found while collecting them.
#[derive(Debug)]
pub(super) struct Table {
    /// The inputs by name.
    pub(super) decls: BTreeMap<String, InputDecl>,
    /// Every problem, without repeats.
    pub(super) problems: Vec<InputProblem>,
}

impl Table {
    /// Collects the inputs of `sites` and checks the rules of section 4.3 on them.
    pub(super) fn collect(sites: &Sites<'_>) -> Self {
        let mut collector = Collector::default();
        for element in &sites.elements {
            let fields = element.fields;
            if let Some(name) = element.input {
                collector.declare(name, Origin::Direct, fields);
            }
            collector.variables(&fields.variables);
            if let Some(value) = &fields.value {
                collector.template(value, |name| fields.variables.contains_key(name));
            }
        }
        if let Some(variables) = sites.url_variables {
            collector.variables(variables);
        }
        let secret = secret_names(sites);
        collector.check_secrets(sites, &secret);
        if let Some(url) = sites.url {
            collector.url(sites, url, &secret);
        }
        let decls = collector
            .decls
            .into_iter()
            .map(|(name, (mut decl, _))| {
                decl.is_secret = secret.contains(name.as_str());
                (name, decl)
            })
            .collect();
        Self {
            decls,
            problems: collector.problems,
        }
    }
}

/// Whether a name was declared by an element that is itself the input or by a variable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Origin {
    /// An argument, environment variable, or header that is itself the input.
    Direct,
    /// An entry of `variables`.
    Variable,
}

/// Where an input sits, which decides the secret rules that apply to it.
#[derive(Debug, Clone, Copy)]
enum Holder {
    /// An argument or one of its variables.
    Argument,
    /// An environment variable or header, or one of its variables.
    EnvVarOrHeader,
    /// One of a remote's `variables`.
    Url,
}

/// The state of one pass over the inputs of a method.
#[derive(Debug, Default)]
struct Collector {
    /// The first declaration of each name and where it came from.
    decls: BTreeMap<String, (InputDecl, Origin)>,
    /// The problems so far, in the order found, without repeats.
    problems: Vec<InputProblem>,
    /// The problems so far, so that a repeat is found without scanning `problems`.
    seen: HashSet<InputProblem>,
}

impl Collector {
    /// Declares each of `variables` and checks its value, which is fixed and refers to no input.
    fn variables(&mut self, variables: &BTreeMap<String, InputFields>) {
        for (name, variable) in variables {
            self.declare(name, Origin::Variable, variable);
            if let Some(value) = &variable.value {
                self.template(value, |_| false);
            }
        }
    }

    /// Records one occurrence of the input `name`, checking it against the first.
    fn declare(&mut self, name: &str, origin: Origin, fields: &InputFields) {
        let decl = InputDecl::from_fields(fields);
        let (mixed, conflict) = match self.decls.entry(name.to_owned()) {
            Entry::Vacant(entry) => {
                entry.insert((decl, origin));
                return;
            }
            Entry::Occupied(mut entry) => {
                let (first, first_origin) = entry.get_mut();
                let found = (*first_origin != origin, !first.agrees_with(&decl));
                first.description = first.description.take().or(decl.description);
                found
            }
        };
        if mixed {
            self.push(InputProblem::VariableNamesInput {
                name: name.to_owned(),
            });
        }
        if conflict {
            self.push(InputProblem::Conflict {
                name: name.to_owned(),
            });
        }
    }

    /// Parses `text`, reporting a malformed template and the placeholders `in_scope` rejects.
    fn template(&mut self, text: &str, in_scope: impl Fn(&str) -> bool) -> Option<Template> {
        let template = match Template::parse(text) {
            Ok(template) => template,
            Err(error) => {
                self.push(InputProblem::MalformedTemplate {
                    text: text.to_owned(),
                    error,
                });
                return None;
            }
        };
        for name in template.placeholders() {
            if !in_scope(name) {
                self.push(InputProblem::UnknownPlaceholder {
                    name: name.to_owned(),
                });
            }
        }
        Some(template)
    }

    /// Applies the secret rules to every element and variable that is secret.
    fn check_secrets(&mut self, sites: &Sites<'_>, secret: &BTreeSet<&str>) {
        for element in &sites.elements {
            let fields = element.fields;
            let holder = if element.is_argument() {
                Holder::Argument
            } else {
                Holder::EnvVarOrHeader
            };
            let contains_secret = !element.is_argument()
                && fields
                    .variables
                    .keys()
                    .any(|name| secret.contains(name.as_str()));
            if fields.is_secret
                || contains_secret
                || element.input.is_some_and(|name| secret.contains(name))
            {
                self.check_secret(element.label(), holder, fields);
            }
            for (name, variable) in &fields.variables {
                if secret.contains(name.as_str()) {
                    self.check_secret(name, holder, variable);
                }
            }
        }
        for (name, variable) in sites.url_variables.into_iter().flatten() {
            if secret.contains(name.as_str()) {
                self.check_secret(name, Holder::Url, variable);
            }
        }
    }

    /// Reports how the secret input `name`, with `fields`, breaks the rules where it sits.
    fn check_secret(&mut self, name: &str, holder: Holder, fields: &InputFields) {
        let name = || name.to_owned();
        match holder {
            Holder::Argument => self.push(InputProblem::SecretInArgument { name: name() }),
            Holder::Url => self.push(InputProblem::SecretInUrl { name: name() }),
            Holder::EnvVarOrHeader => {}
        }
        if fields.default.is_some() {
            self.push(InputProblem::SecretWithDefault { name: name() });
        }
        if fields.fixed().is_some() {
            self.push(InputProblem::SecretFixed { name: name() });
        }
    }

    /// Checks the placeholders of a URL, which may refer to nothing secret: a remote's URL refers
    /// to the remote's `variables`, and a package transport's URL to the package's arguments and
    /// environment variables by name.
    fn url(&mut self, sites: &Sites<'_>, url: &str, secret: &BTreeSet<&str>) {
        let Some(template) = self.template(url, |_| true) else {
            return;
        };
        // The arguments and environment variables a package transport's URL may name, and whether
        // any of each name holds a secret, found once rather than once per placeholder.
        let mut named: BTreeMap<&str, bool> = BTreeMap::new();
        if sites.url_variables.is_none() {
            for element in &sites.elements {
                if let Some(name) = element.kind.name()
                    && !matches!(element.kind, ElementKind::Header(_))
                {
                    *named.entry(name).or_default() |= element.holds_secret(secret);
                }
            }
        }
        for name in template.placeholders() {
            // Whether `name` refers to something, and if so whether that is secret.
            let referent = match sites.url_variables {
                // `check_secrets` reports every secret variable of a remote, used or not.
                Some(variables) => variables.contains_key(name).then_some(false),
                None => named.get(name).copied(),
            };
            match referent {
                None => self.push(InputProblem::UnknownPlaceholder {
                    name: name.to_owned(),
                }),
                Some(true) => self.push(InputProblem::SecretInUrl {
                    name: name.to_owned(),
                }),
                Some(false) => {}
            }
        }
    }

    /// Records `problem`, once.
    fn push(&mut self, problem: InputProblem) {
        if self.seen.insert(problem.clone()) {
            self.problems.push(problem);
        }
    }
}

/// Returns the names of the secret inputs (section 4.3): those written as secret, and every input
/// in an environment variable or header that is marked secret or contains a secret input, until
/// no more change.
///
/// Secrecy spreads through a work queue of newly secret names, and each environment variable or
/// header spreads it to the names it holds once, when it turns secret, so the work stays
/// proportional to the size of the method however long a chain secrecy follows.
fn secret_names<'a>(sites: &Sites<'a>) -> BTreeSet<&'a str> {
    // The environment variables and headers, each with the names it holds: the input it is, and
    // its variables.
    let holders: Vec<(&Element<'a>, Vec<&'a str>)> = sites
        .elements
        .iter()
        .filter(|element| !element.is_argument())
        .map(|element| {
            let names = element.input.into_iter();
            let names = names.chain(element.fields.variables.keys().map(String::as_str));
            (element, names.collect())
        })
        .collect();
    let mut holding: BTreeMap<&'a str, Vec<usize>> = BTreeMap::new();
    for (index, (_, names)) in holders.iter().enumerate() {
        for name in names {
            holding.entry(name).or_default().push(index);
        }
    }
    let mut spread = vec![false; holders.len()];
    let mut secret = BTreeSet::new();
    let mut queue = Vec::new();
    let mut mark = |name: &'a str, queue: &mut Vec<&'a str>| {
        if secret.insert(name) {
            queue.push(name);
        }
    };
    let variables = sites
        .elements
        .iter()
        .flat_map(|element| &element.fields.variables)
        .chain(sites.url_variables.into_iter().flatten());
    for (name, _) in variables.filter(|(_, variable)| variable.is_secret) {
        mark(name, &mut queue);
    }
    for element in &sites.elements {
        if let Some(name) = element.input.filter(|_| element.fields.is_secret) {
            mark(name, &mut queue);
        }
    }
    for (index, (element, names)) in holders.iter().enumerate() {
        if element.fields.is_secret {
            spread[index] = true;
            for name in names {
                mark(name, &mut queue);
            }
        }
    }
    while let Some(name) = queue.pop() {
        for &index in holding.get(name).into_iter().flatten() {
            if !mem::replace(&mut spread[index], true) {
                for name in &holders[index].1 {
                    mark(name, &mut queue);
                }
            }
        }
    }
    secret
}

#[cfg(test)]
mod tests;
