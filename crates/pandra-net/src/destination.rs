//! A destination a run's rules allow: `HOST[:PORT]`, `*.DOMAIN[:PORT]`, `IPv4[:PORT]`, or
//! `localhost:PORT`.

use std::fmt;
use std::net::Ipv4Addr;
use std::str::FromStr;

/// The port of a destination written without one.
const DEFAULT_PORT: u16 = 443;
/// The longest name in text form, as DNS allows it.
const MAX_NAME_BYTES: usize = 253;
/// The longest label of a name, as DNS allows it.
const MAX_LABEL_BYTES: usize = 63;

/// The host part of a destination.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum HostPattern {
    /// One name, lower case and without a trailing dot.
    Name(String),
    /// Every name below a suffix: `example.com` for `*.example.com`, which matches
    /// `a.example.com` and `a.b.example.com` but not `example.com` itself.
    Wildcard(String),
    /// One IPv4 address.
    Ip(Ipv4Addr),
    /// The host's loopback, reached from the guest as `host.pandra.internal`.
    Localhost,
}

/// A host and a port that a run's rules allow.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Destination {
    host: HostPattern,
    port: u16,
}

impl Destination {
    /// The host part.
    pub fn host(&self) -> &HostPattern {
        &self.host
    }

    /// The port: 443 when the text gave none.
    pub fn port(&self) -> u16 {
        self.port
    }

    pub(crate) fn into_parts(self) -> (HostPattern, u16) {
        (self.host, self.port)
    }
}

/// Why a text is not a destination. The message never repeats the refused text; the fields
/// that carry it are for a caller that shows them escaped.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ParseDestinationError {
    /// The text is empty.
    #[error("a destination is empty")]
    Empty,
    /// The text has a scheme or a path.
    #[error("a destination is a host with an optional port, not a URL")]
    Url,
    /// The text is an IPv6 address.
    #[error("IPv6 addresses are not supported")]
    Ipv6,
    /// The port is not a number from 1 to 65535.
    #[error("the port is not a number from 1 to 65535")]
    Port {
        /// The text after the last `:`.
        port: String,
    },
    /// `localhost` without a port.
    #[error("localhost needs a port, as in localhost:5432")]
    LocalhostWithoutPort,
    /// `*` alone.
    #[error("`*` alone would allow every destination; name a domain, as in *.example.com")]
    BareWildcard,
    /// A `*` anywhere but as the whole first label.
    #[error("a wildcard is only allowed as the whole first label, as in *.example.com")]
    WildcardPosition,
    /// A wildcard over a single label, such as `*.com`.
    #[error("a wildcard needs at least two labels after `*.`")]
    WildcardTooBroad {
        /// The part after `*.`.
        suffix: String,
    },
    /// The host is not a valid name.
    #[error("not a valid host name: {reason}")]
    Name {
        /// What is wrong with it.
        reason: &'static str,
    },
}

impl FromStr for Destination {
    type Err = ParseDestinationError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        if text.is_empty() {
            return Err(ParseDestinationError::Empty);
        }
        if text.contains('/') {
            return Err(ParseDestinationError::Url);
        }
        if text.starts_with('[') || text.matches(':').count() > 1 {
            return Err(ParseDestinationError::Ipv6);
        }
        let (host, port) = match text.rsplit_once(':') {
            Some((host, port)) => (host, Some(parse_port(port)?)),
            None => (text, None),
        };
        let mut host = host.to_ascii_lowercase();
        if host.ends_with('.') {
            host.pop();
        }
        if host == "localhost" {
            let port = port.ok_or(ParseDestinationError::LocalhostWithoutPort)?;
            return Ok(Destination {
                host: HostPattern::Localhost,
                port,
            });
        }
        let port = port.unwrap_or(DEFAULT_PORT);
        Ok(Destination {
            host: parse_host(host)?,
            port,
        })
    }
}

fn parse_port(text: &str) -> Result<u16, ParseDestinationError> {
    let error = || ParseDestinationError::Port {
        port: text.to_owned(),
    };
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return Err(error());
    }
    match text.parse::<u16>() {
        Ok(port) if port > 0 => Ok(port),
        _ => Err(error()),
    }
}

fn parse_host(host: String) -> Result<HostPattern, ParseDestinationError> {
    if !host.is_empty() && host.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        return host
            .parse()
            .map(HostPattern::Ip)
            .map_err(|_| ParseDestinationError::Name {
                reason: "not an IPv4 address",
            });
    }
    if host == "*" {
        return Err(ParseDestinationError::BareWildcard);
    }
    if let Some(suffix) = host.strip_prefix("*.") {
        if suffix.contains('*') {
            return Err(ParseDestinationError::WildcardPosition);
        }
        if !suffix.contains('.') {
            return Err(ParseDestinationError::WildcardTooBroad {
                suffix: suffix.to_owned(),
            });
        }
        check_name(suffix)?;
        return Ok(HostPattern::Wildcard(suffix.to_owned()));
    }
    if host.contains('*') {
        return Err(ParseDestinationError::WildcardPosition);
    }
    check_name(&host)?;
    Ok(HostPattern::Name(host))
}

/// Checks a lower-case name without a trailing dot.
fn check_name(name: &str) -> Result<(), ParseDestinationError> {
    let error = |reason| Err(ParseDestinationError::Name { reason });
    if !name.is_ascii() {
        return error("write a non-ASCII name in its xn-- form");
    }
    if name.len() > MAX_NAME_BYTES {
        return error("the name is longer than 253 bytes");
    }
    for label in name.split('.') {
        if label.is_empty() {
            return error("a label is empty");
        }
        if label.len() > MAX_LABEL_BYTES {
            return error("a label is longer than 63 bytes");
        }
        if !label
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
        {
            return error("a label holds a character other than a-z, 0-9, - and _");
        }
        if label.starts_with('-') || label.ends_with('-') {
            return error("a label starts or ends with -");
        }
    }
    Ok(())
}

impl fmt::Display for Destination {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.host {
            HostPattern::Name(name) => write!(f, "{name}:{}", self.port),
            HostPattern::Wildcard(suffix) => write!(f, "*.{suffix}:{}", self.port),
            HostPattern::Ip(addr) => write!(f, "{addr}:{}", self.port),
            HostPattern::Localhost => write!(f, "localhost:{}", self.port),
        }
    }
}
