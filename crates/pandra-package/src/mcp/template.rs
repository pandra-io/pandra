//! Templates in values and URLs, and the expansion of a method into a command line or a URL with
//! headers (specification sections 4.1 and 4.3).

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::mem;
use std::net::{Ipv4Addr, Ipv6Addr};

use super::input::InputFormat;
use crate::display::Untrusted;
use crate::uri::{Authority, UriHost, is_dns_label, is_scheme, is_uri_text};

pub(crate) mod expand;

pub(crate) use expand::{bundle_fixed_arguments, expand_remote, fixed_arguments};

/// The token that stands for the session's workspace.
const WORKSPACE: &str = "${WORKSPACE}";

/// The token that stands for a bundled server's directory, a variable only in a bundled
/// server's templates.
pub(super) const SERVER_ROOT: &str = "${SERVER_ROOT}";

/// The most bytes the package arguments, environment variable values, header values, and URL of
/// one method may expand to together (section 4.3), so that a placeholder repeated in a small
/// package cannot multiply a value into gigabytes.
///
/// Expansion counts every byte it writes. It cannot count the opaque pieces, whose values the
/// caller supplies, so a caller that resolves them adds each value's length to the same total.
pub const MAX_EXPANDED_BYTES: usize = 1024 * 1024;

/// A parsed `value` or URL: literal text, `${WORKSPACE}`, and `{name}` placeholders.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Template {
    /// The parts in order, with adjacent literal text joined.
    tokens: Vec<Token>,
}

/// A part of a template.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Token {
    /// Literal text, with `{{` and `}}` already turned into single braces.
    Text(String),
    /// `${WORKSPACE}`, the session's workspace.
    Workspace,
    /// `${SERVER_ROOT}`, a bundled server's directory, which only [`Template::parse_bundled`]
    /// reads as a token.
    ServerRoot,
    /// `{name}`, by the name between the braces.
    Placeholder(String),
}

impl Template {
    /// Parses `text` in one pass (section 4.3).
    ///
    /// `{{` and `}}` are literal braces. `${...}` is one token that ends at the next `}`:
    /// `${WORKSPACE}` is the workspace, and any other `${...}` is literal text. Any other `{`
    /// starts a placeholder that ends at the next `}`.
    ///
    /// # Errors
    ///
    /// Returns a [`TemplateError`] for a `{` with no closing `}`, an empty `{}`, or a `}` that is
    /// neither part of `}}` nor the end of a placeholder.
    pub fn parse(text: &str) -> Result<Self, TemplateError> {
        Self::parse_as(text, Variables::Package)
    }

    /// Parses `text` as a bundled server's argument or environment value (section 4.5): as
    /// [`Template::parse`] does, except that `${SERVER_ROOT}` is the server's directory and any
    /// `${...}` other than it and `${WORKSPACE}` is refused, since an MCP Bundle client would read
    /// it as a variable.
    ///
    /// # Errors
    ///
    /// The errors of [`Template::parse`], and [`TemplateError::Variable`] for another `${...}`.
    pub fn parse_bundled(text: &str) -> Result<Self, TemplateError> {
        Self::parse_as(text, Variables::Bundled)
    }

    /// Parses `text` with the variables of `variables`.
    fn parse_as(text: &str, variables: Variables) -> Result<Self, TemplateError> {
        let mut tokens = Vec::new();
        let mut literal = String::new();
        let mut rest = text;
        while let Some(index) = rest.find(['{', '}', '$']) {
            literal.push_str(&rest[..index]);
            let offset = text.len() - rest.len() + index;
            let tail = &rest[index..];
            let length = if tail.starts_with("{{") {
                literal.push('{');
                2
            } else if tail.starts_with("}}") {
                literal.push('}');
                2
            } else if tail.starts_with("${") {
                let end = tail
                    .find('}')
                    .ok_or(TemplateError::Unclosed { offset: offset + 1 })?;
                let token = &tail[..=end];
                if token == WORKSPACE {
                    flush(&mut tokens, &mut literal);
                    tokens.push(Token::Workspace);
                } else if variables == Variables::Package {
                    literal.push_str(token);
                } else if token == SERVER_ROOT {
                    flush(&mut tokens, &mut literal);
                    tokens.push(Token::ServerRoot);
                } else {
                    return Err(TemplateError::Variable { offset });
                }
                end + 1
            } else if tail.starts_with('$') {
                literal.push('$');
                1
            } else if tail.starts_with('{') {
                let end = tail.find('}').ok_or(TemplateError::Unclosed { offset })?;
                if end == 1 {
                    return Err(TemplateError::EmptyPlaceholder { offset });
                }
                flush(&mut tokens, &mut literal);
                tokens.push(Token::Placeholder(tail[1..end].to_owned()));
                end + 1
            } else {
                return Err(TemplateError::UnmatchedClose { offset });
            };
            rest = &tail[length..];
        }
        literal.push_str(rest);
        flush(&mut tokens, &mut literal);
        Ok(Self { tokens })
    }

    /// Returns the parts in order.
    pub(super) fn tokens(&self) -> &[Token] {
        &self.tokens
    }

    /// Reports whether the template expands to the same text every time: it has no placeholder
    /// and no `${WORKSPACE}`.
    pub(crate) fn is_literal(&self) -> bool {
        self.tokens
            .iter()
            .all(|token| matches!(token, Token::Text(_)))
    }

    /// Substitutes `${WORKSPACE}` with `workspace` and each `{name}` with `values[name]`
    /// ([`InputValue::Text`] as text, [`InputValue::Opaque`] as a [`Piece::Opaque`]), with no
    /// `choices` or input `format` check, because a command's inputs declare nothing; `written`
    /// holds the bytes of earlier expansions, so that several templates share one budget.
    fn expand_counted(
        &self,
        values: &BTreeMap<String, InputValue>,
        workspace: &str,
        written: &mut usize,
    ) -> Result<Expanded, ExpandError> {
        let mut expanded = Expanded::default();
        let mut push = |expanded: &mut Expanded, text: &str| {
            let len = written.saturating_add(text.len());
            if len > MAX_EXPANDED_BYTES {
                return Err(too_large(len));
            }
            *written = len;
            expanded.push_text(text);
            Ok(())
        };
        for token in &self.tokens {
            match token {
                Token::Text(text) => push(&mut expanded, text)?,
                Token::Workspace => push(&mut expanded, workspace)?,
                // A package's template has no such token, since `parse` keeps the text literal.
                Token::ServerRoot => push(&mut expanded, SERVER_ROOT)?,
                Token::Placeholder(name) => match values.get(name) {
                    Some(InputValue::Text(value)) => push(&mut expanded, value)?,
                    Some(InputValue::Opaque) => expanded.0.push(Piece::Opaque {
                        input: name.clone(),
                    }),
                    None => return Err(ExpandError::MissingRequired { name: name.clone() }),
                },
            }
        }
        Ok(expanded)
    }

    /// Reports whether the template refers to `${WORKSPACE}`.
    pub fn uses_workspace(&self) -> bool {
        self.tokens.contains(&Token::Workspace)
    }

    /// Returns the names of the placeholders, in order, with repeats.
    pub fn placeholders(&self) -> impl Iterator<Item = &str> {
        self.tokens.iter().filter_map(|token| match token {
            Token::Placeholder(name) => Some(name.as_str()),
            Token::Text(_) | Token::Workspace | Token::ServerRoot => None,
        })
    }

    /// Returns the template written back in one spelling: literal braces doubled, and
    /// `${WORKSPACE}` and each `{name}` as they are, so that two templates that expand alike are
    /// written alike and a literal brace never reads as a placeholder.
    pub fn written(&self) -> String {
        self.tokens
            .iter()
            .map(|token| match token {
                Token::Text(text) => double_braces(text),
                Token::Workspace => Cow::Borrowed(WORKSPACE),
                Token::ServerRoot => Cow::Borrowed(SERVER_ROOT),
                Token::Placeholder(name) => Cow::Owned(format!("{{{name}}}")),
            })
            .collect()
    }
}

/// `text` with each brace doubled, as a template writes a literal brace.
fn double_braces(text: &str) -> Cow<'_, str> {
    if text.contains(['{', '}']) {
        Cow::Owned(text.replace('{', "{{").replace('}', "}}"))
    } else {
        Cow::Borrowed(text)
    }
}

/// Expands `templates` in order, substituting `${WORKSPACE}` with `workspace` and each `{name}`
/// with `values[name]` ([`InputValue::Text`] as text, [`InputValue::Opaque`] as a
/// [`Piece::Opaque`]), with no `choices` or input `format` check, because a command's inputs
/// declare nothing. Their ordinary text shares one 1 MiB budget, checked before allocation, so
/// that many small templates cannot multiply the output; opaque values are not counted.
///
/// # Errors
///
/// [`ExpandError::MissingRequired`] for a placeholder without a value, and
/// [`ExpandError::TooLarge`] once the text of all of them would pass the budget.
pub fn expand_together<'t>(
    templates: impl IntoIterator<Item = &'t Template>,
    values: &BTreeMap<String, InputValue>,
    workspace: &str,
) -> Result<Vec<Expanded>, ExpandError> {
    let mut written = 0;
    templates
        .into_iter()
        .map(|template| template.expand_counted(values, workspace, &mut written))
        .collect()
}

/// Which `${...}` a template reads as a variable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Variables {
    /// A package's: `${WORKSPACE}`, every other one literal text.
    Package,
    /// A bundled server's: `${WORKSPACE}` and `${SERVER_ROOT}`, every other one refused.
    Bundled,
}

/// Moves the literal text gathered so far into `tokens`, unless there is none.
fn flush(tokens: &mut Vec<Token>, literal: &mut String) {
    if !literal.is_empty() {
        tokens.push(Token::Text(mem::take(literal)));
    }
}

/// Why a template is malformed, with the byte offset of the brace at fault.
#[derive(Debug, Clone, PartialEq, Eq, Hash, thiserror::Error)]
pub enum TemplateError {
    /// A `{` with no closing `}`.
    #[error("`{{` at byte {offset} has no closing `}}`")]
    Unclosed {
        /// The offset of the `{`.
        offset: usize,
    },
    /// An empty placeholder, `{}`.
    #[error("empty placeholder `{{}}` at byte {offset}")]
    EmptyPlaceholder {
        /// The offset of the `{`.
        offset: usize,
    },
    /// A `}` that is neither part of `}}` nor the end of a placeholder.
    #[error("`}}` at byte {offset} is neither `}}}}` nor the end of a placeholder")]
    UnmatchedClose {
        /// The offset of the `}`.
        offset: usize,
    },
    /// In a bundled server's template, a `${...}` other than `${WORKSPACE}` and `${SERVER_ROOT}`.
    #[error(
        "`${{` at byte {offset} begins a variable other than ${{WORKSPACE}} and ${{SERVER_ROOT}}"
    )]
    Variable {
        /// The offset of the `$`.
        offset: usize,
    },
}

/// The value a caller gives for an input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputValue {
    /// A value as text.
    Text(String),
    /// A value the caller does not reveal, such as a secret: expansion keeps a piece that names
    /// the input in its place, and the caller supplies the value itself.
    ///
    /// Expansion cannot check a value it does not see, so the caller checks it against the
    /// input's `choices` and `format` from [`Support::inputs`](crate::Support::inputs), which
    /// constrain every value given (section 4.3).
    Opaque,
}

/// The value of an environment variable or header after expansion: text and opaque pieces.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Expanded(Vec<Piece>);

/// A part of an [`Expanded`] value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Piece {
    /// Literal text.
    Text(String),
    /// The value of the input named `input`, which the caller gave as [`InputValue::Opaque`].
    Opaque {
        /// The input's name.
        input: String,
    },
}

impl Expanded {
    /// Returns the pieces, in order, with no empty text and no two text pieces in a row.
    pub fn pieces(&self) -> &[Piece] {
        &self.0
    }

    /// Returns the value as text, or `None` when a piece is opaque.
    pub fn to_text(&self) -> Option<String> {
        self.0
            .iter()
            .map(|piece| match piece {
                Piece::Text(text) => Some(text.as_str()),
                Piece::Opaque { .. } => None,
            })
            .collect()
    }

    /// Appends `text`, joining it to the text before it.
    fn push_text(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        if let Some(Piece::Text(last)) = self.0.last_mut() {
            last.push_str(text);
        } else {
            self.0.push(Piece::Text(text.to_owned()));
        }
    }

    /// Returns the text of an argument, which holds only text.
    ///
    /// # Errors
    ///
    /// [`ExpandError::OpaqueOutsideEnvOrHeader`] naming the first opaque piece.
    pub fn into_argument(self) -> Result<String, ExpandError> {
        self.0
            .into_iter()
            .map(|piece| match piece {
                Piece::Text(text) => Ok(text),
                Piece::Opaque { input } => {
                    Err(ExpandError::OpaqueOutsideEnvOrHeader { name: input })
                }
            })
            .collect()
    }
}

/// A package method expanded into a command line and environment variables.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpandedPackage {
    /// The runner to start, such as `npx`.
    pub program: String,
    /// Everything after `program`: the rest of the runner's command line, for `oci` one
    /// `-e <NAME>` for each of `env_vars` before the image, and then the package arguments.
    pub args: Vec<String>,
    /// The environment variables to set, in `environmentVariables` order, without those omitted.
    pub env_vars: Vec<(String, Expanded)>,
}

/// A remote method expanded into a URL and headers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpandedRemote {
    /// The URL, checked as section 4.3 requires.
    pub url: String,
    /// The headers to send, in order, without those omitted.
    pub headers: Vec<(String, Expanded)>,
}

/// Why a method could not be expanded with the values given.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ExpandError {
    /// A required input has no value and no default.
    #[error("required input `{}` has no value", Untrusted(.name))]
    MissingRequired {
        /// The input's name.
        name: String,
    },
    /// A value is not one of the input's `choices`.
    #[error(
        "{} of input `{}` is not one of its choices",
        .value.as_ref().map_or_else(|| "the value".to_owned(), |value| format!("value \"{}\"", Untrusted(value))),
        Untrusted(.name)
    )]
    NotAChoice {
        /// The input's name.
        name: String,
        /// The value given, or `None` for a secret input, whose value is never repeated.
        value: Option<String>,
    },
    /// A value does not have the input's `format`.
    #[error("value of input `{}` is not a valid {format}", Untrusted(.name))]
    BadFormat {
        /// The input's name.
        name: String,
        /// The format the value lacks.
        format: InputFormat,
    },
    /// An opaque value for an input used in an argument or a URL, which hold only text.
    #[error(
        "input `{}` has an opaque value but is used in an argument or a URL, which hold only text",
        Untrusted(.name)
    )]
    OpaqueOutsideEnvOrHeader {
        /// The input's name.
        name: String,
    },
    /// The value of the input that makes up a URL's scheme and authority is not an absolute URL.
    #[error(
        "value of input `{}` must be an absolute URL, since it begins the URL",
        Untrusted(.name)
    )]
    BaseUrlNotAbsolute {
        /// The input's name.
        name: String,
    },
    /// An `http` URL whose host is not a loopback host.
    #[error(
        "URL {} must use https, since its host is not a loopback host",
        Untrusted(.url)
    )]
    InsecureUrl {
        /// The expanded URL.
        url: String,
    },
    /// An expanded URL that is not an absolute RFC 3986 URI with the `http` or `https` scheme, a
    /// host that is a DNS name, a dotted-decimal IPv4 address, or a bracketed IPv6 address, no user
    /// information, and no fragment.
    #[error(
        "URL {} is not an absolute http or https URI with a DNS name, dotted-decimal IPv4, or bracketed IPv6 host and without user information or fragment",
        Untrusted(.url)
    )]
    InvalidUrl {
        /// The expanded URL.
        url: String,
    },
    /// The package arguments, environment variable values, header values, and URL would together
    /// be longer than 1 MiB.
    ///
    /// Opaque pieces are not counted, since expansion does not know their values; a caller that
    /// resolves them adds each value's length to the same 1 MiB.
    #[error("the expanded method would be at least {len} bytes, more than the {max} allowed")]
    TooLarge {
        /// The bytes written so far and the part that did not fit.
        len: usize,
        /// The most bytes allowed.
        max: usize,
    },
    /// A value substituted into a URL, other than the one that makes up its scheme and authority,
    /// is exactly `.` or `..`, which URI readers would remove as a dot segment with the segment
    /// before it, encoded or not.
    #[error(
        "value of `{}` in the URL is `.` or `..`, which URI readers remove as a dot segment",
        Untrusted(.name)
    )]
    DotSegment {
        /// The input's name, or `${WORKSPACE}` for the workspace.
        name: String,
    },
    /// A header's expanded value contains a control character other than horizontal tab, which a
    /// request cannot carry as written; the value itself is not repeated, since it may be secret.
    #[error("value of header {} contains a control character", Untrusted(.name))]
    HeaderValue {
        /// The header's name.
        name: String,
    },
}

/// Returns the error for output that would reach `len` bytes, more than it may have.
fn too_large(len: usize) -> ExpandError {
    ExpandError::TooLarge {
        len,
        max: MAX_EXPANDED_BYTES,
    }
}

/// Reports whether what follows a URL's first placeholder makes that placeholder the whole
/// scheme and authority: `/`, `?`, or nothing.
fn begins_path_or_query(rest: &[Token]) -> bool {
    match rest.first() {
        None => true,
        Some(Token::Text(text)) => text.starts_with(['/', '?']),
        Some(Token::Workspace | Token::ServerRoot | Token::Placeholder(_)) => false,
    }
}

/// Reports whether `value`, which makes up a URL's whole scheme and authority, starts with a
/// scheme, `://`, and an authority RFC 3986 allows; the rest is checked with the expanded URL.
fn has_scheme_and_authority(value: &str) -> bool {
    value
        .split_once("://")
        .is_some_and(|(scheme, rest)| is_scheme(scheme) && Authority::split(rest).is_some())
}

/// Reports whether `byte` is one of the unreserved characters of RFC 3986: `A-Z`, `a-z`, `0-9`,
/// `-`, `.`, `_`, and `~`.
fn is_unreserved(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~')
}

/// `value` with every byte other than the unreserved characters of RFC 3986 written as `%` and
/// two uppercase hex digits, so it stays one path segment or query value.
pub fn percent_encode(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    push_percent_encoded(&mut encoded, value);
    encoded
}

/// Reports whether `url` is an absolute `https` URL, or `http` on a loopback host, with a host in
/// the one spelling section 4.3 allows and no user information or fragment.
pub fn is_https_or_loopback_http(url: &str) -> bool {
    check_url(url.to_owned()).is_ok()
}

/// Appends `value` to `url` with every byte other than the unreserved characters of RFC 3986
/// written as `%` and two uppercase hex digits.
fn push_percent_encoded(url: &mut String, value: &str) {
    for byte in value.bytes() {
        if is_unreserved(byte) {
            url.push(char::from(byte));
        } else {
            // RFC 3986 (section 2.1) recommends uppercase hex digits.
            write!(url, "%{byte:02X}").expect("writing to a String cannot fail");
        }
    }
}

/// Reports whether the digits after an authority's `:` name a TCP port, 0 to 65535, or are empty,
/// which means the scheme's default port. WHATWG URL parsers reject any larger number.
fn is_port(digits: &str) -> bool {
    digits.is_empty() || digits.parse::<u16>().is_ok()
}

/// Checks an expanded URL (section 4.3) and returns it with an ASCII DNS host lowercased, the
/// rest as written.
///
/// The URL must be an absolute RFC 3986 URI with the `http` or `https` scheme, which also makes it
/// match the `server.json` URL pattern `^https?://[^\s]+$`, with an authority RFC 3986 allows, a
/// host, a port no larger than 65535, no user information, and no fragment. Its host must have the
/// one spelling [`UrlHost`] allows, so that every URI parser reads the same host from it, and that
/// host text decides whether `http` is allowed: only for a loopback host.
pub(super) fn check_url(url: String) -> Result<String, ExpandError> {
    let scheme = if url.starts_with("https://") {
        "https://"
    } else {
        "http://"
    };
    let host = url
        .strip_prefix(scheme)
        .and_then(Authority::split)
        .filter(|(authority, tail)| {
            // An `@` would start user information, which `http` and `https` URIs must not have
            // (RFC 9110, section 4.2.4).
            authority.userinfo.is_none()
                && authority.port.is_none_or(is_port)
                && !tail.contains('#')
                && is_uri_text(tail, b"")
        })
        .and_then(|(authority, _)| UrlHost::new(authority.host));
    let Some(host) = host else {
        return Err(ExpandError::InvalidUrl { url });
    };
    if scheme != "https://" && !host.is_loopback() {
        return Err(ExpandError::InsecureUrl { url });
    }
    // With no user information, the host starts right after the scheme; WHATWG URL parsers
    // lowercase an ASCII host too, so both spellings are one origin.
    Ok(match host {
        UrlHost::Name(name) if name.bytes().any(|b| b.is_ascii_uppercase()) => {
            let end = scheme.len() + name.len();
            format!("{scheme}{}{}", name.to_ascii_lowercase(), &url[end..])
        }
        _ => url,
    })
}

/// The host of an expanded URL, in the one spelling section 4.3 allows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UrlHost<'a> {
    /// A DNS name: dot-separated labels of ASCII letters, digits, and inner `-`, each 1 to 63
    /// characters, whose last label is not a number.
    Name(&'a str),
    /// An IPv4 address in dotted-decimal form without leading zeros.
    Ipv4(Ipv4Addr),
    /// An IPv6 address, written in brackets in the form RFC 5952 recommends.
    Ipv6(Ipv6Addr),
}

impl<'a> UrlHost<'a> {
    /// Reads `host`, or returns `None` when it is spelled any way other than the one allowed.
    ///
    /// A host whose last label is a number, all digits or `0x` and hex digits, is an IPv4 address
    /// to WHATWG URL parsers, which also read `127.1`, `0177.0.0.1`, and `0x7f000001` as
    /// 127.0.0.1, while RFC 3986 reads a name. Such a host must therefore be dotted-decimal. An
    /// IPv6 address must be written as RFC 5952 recommends, which is how `Ipv6Addr` displays it.
    fn new(host: UriHost<'a>) -> Option<Self> {
        match host {
            UriHost::Ipv6(text) => {
                let address: Ipv6Addr = text.parse().ok()?;
                (address.to_string() == text).then_some(Self::Ipv6(address))
            }
            UriHost::Name(name) => {
                let last = name.rsplit('.').next().unwrap_or(name);
                let decimal = !last.is_empty() && last.bytes().all(|b| b.is_ascii_digit());
                let hex = last
                    .strip_prefix("0x")
                    .or_else(|| last.strip_prefix("0X"))
                    .is_some_and(|hex| hex.bytes().all(|b| b.is_ascii_hexdigit()));
                if decimal || hex {
                    name.parse::<Ipv4Addr>().ok().map(Self::Ipv4)
                } else {
                    name.split('.')
                        .all(is_dns_label)
                        .then_some(Self::Name(name))
                }
            }
        }
    }

    /// Reports whether the host is a loopback host: `localhost`, in `127.0.0.0/8`, or `[::1]`.
    fn is_loopback(self) -> bool {
        match self {
            Self::Name(name) => name.eq_ignore_ascii_case("localhost"),
            Self::Ipv4(address) => address.is_loopback(),
            Self::Ipv6(address) => address.is_loopback(),
        }
    }
}

/// Reports whether `text` can be a header value as written: it has no control character other than
/// horizontal tab (RFC 9110, section 5.5).
pub fn is_header_text(text: &str) -> bool {
    !text.chars().any(|c| c.is_control() && c != '\t')
}

/// Reports whether `value` has the form `format` asks of an input's value: a number as JSON
/// writes it, `true` or `false`, or any text.
pub fn matches_format(format: InputFormat, value: &str) -> bool {
    match format {
        InputFormat::Number => is_json_number(value),
        InputFormat::Boolean => matches!(value, "true" | "false"),
        InputFormat::String | InputFormat::Filepath => true,
    }
}

/// Reports whether `text` is a number as JSON writes it (RFC 8259, section 6).
fn is_json_number(text: &str) -> bool {
    /// Returns how many ASCII digits `bytes` starts with.
    fn digits(bytes: &[u8]) -> usize {
        bytes
            .iter()
            .take_while(|byte| byte.is_ascii_digit())
            .count()
    }
    let bytes = text.as_bytes();
    let mut rest = bytes.trim_prefix(b"-");
    rest = match rest.first() {
        Some(b'0') => &rest[1..],
        Some(b'1'..=b'9') => &rest[digits(rest)..],
        _ => return false,
    };
    if let Some(fraction) = rest.strip_prefix(b".") {
        let count = digits(fraction);
        if count == 0 {
            return false;
        }
        rest = &fraction[count..];
    }
    if let Some(exponent) = rest.strip_prefix(b"e").or_else(|| rest.strip_prefix(b"E")) {
        let exponent = exponent
            .strip_prefix(b"+")
            .or_else(|| exponent.strip_prefix(b"-"))
            .unwrap_or(exponent);
        let count = digits(exponent);
        if count == 0 {
            return false;
        }
        rest = &exponent[count..];
    }
    rest.is_empty()
}

#[cfg(test)]
mod tests;
