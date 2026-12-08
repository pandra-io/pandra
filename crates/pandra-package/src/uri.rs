//! The syntax of RFC 3986 URIs, in which MCP URLs (specification section 4.3) and provenance URIs
//! (section 6) are written.

use std::net::Ipv6Addr;

/// The reserved characters other than `[` and `]`, and the unreserved punctuation.
const URI_PUNCTUATION: &[u8] = b"-._~:/?#@!$&'()*+,;=";
/// The unreserved punctuation and the sub-delimiters of RFC 3986 (sections 2.2 and 2.3), the
/// characters of a registered name and of user information besides letters, digits, and `%`
/// escapes. It leaves out `:`, `@`, `/`, `?`, `#`, `[`, and `]`, which end or delimit a component.
pub(crate) const COMPONENT_PUNCTUATION: &[u8] = b"-._~!$&'()*+,;=";
/// The most characters in a DNS label (RFC 1035, section 2.3.4).
pub(crate) const MAX_DNS_LABEL_CHARS: usize = 63;

/// The prefix that makes a provenance URI a Git source's (section 6), followed by an `https://` or
/// `ssh://` URL.
pub(crate) const GIT_PREFIX: &str = "git+";
/// The beginning of an `https://` URL.
pub(crate) const HTTPS_PREFIX: &str = "https://";
/// The beginning of an `ssh://` URL, the one scheme whose provenance URI may name a user, as in
/// `git@github.com`.
pub(crate) const SSH_PREFIX: &str = "ssh://";
/// The beginning of the provenance URI of a package in a registry (section 6).
pub(crate) const OCI_PREFIX: &str = "oci://";

/// Writes the provenance URI of the repository `repository` in the registry `registry`:
/// `oci://<registry>/<repository>`, without a tag or digest.
pub fn oci_uri(registry: &str, repository: &str) -> String {
    format!("{OCI_PREFIX}{registry}/{repository}")
}

/// Reports whether `text` has only characters RFC 3986 allows in a URI: the unreserved
/// characters, the reserved characters other than `[` and `]`, the bytes of `extra`, and `%`
/// followed by two hex digits.
pub(crate) fn is_uri_text(text: &str, extra: &[u8]) -> bool {
    has_only(text, URI_PUNCTUATION, extra)
}

/// Reports whether `scheme` is a URI scheme (RFC 3986, section 3.1): a letter followed by letters,
/// digits, `+`, `-`, and `.`.
pub fn is_scheme(scheme: &str) -> bool {
    let bytes = scheme.as_bytes();
    bytes.first().is_some_and(u8::is_ascii_alphabetic)
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
}

/// Reports whether `label` is a DNS label (RFC 1123, section 2.1): 1 to 63 letters, digits, and
/// `-`, starting and ending with a letter or digit.
pub fn is_dns_label(label: &str) -> bool {
    let bytes = label.as_bytes();
    bytes.first().is_some_and(u8::is_ascii_alphanumeric)
        && bytes.last().is_some_and(u8::is_ascii_alphanumeric)
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || *b == b'-')
        && bytes.len() <= MAX_DNS_LABEL_CHARS
}

/// Reports whether `text` has only letters, digits, `%` followed by two hex digits, and the bytes
/// of `punctuation` and `extra`.
fn has_only(text: &str, punctuation: &[u8], extra: &[u8]) -> bool {
    let bytes = text.as_bytes();
    bytes.iter().enumerate().all(|(index, byte)| match byte {
        b'%' => bytes
            .get(index + 1..index + 3)
            .is_some_and(|hex| hex.iter().all(u8::is_ascii_hexdigit)),
        _ => byte.is_ascii_alphanumeric() || punctuation.contains(byte) || extra.contains(byte),
    })
}

/// An authority as RFC 3986 (section 3.2) reads it: `[userinfo@]host[:port]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Authority<'a> {
    /// The user information before `@`, if any.
    pub(crate) userinfo: Option<&'a str>,
    /// The host, possibly empty.
    pub(crate) host: UriHost<'a>,
    /// The digits after `:`, possibly none, if there is a `:`.
    pub(crate) port: Option<&'a str>,
}

/// The host of an [`Authority`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UriHost<'a> {
    /// An IPv6 address, as written between `[` and `]`.
    Ipv6(&'a str),
    /// A registered name or an IPv4 address, possibly empty.
    Name(&'a str),
}

impl<'a> Authority<'a> {
    /// Splits the text after a URI's `//` into its authority, which runs to the first `/`, `?`, or
    /// `#`, and the rest, or returns `None` when the authority is not one RFC 3986 allows with an
    /// IPv6 address as its only IP literal.
    pub(crate) fn split(after_slashes: &'a str) -> Option<(Self, &'a str)> {
        let end = after_slashes
            .find(['/', '?', '#'])
            .unwrap_or(after_slashes.len());
        let (authority, rest) = after_slashes.split_at(end);
        Some((Self::parse(authority)?, rest))
    }

    /// Reads `authority`, or returns `None` when RFC 3986 does not allow it: user information
    /// without `@`, a host that is an IPv6 address between `[` and `]` or a registered name, and a
    /// port of digits only. `IPvFuture` literals, which no URL this crate reads may use, are
    /// refused.
    fn parse(authority: &'a str) -> Option<Self> {
        let (userinfo, host_and_port) = match authority.split_once('@') {
            Some((userinfo, rest)) => (Some(userinfo), rest),
            None => (None, authority),
        };
        if userinfo.is_some_and(|userinfo| !has_only(userinfo, COMPONENT_PUNCTUATION, b":")) {
            return None;
        }
        let (host, port) = if let Some(rest) = host_and_port.strip_prefix('[') {
            let (literal, port) = rest.split_once(']')?;
            literal.parse::<Ipv6Addr>().ok()?;
            (UriHost::Ipv6(literal), port)
        } else {
            let end = host_and_port.find(':').unwrap_or(host_and_port.len());
            let (name, port) = host_and_port.split_at(end);
            if !has_only(name, COMPONENT_PUNCTUATION, b"") {
                return None;
            }
            (UriHost::Name(name), port)
        };
        let port = match port.strip_prefix(':') {
            Some(digits) if digits.bytes().all(|b| b.is_ascii_digit()) => Some(digits),
            None if port.is_empty() => None,
            _ => return None,
        };
        Some(Self {
            userinfo,
            host,
            port,
        })
    }
}
