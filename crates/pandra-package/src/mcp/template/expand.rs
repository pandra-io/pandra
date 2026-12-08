//! Expanding a supported method into the command line and environment variables of a package,
//! or the URL and headers of a remote (sections 4.1 and 4.3).

use std::borrow::Cow;
use std::cell::{Cell, OnceCell};
use std::collections::{BTreeMap, BTreeSet};

use super::{
    ExpandError, Expanded, ExpandedPackage, ExpandedRemote, InputValue, MAX_EXPANDED_BYTES, Piece,
    SERVER_ROOT, Template, Token, WORKSPACE, begins_path_or_query, check_url, double_braces,
    has_scheme_and_authority, is_header_text, is_unreserved, matches_format, push_percent_encoded,
    too_large,
};
use crate::mcp::bundle::{BundleExecution, BundleManifest};
use crate::mcp::input::{Element, ElementKind, InputDecl, Sites, Table};
use crate::mcp::support::{
    DOCKER, ImageRef, NPX, PackageExecution, RegistryType, RemoteExecution, UVX, UnsupportedParts,
};

/// Expands a package method into the command line and environment variables to run it with
/// (sections 4.1 and 4.3).
///
/// `values` holds the inputs the user set, by name, and `workspace` replaces `${WORKSPACE}`. A fixed
/// value wins over a value given, and a value given over a default; substituted values are never
/// expanded again. `choices` and `format` constrain a value given or a default, not a fixed value,
/// and a `number` is a JSON number (RFC 8259). An argument or environment variable that refers to
/// an optional input with no value is omitted, and a named argument is passed as one `name=value`
/// argument. The typed view comes from [`Support::execution`](crate::Support::execution), so only
/// a supported method is expanded. An [`InputValue::Opaque`] value is checked against neither
/// `choices` nor `format`: the caller checks it against
/// [`Support::inputs`](crate::Support::inputs) before it supplies the value.
///
/// The runner's command line is `npx -y <identifier>@<version>`, `uvx <identifier>==<version>`,
/// or `docker run -i --rm`, one `-e <NAME>` for each environment variable kept, and `<image>`,
/// which is the identifier when it has a tag or a digest and `<identifier>:<version>` otherwise;
/// the package arguments follow it.
///
/// # Errors
///
/// Returns an [`ExpandError`] when a value is missing, not allowed, or opaque in an argument,
/// [`ExpandError::TooLarge`] when the arguments and environment variable values would together be
/// longer than 1 MiB. Opaque pieces are not counted; a caller that resolves them adds each value's
/// length to the same 1 MiB.
///
/// # Panics
///
/// Never in practice: a supported method has a registry type with a runner, and no input
/// problem.
pub fn expand_package(
    execution: &PackageExecution,
    values: &BTreeMap<String, InputValue>,
    workspace: &str,
) -> Result<ExpandedPackage, ExpandError> {
    let parts = UnsupportedParts::default();
    let sites = Sites::whole_package(execution, &parts);
    let expander = Expander::new(&sites, values, workspace)?;
    let Elements {
        arguments,
        key_values: env_vars,
    } = expander.elements(&sites.elements)?;
    let (program, mut args) = runner(execution, env_vars.iter().map(|(name, _)| name.as_str()));
    args.extend(arguments);
    Ok(ExpandedPackage {
        program: program.to_owned(),
        args,
        env_vars,
    })
}

/// The runner's program and its arguments for `execution`, with one `-e <NAME>` for each of
/// `env_vars`, the environment variables kept, for an `oci` package.
fn runner<'n>(
    execution: &PackageExecution,
    env_vars: impl IntoIterator<Item = &'n str>,
) -> (&'static str, Vec<String>) {
    let identifier = execution.identifier();
    let with_version = |separator: &str| match execution.version() {
        Some(version) => format!("{identifier}{separator}{version}"),
        None => identifier.to_owned(),
    };
    match execution.registry_type() {
        RegistryType::Npm => (NPX, vec!["-y".to_owned(), with_version("@")]),
        RegistryType::Pypi => (UVX, vec![with_version("==")]),
        RegistryType::Oci => {
            let reference = ImageRef::parse(identifier);
            let image = if reference.tag.is_some() || reference.digest.is_some() {
                identifier.to_owned()
            } else {
                with_version(":")
            };
            let mut args: Vec<String> = ["run", "-i", "--rm"].map(str::to_owned).into();
            // Docker reads the value of each `-e <NAME>` from its own environment, so an omitted
            // variable gets no `-e` and a variable of that name on the host never reaches the
            // server.
            for name in env_vars {
                args.extend(["-e".to_owned(), name.to_owned()]);
            }
            args.push(image);
            (DOCKER, args)
        }
        RegistryType::Other(_) => {
            unreachable!("a supported method has a registry type with a runner")
        }
    }
}

/// The command line of `execution` as an output about the server shows it: what
/// [`expand_package`] gives with `values`, `${WORKSPACE}` kept as written, where an input
/// without a value does not fail. An argument or environment variable that refers to an optional
/// input without a value, fixed value, or default is left out, as expansion leaves it out; an
/// opaque value and a required input without a value are written as the placeholder `{name}`.
/// No value is checked against its input's `choices` or `format`, and only the arguments count
/// toward the 1 MiB bound.
///
/// # Errors
///
/// [`ExpandError::TooLarge`] when the arguments would be longer than the 1 MiB that expansion
/// allows; never without `values` once [`check_fixed_arguments`] accepted `execution`.
pub fn shown_command_line(
    execution: &PackageExecution,
    values: &BTreeMap<String, InputValue>,
) -> Result<Vec<String>, ExpandError> {
    let parts = UnsupportedParts::default();
    let mut sites = Sites::whole_package(execution, &parts);
    let expander = Expander::resolved(&sites, WORKSPACE, Literals::AsWritten, |name, decl| {
        Ok(shown_value(values, name, decl))
    })?;
    let env_vars: Vec<&str> = sites
        .elements
        .iter()
        .filter_map(|element| match element.kind {
            ElementKind::EnvVar(name) if !expander.omits(element) => Some(name),
            _ => None,
        })
        .collect();
    let (program, args) = runner(execution, env_vars);
    sites.elements.retain(Element::is_argument);
    let arguments = expander.elements(&sites.elements)?.arguments;
    Ok(std::iter::once(program.to_owned())
        .chain(args)
        .chain(arguments)
        .collect())
}

/// The value the input `name` takes in an output about its server: its fixed value, the value
/// `values` gives it, or its default; else nothing for an optional input, and its placeholder for
/// a required one or an opaque value.
fn shown_value(values: &BTreeMap<String, InputValue>, name: &str, decl: &InputDecl) -> Resolved {
    if let Some(fixed) = &decl.fixed {
        return Resolved::Fixed(Fixed::new(fixed, WORKSPACE));
    }
    match (values.get(name), decl.default.as_deref()) {
        (Some(InputValue::Text(value)), _) => Resolved::Text(value.clone()),
        (None, Some(default)) => Resolved::Text(default.to_owned()),
        (None, None) if !decl.is_required => Resolved::Absent,
        _ => Resolved::Text(format!("{{{name}}}")),
    }
}

/// The package arguments of `execution` as the harness would receive them with each value the
/// user supplies still a placeholder, which an allowed-server record compares (configuration.md,
/// Allowing servers).
///
/// Each input takes the value its author fixed; an input in `supplied`, or one without a default,
/// is kept as its placeholder `{name}`, so the record binds the user's value to where it goes;
/// any other input takes its default as written (without the checks a value given gets). No
/// argument is omitted, and `${WORKSPACE}` is kept as written. The runner's own arguments and
/// the version are not part of it.
///
/// # Errors
///
/// [`ExpandError::TooLarge`] when the arguments would be longer than the 1 MiB that expansion
/// allows; never once [`check_fixed_arguments`] accepted `execution`.
pub fn fixed_arguments(
    execution: &PackageExecution,
    supplied: &BTreeSet<String>,
) -> Result<Vec<String>, ExpandError> {
    arguments_with(execution, |name, default| {
        supplied_or_default(supplied, name, default)
    })
}

/// The placeholder of `name` when the user supplies it or it has no default, else its default as
/// a record writes it.
fn supplied_or_default(supplied: &BTreeSet<String>, name: &str, default: Option<&str>) -> String {
    match default {
        Some(default) if !supplied.contains(name) => double_braces(default).into_owned(),
        _ => format!("{{{name}}}"),
    }
}

/// Checks that [`fixed_arguments`] stays within the 1 MiB bound whatever the user supplies: each
/// input is taken at the longer of its default and its placeholder.
///
/// # Errors
///
/// [`ExpandError::TooLarge`] when it would not.
pub fn check_fixed_arguments(execution: &PackageExecution) -> Result<(), ExpandError> {
    arguments_with(execution, longest_of).map(drop)
}

/// The longer of the input `name`'s default and its placeholder, as a record can write it.
fn longest_of(name: &str, default: Option<&str>) -> String {
    let placeholder = format!("{{{name}}}");
    match default.map(double_braces) {
        Some(default) if default.len() > placeholder.len() => default.into_owned(),
        _ => placeholder,
    }
}

/// The package arguments of `execution` written as [`Template::written`] writes a template: each
/// input's fixed value, else the text `value_of` gives for its name and default, with literal
/// braces doubled; substituted text is never expanded again.
fn arguments_with(
    execution: &PackageExecution,
    value_of: impl Fn(&str, Option<&str>) -> String,
) -> Result<Vec<String>, ExpandError> {
    let parts = UnsupportedParts::default();
    let mut sites = Sites::whole_package(execution, &parts);
    sites.elements.retain(Element::is_argument);
    let expander = Expander::resolved(&sites, WORKSPACE, Literals::Doubled, |name, decl| {
        Ok(Resolved::Text(match &decl.fixed {
            Some(fixed) => parse_checked(fixed).written(),
            None => value_of(name, decl.default.as_deref()),
        }))
    })?;
    Ok(expander.elements(&sites.elements)?.arguments)
}

/// Expands a bundled server into the command line and environment variables to run it with
/// (section 4.5).
///
/// `program` and the first arguments are the runtime's command line with `server_root` for the
/// server's directory, and the author's arguments follow them; `${SERVER_ROOT}` in an argument or
/// an environment variable is `server_root` too. Values are chosen, checked, and omitted as
/// [`expand_package`] does, within the same bound, which the runtime's command line is not
/// counted in.
///
/// # Errors
///
/// As [`expand_package`].
pub fn expand_bundle(
    execution: &BundleExecution,
    values: &BTreeMap<String, InputValue>,
    workspace: &str,
    server_root: &str,
) -> Result<ExpandedPackage, ExpandError> {
    let manifest = execution.manifest();
    let env = manifest.env().iter().map(|(_, value)| value.as_str());
    let templates = manifest.arguments().iter().map(String::as_str).chain(env);
    let expander = Expander::bundled(
        manifest,
        templates,
        server_root,
        workspace,
        Literals::AsWritten,
        |name, decl| resolve(name, decl, values.get(name), workspace),
    )?;
    let entry = manifest.entry().as_str();
    let (program, mut args) = manifest.runtime().command_line(server_root, entry);
    for value in manifest.arguments() {
        if let Some(expanded) = expander.template(value)? {
            args.push(expanded.into_argument()?);
        }
    }
    let mut env_vars = Vec::new();
    for (name, value) in manifest.env() {
        if let Some(expanded) = expander.template(value)? {
            env_vars.push((name.clone(), expanded));
        }
    }
    Ok(ExpandedPackage {
        program,
        args,
        env_vars,
    })
}

/// The arguments of a bundled server as an allowed-server record compares them, as
/// [`fixed_arguments`] writes a package's: the arguments of the runtime's command line after its
/// program, and then the author's arguments, with `${SERVER_ROOT}` and `${WORKSPACE}` kept as
/// written. The program is left out as a package's runner is; the server's digest, which covers
/// its manifest, tells the runtimes apart.
///
/// # Errors
///
/// [`ExpandError::TooLarge`] when the arguments, the runtime's included, would be longer than
/// the 1 MiB that expansion allows.
pub fn bundle_fixed_arguments(
    execution: &BundleExecution,
    supplied: &BTreeSet<String>,
) -> Result<Vec<String>, ExpandError> {
    bundle_arguments_with(execution, |name, default| {
        supplied_or_default(supplied, name, default)
    })
}

/// The command line of a bundled server as outputs show it: what [`expand_bundle`] gives with
/// `values`, its directory kept as `${SERVER_ROOT}` and `${WORKSPACE}` as written, each input
/// taking its value as [`shown_command_line`] says. Only the author's arguments count toward the
/// 1 MiB bound, as they do in [`expand_bundle`].
///
/// # Errors
///
/// [`ExpandError::TooLarge`] when the arguments would be longer than the 1 MiB that expansion
/// allows; never without `values` once [`check_bundle_fixed_arguments`] accepted `execution`.
pub fn bundle_command_line(
    execution: &BundleExecution,
    values: &BTreeMap<String, InputValue>,
) -> Result<Vec<String>, ExpandError> {
    let manifest = execution.manifest();
    let expander = Expander::bundled(
        manifest,
        manifest.arguments().iter().map(String::as_str),
        SERVER_ROOT,
        WORKSPACE,
        Literals::AsWritten,
        |name, decl| Ok(shown_value(values, name, decl)),
    )?;
    let (program, mut line) = manifest
        .runtime()
        .command_line(SERVER_ROOT, manifest.entry().as_str());
    for value in manifest.arguments() {
        if let Some(expanded) = expander.template(value)? {
            line.push(expanded.into_argument()?);
        }
    }
    Ok(std::iter::once(program).chain(line).collect())
}

/// Checks that [`bundle_fixed_arguments`] stays within the 1 MiB bound whatever the user
/// supplies, as [`check_fixed_arguments`] checks a package's.
///
/// # Errors
///
/// [`ExpandError::TooLarge`] when it would not.
pub fn check_bundle_fixed_arguments(execution: &BundleExecution) -> Result<(), ExpandError> {
    bundle_arguments_with(execution, longest_of).map(drop)
}

/// The arguments of [`bundle_fixed_arguments`], each input written as `value_of` gives it for its
/// name and default.
fn bundle_arguments_with(
    execution: &BundleExecution,
    value_of: impl Fn(&str, Option<&str>) -> String,
) -> Result<Vec<String>, ExpandError> {
    let manifest = execution.manifest();
    let arguments = manifest.arguments().iter().map(String::as_str);
    let expander = Expander::bundled(
        manifest,
        arguments,
        SERVER_ROOT,
        WORKSPACE,
        Literals::Doubled,
        |name, decl| Ok(Resolved::Text(value_of(name, decl.default.as_deref()))),
    )?;
    let entry = double_braces(manifest.entry().as_str());
    let (_, mut line) = manifest.runtime().command_line(SERVER_ROOT, &entry);
    // The record's reader counts the runtime's arguments toward its bound too.
    for arg in &line {
        expander.reserve(arg.len())?;
    }
    for value in manifest.arguments() {
        if let Some(expanded) = expander.template(value)? {
            line.push(expanded.into_argument()?);
        }
    }
    Ok(line)
}

/// Expands a remote method into the URL and headers to connect with (section 4.3).
///
/// Values are chosen as for [`expand_package`]. A header that refers to an optional input with no
/// value is omitted, and such an input becomes empty text in the URL. Values substituted into the
/// URL are percent-encoded, except the value of a placeholder that begins the URL and is followed
/// by `/`, `?`, or nothing, which must itself be an absolute URL; any other value, the workspace
/// included, must not be exactly `.` or `..`. The expanded URL must be an absolute RFC 3986 URI
/// with the `http` or `https` scheme, a host that is a DNS name, a dotted-decimal IPv4 address
/// without leading zeros, or a bracketed IPv6 address, no user information, and no fragment, and
/// use `https` unless its host is `localhost`, in `127.0.0.0/8`, or `[::1]`. The text of each
/// header value must have no control character other than horizontal tab; the caller checks the
/// opaque values it supplies, against these rules and against the input's `choices` and `format`
/// from [`Support::inputs`](crate::Support::inputs), which expansion does not check for them.
///
/// # Errors
///
/// Returns an [`ExpandError`] when a value is missing, not allowed, opaque in the URL, or a dot
/// segment there ([`ExpandError::DotSegment`]), when the expanded URL fails a check,
/// [`ExpandError::TooLarge`] when the URL and header values would together be longer than 1 MiB,
/// and [`ExpandError::HeaderValue`] when a header value has a control character. Opaque pieces are
/// not counted; a caller that resolves them adds each value's length to the same 1 MiB.
///
/// # Panics
///
/// Never in practice: a supported method has no input problem.
pub fn expand_remote(
    execution: &RemoteExecution,
    values: &BTreeMap<String, InputValue>,
    workspace: &str,
) -> Result<ExpandedRemote, ExpandError> {
    let sites = Sites::remote(execution);
    let expander = Expander::new(&sites, values, workspace)?;
    let url = expander.url(execution.url())?;
    let headers = expander.elements(&sites.elements)?.key_values;
    for (name, value) in &headers {
        let carried = value.pieces().iter().all(|piece| match piece {
            Piece::Text(text) => is_header_text(text),
            Piece::Opaque { .. } => true,
        });
        if !carried {
            return Err(ExpandError::HeaderValue { name: name.clone() });
        }
    }
    Ok(ExpandedRemote { url, headers })
}

/// The URL of `execution` as [`expand_remote`] expands it with `values`, with the same checks,
/// whatever its headers need: an output shows where the server connects before a header's value
/// is given.
///
/// # Errors
///
/// The [`ExpandError`] of the URL's own inputs and of the URL, as [`expand_remote`] gives it.
pub fn shown_url(
    execution: &RemoteExecution,
    values: &BTreeMap<String, InputValue>,
    workspace: &str,
) -> Result<String, ExpandError> {
    let mut sites = Sites::remote(execution);
    sites.elements.clear();
    Expander::new(&sites, values, workspace)?.url(execution.url())
}

/// Expanded arguments, environment variables, and headers, without those omitted.
#[derive(Debug)]
pub(super) struct Elements {
    /// The arguments, as text.
    arguments: Vec<String>,
    /// The environment variables or headers, by name.
    key_values: Vec<(String, Expanded)>,
}

/// The value an input takes in one expansion.
#[derive(Debug)]
pub(super) enum Resolved {
    /// Text to substitute.
    Text(String),
    /// A value fixed by the author, written out only when it is used and fits.
    Fixed(Fixed),
    /// A value the caller supplies itself.
    Opaque,
    /// No value: what refers to the input is omitted, or in a URL it becomes empty text.
    Absent,
}

/// A value fixed by the author, whose `${WORKSPACE}` can make it much longer than the package.
#[derive(Debug)]
pub(super) struct Fixed {
    /// The value as parsed, with `${WORKSPACE}` not yet replaced.
    template: Template,
    /// The length of the value once `${WORKSPACE}` is replaced.
    len: usize,
    /// The value, written out on its first use.
    pub(super) text: OnceCell<String>,
}

impl Fixed {
    /// Parses the fixed value `value`, which refers to no input, for the workspace `workspace`.
    fn new(value: &str, workspace: &str) -> Self {
        let template = parse_checked(value);
        let len = template
            .tokens
            .iter()
            .map(|token| match token {
                Token::Text(text) => text.len(),
                Token::Workspace => workspace.len(),
                Token::ServerRoot => SERVER_ROOT.len(),
                Token::Placeholder(name) => unknown(name),
            })
            .fold(0, usize::saturating_add);
        Self {
            template,
            len,
            text: OnceCell::new(),
        }
    }
}

/// Expands the parts of one method with the values of its inputs.
#[derive(Debug)]
pub(super) struct Expander<'w> {
    /// The value of each input of the parts.
    pub(super) values: BTreeMap<String, Resolved>,
    /// What `${WORKSPACE}` stands for.
    workspace: &'w str,
    /// How the literal text of the parts is written.
    literals: Literals,
    /// The bytes of output written so far, which never exceed [`MAX_EXPANDED_BYTES`].
    written: Cell<usize>,
    /// What `${SERVER_ROOT}` stands for in a bundled server's templates; `None` for a package or a
    /// remote, whose templates keep it as literal text.
    bundle_root: Option<&'w str>,
}

/// How an expander writes the literal text of the templates it expands.
#[derive(Debug, Clone, Copy)]
enum Literals {
    /// As the program receives it, for a launch.
    AsWritten,
    /// With braces doubled, for a record that keeps placeholders apart from literal braces.
    Doubled,
}

impl<'w> Expander<'w> {
    /// Collects the inputs of `sites` and decides the value of each that the parts use.
    ///
    /// A declared input that nothing uses, such as a variable of a fixed value, needs no value:
    /// it is not resolved, so a required one does not block the expansion.
    pub(super) fn new(
        sites: &Sites<'_>,
        given: &BTreeMap<String, InputValue>,
        workspace: &'w str,
    ) -> Result<Self, ExpandError> {
        Self::resolved(sites, workspace, Literals::AsWritten, |name, decl| {
            resolve(name, decl, given.get(name), workspace)
        })
    }

    /// Collects the inputs of `sites` and decides the value of each that the parts use with
    /// `resolve`, writing literal text as `literals` says.
    fn resolved(
        sites: &Sites<'_>,
        workspace: &'w str,
        literals: Literals,
        resolve: impl Fn(&str, &InputDecl) -> Result<Resolved, ExpandError>,
    ) -> Result<Self, ExpandError> {
        let table = Table::collect(sites);
        let used = used_inputs(sites);
        let values = table
            .decls
            .into_iter()
            .filter(|(name, _)| used.contains(name))
            .map(|(name, decl)| {
                let value = resolve(&name, &decl)?;
                Ok((name, value))
            })
            .collect::<Result<_, ExpandError>>()?;
        Ok(Self {
            values,
            workspace,
            literals,
            written: Cell::new(0),
            bundle_root: None,
        })
    }

    /// Decides with `resolve` the value of each input of `manifest` that `templates`, some of its
    /// arguments and environment values, use, for the server's directory `root`. The inputs are
    /// the manifest's, each resolved once, and no element is built for a template.
    fn bundled<'t>(
        manifest: &BundleManifest,
        templates: impl IntoIterator<Item = &'t str>,
        root: &'w str,
        workspace: &'w str,
        literals: Literals,
        resolve: impl Fn(&str, &InputDecl) -> Result<Resolved, ExpandError>,
    ) -> Result<Self, ExpandError> {
        let mut used = BTreeSet::new();
        for template in templates {
            let template = parse_bundled_checked(template);
            used.extend(template.placeholders().map(str::to_owned));
        }
        let values = manifest
            .inputs()
            .iter()
            .filter(|(name, _)| used.contains(*name))
            .map(|(name, decl)| Ok((name.clone(), resolve(name, decl)?)))
            .collect::<Result<_, ExpandError>>()?;
        Ok(Self {
            values,
            workspace,
            literals,
            written: Cell::new(0),
            bundle_root: Some(root),
        })
    }

    /// Returns the text of a fixed value, writing it out on first use only if its length fits
    /// in what is left of the output, so that it is never built larger than the output may be.
    fn fixed_text<'v>(&self, fixed: &'v Fixed) -> Result<&'v str, ExpandError> {
        let len = self.written.get().saturating_add(fixed.len);
        if len > MAX_EXPANDED_BYTES {
            return Err(too_large(len));
        }
        Ok(fixed.text.get_or_init(|| {
            let mut text = String::with_capacity(fixed.len);
            for token in &fixed.template.tokens {
                match token {
                    Token::Text(part) => text.push_str(part),
                    Token::Workspace => text.push_str(self.workspace),
                    Token::ServerRoot => text.push_str(SERVER_ROOT),
                    Token::Placeholder(name) => unknown(name),
                }
            }
            text
        }))
    }

    /// What `${SERVER_ROOT}` stands for, which only a bundled server's templates hold as a token.
    fn server_root(&self) -> &'w str {
        self.bundle_root.unwrap_or(SERVER_ROOT)
    }

    /// The literal `text` as [`Literals`] says to write it.
    fn literal<'t>(&self, text: &'t str) -> Cow<'t, str> {
        match self.literals {
            Literals::AsWritten => Cow::Borrowed(text),
            Literals::Doubled => double_braces(text),
        }
    }

    /// Reports whether the input `name` has no value, which omits what refers to it.
    fn is_absent(&self, name: &str) -> bool {
        matches!(self.values.get(name), Some(Resolved::Absent))
    }

    /// Counts `len` more bytes of output, before they are written.
    fn reserve(&self, len: usize) -> Result<(), ExpandError> {
        let written = self.written.get().saturating_add(len);
        if written > MAX_EXPANDED_BYTES {
            return Err(too_large(written));
        }
        self.written.set(written);
        Ok(())
    }

    /// Appends `text` to `expanded`, once it fits.
    fn push_text(&self, expanded: &mut Expanded, text: &str) -> Result<(), ExpandError> {
        self.reserve(text.len())?;
        expanded.push_text(text);
        Ok(())
    }

    /// Appends `text` to `url`, once it fits.
    fn push_url_text(&self, url: &mut String, text: &str) -> Result<(), ExpandError> {
        self.reserve(text.len())?;
        url.push_str(text);
        Ok(())
    }

    /// Appends `value`, the value of `name`, to `url` percent-encoded, once its encoded form fits.
    fn push_url_value(&self, url: &mut String, name: &str, value: &str) -> Result<(), ExpandError> {
        // A whole `.` or `..` between two `/` is a dot segment, which URI readers remove with the
        // segment before it, even percent-encoded: WHATWG parsers read `%2E` as `.`, and RFC 3986
        // normalizers decode it first.
        if matches!(value, "." | "..") {
            return Err(ExpandError::DotSegment {
                name: name.to_owned(),
            });
        }
        let encoded: usize = value
            .bytes()
            .map(|byte| if is_unreserved(byte) { 1 } else { 3 })
            .sum();
        self.reserve(encoded)?;
        push_percent_encoded(url, value);
        Ok(())
    }

    /// Expands `elements`: arguments as text, and environment variables and headers as pieces.
    pub(super) fn elements(&self, elements: &[Element<'_>]) -> Result<Elements, ExpandError> {
        let mut arguments = Vec::new();
        let mut key_values = Vec::new();
        for element in elements {
            let Some(expanded) = self.element(element)? else {
                continue;
            };
            match element.kind {
                ElementKind::Positional(_) => arguments.push(expanded.into_argument()?),
                ElementKind::Named(name) => {
                    let name = self.literal(name);
                    self.reserve(name.len() + 1)?;
                    arguments.push(format!("{name}={}", expanded.into_argument()?));
                }
                ElementKind::EnvVar(name) | ElementKind::Header(name) => {
                    key_values.push((name.to_owned(), expanded));
                }
            }
        }
        Ok(Elements {
            arguments,
            key_values,
        })
    }

    /// Reports whether `element` refers to an absent input and is omitted, as
    /// [`element`](Self::element) decides it, without expanding it.
    fn omits(&self, element: &Element<'_>) -> bool {
        match (element.input, &element.fields.value) {
            (Some(name), _) => self.is_absent(name),
            (None, None) => true,
            (None, Some(value)) => parse_checked(value)
                .placeholders()
                .any(|name| self.is_absent(name)),
        }
    }

    /// Expands the value of `element`, or returns `None` when it refers to an absent input and
    /// is omitted.
    ///
    /// Whether it is omitted is decided before anything is written, so an omitted element takes
    /// nothing from the output's limit.
    fn element(&self, element: &Element<'_>) -> Result<Option<Expanded>, ExpandError> {
        let mut expanded = Expanded::default();
        if let Some(name) = element.input {
            let present = self.substitute(name, &mut expanded)?;
            return Ok(present.then_some(expanded));
        }
        // A positional argument with neither `valueHint` nor `value` is malformed, so the typed
        // view never has one.
        let Some(value) = &element.fields.value else {
            return Ok(None);
        };
        self.template(value)
    }

    /// Expands the template `value`, or returns `None` when it refers to an absent input and is
    /// omitted, which is decided before anything is written.
    fn template(&self, value: &str) -> Result<Option<Expanded>, ExpandError> {
        let mut expanded = Expanded::default();
        let template = match self.bundle_root {
            Some(_) => parse_bundled_checked(value),
            None => parse_checked(value),
        };
        if template.placeholders().any(|name| self.is_absent(name)) {
            return Ok(None);
        }
        for token in template.tokens {
            match token {
                Token::Text(text) => self.push_text(&mut expanded, &self.literal(&text))?,
                Token::Workspace => self.push_text(&mut expanded, self.workspace)?,
                Token::ServerRoot => self.push_text(&mut expanded, self.server_root())?,
                Token::Placeholder(name) => {
                    self.substitute(&name, &mut expanded)?;
                }
            }
        }
        Ok(Some(expanded))
    }

    /// Appends the value of the input `name` to `expanded`, and reports whether it has one.
    fn substitute(&self, name: &str, expanded: &mut Expanded) -> Result<bool, ExpandError> {
        match self.values.get(name) {
            Some(Resolved::Text(text)) => self.push_text(expanded, text)?,
            Some(Resolved::Fixed(fixed)) => self.push_text(expanded, self.fixed_text(fixed)?)?,
            Some(Resolved::Opaque) => expanded.0.push(Piece::Opaque {
                input: name.to_owned(),
            }),
            Some(Resolved::Absent) => return Ok(false),
            None => unknown(name),
        }
        Ok(true)
    }

    /// Expands and checks the URL template `text`.
    fn url(&self, text: &str) -> Result<String, ExpandError> {
        let template = parse_checked(text);
        let mut url = String::new();
        let rest = match template.tokens.as_slice() {
            // The value makes up the whole scheme and authority, so it is not encoded.
            [Token::Placeholder(name), rest @ ..] if begins_path_or_query(rest) => {
                let value = self.url_value(name)?;
                if !has_scheme_and_authority(value) {
                    return Err(ExpandError::BaseUrlNotAbsolute { name: name.clone() });
                }
                self.push_url_text(&mut url, value)?;
                rest
            }
            tokens => tokens,
        };
        for token in rest {
            match token {
                Token::Text(text) => self.push_url_text(&mut url, text)?,
                Token::Workspace => self.push_url_value(&mut url, WORKSPACE, self.workspace)?,
                Token::ServerRoot => self.push_url_text(&mut url, self.server_root())?,
                Token::Placeholder(name) => {
                    self.push_url_value(&mut url, name, self.url_value(name)?)?;
                }
            }
        }
        check_url(url)
    }

    /// Returns the text of the input `name` in a URL, where an absent input is empty text.
    fn url_value(&self, name: &str) -> Result<&str, ExpandError> {
        match self.values.get(name) {
            Some(Resolved::Text(text)) => Ok(text),
            Some(Resolved::Fixed(fixed)) => self.fixed_text(fixed),
            Some(Resolved::Absent) => Ok(""),
            Some(Resolved::Opaque) => Err(ExpandError::OpaqueOutsideEnvOrHeader {
                name: name.to_owned(),
            }),
            None => unknown(name),
        }
    }
}

/// Returns the names of the inputs that the parts use: each element that is itself an input, the
/// placeholders of the other elements' values, and those of the URL.
fn used_inputs(sites: &Sites<'_>) -> BTreeSet<String> {
    let mut used = BTreeSet::new();
    let mut templates = Vec::new();
    for element in &sites.elements {
        match element.input {
            Some(name) => {
                used.insert(name.to_owned());
            }
            None => templates.extend(element.fields.value.as_deref()),
        }
    }
    templates.extend(sites.url);
    for template in templates {
        used.extend(parse_checked(template).placeholders().map(str::to_owned));
    }
    used
}

/// Decides the value of the input `name`: its fixed value, else the value given, else its
/// default.
fn resolve(
    name: &str,
    decl: &InputDecl,
    given: Option<&InputValue>,
    workspace: &str,
) -> Result<Resolved, ExpandError> {
    if let Some(fixed) = &decl.fixed {
        return Ok(Resolved::Fixed(Fixed::new(fixed, workspace)));
    }
    let value = match (given, &decl.default) {
        (Some(InputValue::Opaque), _) => return Ok(Resolved::Opaque),
        (Some(InputValue::Text(value)), _) | (None, Some(value)) => value,
        (None, None) if decl.is_required => {
            return Err(ExpandError::MissingRequired {
                name: name.to_owned(),
            });
        }
        (None, None) => return Ok(Resolved::Absent),
    };
    if !decl.choices.is_empty() && !decl.choices.contains(value) {
        return Err(ExpandError::NotAChoice {
            name: name.to_owned(),
            value: (!decl.is_secret).then(|| value.clone()),
        });
    }
    if !matches_format(decl.format, value) {
        return Err(ExpandError::BadFormat {
            name: name.to_owned(),
            format: decl.format,
        });
    }
    Ok(Resolved::Text(value.clone()))
}

/// Parses a template that input collection has already checked.
fn parse_checked(text: &str) -> Template {
    Template::parse(text).expect("a supported method has only well-formed templates")
}

/// Parses a bundled server's template, which reading its manifest has already checked.
fn parse_bundled_checked(text: &str) -> Template {
    Template::parse_bundled(text).expect("a bundle's manifest has only well-formed templates")
}

/// Stops on a placeholder that input collection has already rejected.
fn unknown(name: &str) -> ! {
    panic!("a supported method has no placeholder `{name}` without an input")
}
