//! Git repository URLs as a definition or a command line writes them.
//!
//! The text comes from projects, remotes, and command lines, so the parser is our own and bounded:
//! it makes a fixed number of linear passes over the text and never recurses.

use std::borrow::Cow;
use std::fmt;
use std::net::Ipv6Addr;

use pandra_package::{
    RECOGNIZED_GIT_HOSTS, Untrusted, UriKind, check_provenance_uri, is_dns_label,
};

/// The beginning of an HTTPS URL.
const HTTPS_PREFIX: &str = "https://";
/// The beginning of an SSH URL.
const SSH_PREFIX: &str = "ssh://";
/// What marks a URL as a Git URL on a command line, as in `git+https://`.
const GIT_PREFIX: &str = "git+";

/// The Git hosts whose repositories are always `owner/name`, so that the rest of a path is the
/// subdirectory even without `//`.
pub(crate) const OWNER_NAME_HOSTS: [&str; 3] = ["github.com", "bitbucket.org", "codeberg.org"];
/// What separates a Git repository from the agent's subdirectory.
pub(crate) const SUBDIR_SEPARATOR: &str = "//";

/// Whether `host` is one of `hosts`, in any letter case.
pub(crate) fn is_host_in(host: &str, hosts: &[&str]) -> bool {
    hosts.iter().any(|known| host.eq_ignore_ascii_case(known))
}

/// How a Git URL reaches its repository.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitScheme {
    /// An `https://` URL.
    Https,
    /// An `ssh://` URL.
    Ssh,
}

impl GitScheme {
    /// Returns the scheme a URL starts with, if it is one of these.
    fn of(url: &str) -> Option<Self> {
        if url.starts_with(HTTPS_PREFIX) {
            Some(Self::Https)
        } else if url.starts_with(SSH_PREFIX) {
            Some(Self::Ssh)
        } else {
            None
        }
    }

    /// Returns the text a URL of this scheme starts with.
    fn prefix(self) -> &'static str {
        match self {
            Self::Https => HTTPS_PREFIX,
            Self::Ssh => SSH_PREFIX,
        }
    }
}

/// Where the text that [`GitUrl::parse`] reads was written, which decides the spellings it takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitUrlInput {
    /// A `git` value in `pandra.toml`: an `https://` or `ssh://` URL.
    Definition,
    /// A command-line argument or the URL of a remote, which may also be a `git+https://` or
    /// `git+ssh://` URL or an scp-like address such as `git@github.com:acme/skills.git`.
    Argument,
}

/// A Git repository URL: an `https://` or `ssh://` URL without credentials, query, or fragment.
///
/// It keeps the URL as written, which `pandra.toml`, `pandra.lock`, and provenance record, next to
/// its parts; the host is lowercased for connecting and comparing. A `.git` suffix is kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitUrl {
    written: String,
    scheme: GitScheme,
    user: Option<String>,
    host: String,
    port: Option<u16>,
    path: String,
}

impl GitUrl {
    /// Parses a Git URL written where `mode` says.
    ///
    /// Both modes take `https://` and `ssh://` URLs. An [`Argument`](GitUrlInput::Argument) also
    /// takes `git+https://` and `git+ssh://` URLs, whose `git+` is dropped, and an scp-like
    /// address `[user@]host:path`, which Git reads as such when there is no `scheme://` and no `/`
    /// before the first `:`. The address becomes the `ssh://` URL it stands for:
    /// `ssh://user@host/path` on a [recognized host](RECOGNIZED_GIT_HOSTS) or when `path` starts
    /// with `/` or `~`, and `ssh://user@host/~/path` otherwise, because Git finds a relative path
    /// in the user's home directory. An address that has a `%` or a path that starts with `/~` has
    /// no `ssh://` URL that Git reads the same way, so it is refused.
    ///
    /// The host must be a DNS name of ASCII letters, digits, and `-`, or an IPv6 address in
    /// brackets. A user name is allowed on `ssh://` only, without a password, of ASCII letters,
    /// digits, `.`, `_`, and `-`, not starting with `-`: Git passes it decoded to the user's `ssh`,
    /// which must never read it as an option, and whose configuration may hand it to a shell (as
    /// `%r` in a `ProxyCommand`), so it holds no shell syntax and no `%` escape. The path must name a repository, so it
    /// is not empty, `/`, or on `ssh://` the home directory `/~` or `/~/`, it has no empty segment
    /// other than one trailing slash, and the whole URL must be one the package format can record
    /// as a Git source's provenance.
    ///
    /// # Errors
    ///
    /// Returns a [`GitUrlError`] naming the first problem: a control character or whitespace
    /// anywhere, a spelling `mode` does not take
    /// (an scp-like address in a definition is [`ScpLike`](GitUrlError::ScpLike), with the `ssh://`
    /// URL to write instead), user information on `https://`, a password or an invalid user name
    /// on `ssh://`, a query, a fragment, a port that is not a number up to 65535, a host that
    /// is not allowed, no repository path, a `.` or `..` path segment (also with percent-encoded
    /// dots), an empty path segment, or a path with characters a URI does not allow. Every error
    /// shows the input with everything between `://` and the last `@` replaced by `***`, so that
    /// no credentials appear however they are malformed.
    pub fn parse(input: &str, mode: GitUrlInput) -> Result<Self, GitUrlError> {
        let shown = without_credentials(input);
        let url = || shown.as_ref().to_owned();
        if input.chars().any(|c| c.is_control() || c.is_whitespace()) {
            return Err(GitUrlError::Character { url: url() });
        }
        let written = match mode {
            GitUrlInput::Argument => input
                .strip_prefix(GIT_PREFIX)
                .filter(|url| GitScheme::of(url).is_some())
                .unwrap_or(input),
            GitUrlInput::Definition => input,
        };
        if let Some(scheme) = GitScheme::of(written) {
            return Self::from_url(written.to_owned(), scheme, &shown);
        }
        if let Some(ssh) = scp_like_to_ssh(input, &shown)? {
            let url = Self::from_url(ssh, GitScheme::Ssh, &shown)?;
            return match mode {
                GitUrlInput::Argument => Ok(url),
                GitUrlInput::Definition => Err(GitUrlError::ScpLike { ssh: url.written }),
            };
        }
        Err(GitUrlError::Scheme { url: url() })
    }

    /// Reads `written`, a URL of `scheme`, showing `shown` in errors.
    fn from_url(written: String, scheme: GitScheme, shown: &str) -> Result<Self, GitUrlError> {
        let url = || shown.to_owned();
        let rest = &written[scheme.prefix().len()..];
        if rest.contains('#') {
            return Err(GitUrlError::Fragment { url: url() });
        }
        if rest.contains('?') {
            return Err(GitUrlError::Query { url: url() });
        }
        let (authority, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
        // The last `@` ends the user information, as browsers read it; a user name cannot hold an
        // `@`, so an authority with two is refused either way.
        let (user, host_and_port) = match authority.rsplit_once('@') {
            Some((user, host_and_port)) => (Some(user), host_and_port),
            None => (None, authority),
        };
        let user = match (scheme, user) {
            (_, None) => None,
            (GitScheme::Https, Some(_)) => return Err(GitUrlError::UserInfo { url: url() }),
            (GitScheme::Ssh, Some(user)) if user.contains(':') => {
                return Err(GitUrlError::Password { url: url() });
            }
            (GitScheme::Ssh, Some(user)) if !is_ssh_user(user) => {
                return Err(GitUrlError::User { url: url() });
            }
            (GitScheme::Ssh, Some(user)) => Some(user.to_owned()),
        };
        let (host, port) = split_host_port(host_and_port);
        check_host(host, shown)?;
        let port = match port.strip_prefix(':') {
            None if port.is_empty() => None,
            // Text after an IPv6 address other than a port.
            None => return Err(GitUrlError::Host { url: url() }),
            // `u16` parsing alone would also take a sign.
            Some(digits) if digits.bytes().all(|b| b.is_ascii_digit()) => {
                match digits.parse::<u16>() {
                    Ok(port) => Some(port),
                    Err(_) => return Err(GitUrlError::Port { url: url() }),
                }
            }
            Some(_) => return Err(GitUrlError::Port { url: url() }),
        };
        // Only SSH reads `/~` as the home directory; over HTTPS it is an ordinary path.
        let home = scheme == GitScheme::Ssh && matches!(path, "/~" | "/~/");
        if home || matches!(path, "" | "/") {
            return Err(GitUrlError::NoRepository { url: url() });
        }
        // curl resolves literal dot segments (`..` also removes the preceding segment), and
        // servers may decode percent-encoded dots and resolve them too, so either way the
        // repository fetched would not be the one the URL shows and records.
        if path.split('/').any(|segment| {
            matches!(
                segment.replace("%2e", ".").replace("%2E", ".").as_str(),
                "." | ".."
            )
        }) {
            return Err(GitUrlError::DotSegment { url: url() });
        }
        // An identity and a reference separate a subdirectory from the repository with `//`, so a
        // repository path holding one would read back as another repository and subdirectory and
        // share their identity; one trailing slash ends the path without naming a directory.
        if path[1..].trim_suffix('/').split('/').any(str::is_empty) {
            return Err(GitUrlError::EmptySegment { url: url() });
        }
        // The definition, the lockfile, and provenance record the URL as written, so it has to be
        // one the package format accepts; the checks above leave only the path to fail here.
        if check_provenance_uri(&format!("{GIT_PREFIX}{written}"), UriKind::Git).is_err() {
            return Err(GitUrlError::PathCharacter { url: url() });
        }
        Ok(Self {
            scheme,
            user,
            host: host.to_ascii_lowercase(),
            port,
            path: path.to_owned(),
            written,
        })
    }

    /// Returns the URL as written: the text given, or for an argument, the text without `git+`
    /// or with an scp-like address converted, which is what `pandra add` writes.
    ///
    /// It is untrusted text, which a message shows only through [`Untrusted`].
    pub fn as_written(&self) -> &str {
        &self.written
    }

    /// Returns the URL as written, without one trailing `/`, joined to `subdir` as a reference
    /// writes a subdirectory: with `/` on the hosts where a repository is always `owner/name`,
    /// and with `//` on every other host. It is a label for people, which may not read back as
    /// a reference to the same source.
    ///
    /// It is untrusted text, which a message shows only through [`Untrusted`].
    pub fn with_subdir(&self, subdir: &str) -> String {
        let url = self.written.trim_suffix('/');
        let separator = if OWNER_NAME_HOSTS.contains(&self.host.as_str()) {
            "/"
        } else {
            SUBDIR_SEPARATOR
        };
        format!("{url}{separator}{subdir}")
    }

    /// Returns how the URL reaches its repository.
    pub fn scheme(&self) -> GitScheme {
        self.scheme
    }

    /// Returns the user name of an `ssh://` URL, or `None`.
    pub fn user(&self) -> Option<&str> {
        self.user.as_deref()
    }

    /// Returns the host in lowercase, an IPv6 address with its brackets.
    pub fn host(&self) -> &str {
        &self.host
    }

    /// Returns the port, or `None` when the URL names none.
    pub fn port(&self) -> Option<u16> {
        self.port
    }

    /// Returns the path as written, from the `/` after the host, or empty when there is none.
    pub fn path(&self) -> &str {
        &self.path
    }

    /// Returns the repository's identity as configuration.md's Git identities define it.
    ///
    /// On the [`RECOGNIZED_GIT_HOSTS`], `https://` without a port other than 443 and `ssh://git@`
    /// without a port name one repository: `<host>/<path>` with one trailing `/` and then one
    /// `.git` removed, lowercased on `github.com`. Elsewhere the key is
    /// `<scheme>://[<user>@]<host>[:<port>]<path>` with port 443 of `https://` removed, an SSH
    /// port kept, and one trailing `/` removed. Staleness, entry matching, cache names, and
    /// identities all compare this key.
    pub fn identity_key(&self) -> String {
        let path = self.path.trim_suffix('/');
        let default_port = match self.scheme {
            GitScheme::Https => matches!(self.port, None | Some(443)),
            GitScheme::Ssh => self.user.as_deref() == Some("git") && self.port.is_none(),
        };
        if default_port && self.is_recognized_host() {
            // GitHub ignores letter case, `.git` included.
            let path = if self.host == "github.com" {
                path.to_ascii_lowercase()
            } else {
                path.to_owned()
            };
            let repository = path.trim_suffix(".git");
            return format!("{}{repository}", self.host);
        }
        let user = self.user.as_deref().map(|user| format!("{user}@"));
        let port = match (self.scheme, self.port) {
            (GitScheme::Https, Some(443)) | (_, None) => None,
            (_, Some(port)) => Some(format!(":{port}")),
        };
        format!(
            "{}{}{}{}{path}",
            self.scheme.prefix(),
            user.unwrap_or_default(),
            self.host,
            port.unwrap_or_default()
        )
    }

    /// Reports whether the host is one of the [`RECOGNIZED_GIT_HOSTS`].
    fn is_recognized_host(&self) -> bool {
        RECOGNIZED_GIT_HOSTS.contains(&self.host.as_str())
    }
}

/// Whether `user` is an SSH user name a URL may give: ASCII letters, digits, `.`, `_`, and `-`,
/// not starting with `-`.
fn is_ssh_user(user: &str) -> bool {
    !user.is_empty()
        && !user.starts_with('-')
        && user
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// Writes the URL as written, which is untrusted text: a message shows it only through
/// [`Untrusted`].
impl fmt::Display for GitUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.written)
    }
}

/// Why text is not a Git URL that [`GitUrl::parse`] takes.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum GitUrlError {
    /// The text has a control character or whitespace.
    #[error("`{}` has a control character or whitespace", Untrusted(.url))]
    Character {
        /// The text as given, with anything between `://` and the last `@` replaced by `***`.
        url: String,
    },
    /// The text is not a URL of a scheme or a spelling the input takes.
    #[error("`{}` is not an `https://` or `ssh://` URL", Untrusted(.url))]
    Scheme {
        /// The text as given, with anything between `://` and the last `@` replaced by `***`.
        url: String,
    },
    /// A definition has an scp-like address, which is not a URL.
    #[error("an scp-like address is not a URL; write `{}` instead", Untrusted(.ssh))]
    ScpLike {
        /// The `ssh://` URL the address stands for.
        ssh: String,
    },
    /// An scp-like address has an absolute path that starts with `/~`, which an `ssh://` URL would
    /// read as a home directory.
    #[error(
        "`{}` has a path that starts with `/~`, which an `ssh://` URL reads as a home directory; write the `ssh://` URL instead",
        Untrusted(.url)
    )]
    ScpLikeHomePath {
        /// The text as given, with anything between `://` and the last `@` replaced by `***`.
        url: String,
    },
    /// An `https://` URL has user information, which could carry credentials.
    #[error(
        "`{}` has user information, which an `https://` Git URL must not carry",
        Untrusted(.url)
    )]
    UserInfo {
        /// The text as given, with anything between `://` and the last `@` replaced by `***`.
        url: String,
    },
    /// An `ssh://` URL has a password.
    #[error("`{}` has a password, which a Git URL must not carry", Untrusted(.url))]
    Password {
        /// The text as given, with anything between `://` and the last `@` replaced by `***`.
        url: String,
    },
    /// An `ssh://` URL has an empty user name, one that starts with `-`, or one with a character
    /// other than ASCII letters, digits, `.`, `_`, and `-`.
    #[error("`{}` has an invalid user name", Untrusted(.url))]
    User {
        /// The text as given, with anything between `://` and the last `@` replaced by `***`.
        url: String,
    },
    /// The URL has a query.
    #[error("`{}` has a query, which a Git URL must not carry", Untrusted(.url))]
    Query {
        /// The text as given, with anything between `://` and the last `@` replaced by `***`.
        url: String,
    },
    /// The URL has a fragment.
    #[error("`{}` has a fragment, which a Git URL must not carry", Untrusted(.url))]
    Fragment {
        /// The text as given, with anything between `://` and the last `@` replaced by `***`.
        url: String,
    },
    /// The port is not a number up to 65535.
    #[error("`{}` has a port that is not a number up to 65535", Untrusted(.url))]
    Port {
        /// The text as given, with anything between `://` and the last `@` replaced by `***`.
        url: String,
    },
    /// The host is neither a DNS name nor an IPv6 address in brackets.
    #[error(
        "`{}` has a host that is neither a DNS name nor an IPv6 address in brackets",
        Untrusted(.url)
    )]
    Host {
        /// The text as given, with anything between `://` and the last `@` replaced by `***`.
        url: String,
    },
    /// The host has characters other than ASCII.
    #[error(
        "`{}` has a host that is not ASCII; write it in its `xn--` form",
        Untrusted(.url)
    )]
    NonAsciiHost {
        /// The text as given, with anything between `://` and the last `@` replaced by `***`.
        url: String,
    },
    /// The path is empty, `/`, or on `ssh://` the home directory `/~` or `/~/`, so the URL names no
    /// repository.
    #[error("`{}` names no repository", Untrusted(.url))]
    NoRepository {
        /// The text as given, with anything between `://` and the last `@` replaced by `***`.
        url: String,
    },
    /// The path has a `.` or `..` segment, including percent-encoded dots.
    #[error("`{}` has a path with a `.` or `..` segment", Untrusted(.url))]
    DotSegment {
        /// The text as given, with anything between `://` and the last `@` replaced by `***`.
        url: String,
    },
    /// The path has an empty segment other than one trailing slash.
    #[error("`{}` has a path with an empty segment", Untrusted(.url))]
    EmptySegment {
        /// The text as given, with anything between `://` and the last `@` replaced by `***`.
        url: String,
    },
    /// The path has a character a URI does not allow: one outside ASCII, `[`, `]`, or a `%` that
    /// two hex digits do not follow.
    #[error(
        "`{}` has a path with a character a URL does not allow; escape it as `%XX`",
        Untrusted(.url)
    )]
    PathCharacter {
        /// The text as given, with anything between `://` and the last `@` replaced by `***`.
        url: String,
    },
}

/// `text`, a host with an optional port, split before the port's `:`: after the `]` of an IPv6
/// address in brackets, or at the first `:` of any other host. The port keeps its `:`, and an
/// unclosed `[` leaves the whole text as the host.
pub(crate) fn split_host_port(text: &str) -> (&str, &str) {
    let host_end = if text.starts_with('[') {
        text.find(']').map_or(text.len(), |end| end + 1)
    } else {
        text.find(':').unwrap_or(text.len())
    };
    text.split_at(host_end)
}

/// Checks that `host` is an IPv6 address in brackets or an ASCII DNS name,
/// showing `shown` in errors.
pub(crate) fn check_host(host: &str, shown: &str) -> Result<(), GitUrlError> {
    let valid = match host.strip_prefix('[').and_then(|h| h.strip_suffix(']')) {
        Some(address) => address.parse::<Ipv6Addr>().is_ok(),
        None if !host.is_ascii() => {
            return Err(GitUrlError::NonAsciiHost {
                url: shown.to_owned(),
            });
        }
        None => host.split('.').all(is_dns_label),
    };
    if valid {
        Ok(())
    } else {
        Err(GitUrlError::Host {
            url: shown.to_owned(),
        })
    }
}

/// Returns `input` with everything between its first `://` and its last `@` replaced by `***`,
/// when an `@` follows the `://`.
///
/// That hides user information however it is malformed, even a password with `/`, `?`, or `#` in
/// it, at the cost of also hiding a path with an `@` in it. Text without `://`, such as an
/// scp-like address, is shown as written.
pub(crate) fn without_credentials(input: &str) -> Cow<'_, str> {
    let Some(start) = input.find("://").map(|scheme_end| scheme_end + "://".len()) else {
        return Cow::Borrowed(input);
    };
    match input.rfind('@') {
        Some(at) if at >= start => Cow::Owned(format!("{}***{}", &input[..start], &input[at..])),
        _ => Cow::Borrowed(input),
    }
}

/// Returns the `ssh://` URL that the scp-like address `input` stands for, or `None` when `input`
/// is not one: it has a `transport://`, no `:`, or a `/` before the first `:`, as Git reads it.
///
/// # Errors
///
/// Returns a [`GitUrlError`] showing `shown` when the address has no `ssh://` URL that Git reads
/// the same way.
fn scp_like_to_ssh(input: &str, shown: &str) -> Result<Option<String>, GitUrlError> {
    let url = || shown.to_owned();
    if input.contains("://") {
        return Ok(None);
    }
    let Some(colon) = input.find(':') else {
        return Ok(None);
    };
    if input[..colon].contains('/') {
        return Ok(None);
    }
    // The user and its `@`, if an `@` comes before the first `:`.
    let (user, rest) = input[..colon]
        .find('@')
        .map_or(("", input), |at| input.split_at(at + 1));
    let split = if rest.starts_with('[') {
        rest.find("]:").map(|end| (&rest[..=end], &rest[end + 2..]))
    } else {
        rest.split_once(':')
    };
    let Some((host, path)) = split else {
        return Ok(None);
    };
    if path.starts_with("/~") {
        return Err(GitUrlError::ScpLikeHomePath { url: url() });
    }
    let recognized = is_host_in(host, &RECOGNIZED_GIT_HOSTS);
    // `~user/path` already names a home directory, so it must not move into the user's own.
    let separator = if path.starts_with('/') {
        ""
    } else if recognized || path.starts_with('~') {
        "/"
    } else {
        "/~/"
    };
    Ok(Some(format!("{SSH_PREFIX}{user}{host}{separator}{path}")))
}

#[cfg(test)]
mod tests;
