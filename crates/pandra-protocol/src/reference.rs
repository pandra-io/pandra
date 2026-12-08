//! Agent references: the positional argument of every command that acts on an agent.
//!
//! The text comes from users, scripts, configuration, and agents, and its route decides what is
//! fetched and trusted later, so the classifier is our own and strict: a fixed number of linear
//! passes over the text, without regular expressions.

use pandra_package::{
    Digest, RECOGNIZED_GIT_HOSTS, Untrusted, is_oci_path_component, is_oci_tag, is_scheme,
};

use crate::git_url::{
    OWNER_NAME_HOSTS, SUBDIR_SEPARATOR, check_host, is_host_in, split_host_port,
    without_credentials,
};
use crate::{GitUrl, GitUrlError, GitUrlInput, LocalName};

/// What a reference to a package in the store by digest starts with.
const DIGEST_PREFIX: &str = "sha256:";
/// What ends the scheme of a URL.
const SCHEME_END: &str = "://";
/// The scheme that forces OCI.
const OCI_SCHEME: &str = "oci";
/// The schemes that force Git; Git is fetched only over HTTPS and SSH.
const GIT_SCHEMES: [&str; 4] = ["https", "ssh", "git+https", "git+ssh"];
/// The one host name without `.` or `:` that a scheme-less reference takes as a host.
const LOCALHOST: &str = "localhost";
/// How references and identities name Docker Hub's registry.
const DOCKER_HUB: &str = "docker.io";
/// Other names of Docker Hub's registry, written as [`DOCKER_HUB`].
const DOCKER_HUB_ALIASES: [&str; 2] = ["index.docker.io", "registry-1.docker.io"];

/// An agent reference, routed by its form as the command-line specification lists them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reference {
    /// A project directory or a package file: the input as given, which starts with `.` or `/`.
    LocalPath(String),
    /// A package in the store by its local name.
    LocalName(LocalName),
    /// A local name that runs only while it still names this digest, as in `reviewer@sha256:...`.
    PinnedLocalName {
        /// The local name.
        name: LocalName,
        /// The digest the name must name.
        digest: Digest,
    },
    /// A package in the store by digest.
    Digest(Digest),
    /// A Git repository, with an optional subdirectory and ref.
    Git(GitReference),
    /// An OCI repository, with an optional tag and digest.
    Oci(OciReference),
}

/// A Git reference: the repository, the agent's subdirectory in it, and the ref to fetch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitReference {
    /// The repository URL; a scheme-less reference is an `https://` URL, an scp-like address the
    /// `ssh://` URL it stands for.
    pub repository: GitUrl,
    /// The agent's directory in the repository, without a trailing slash, or `None` for its root.
    pub subdir: Option<String>,
    /// The ref after the last `@`, or `None` for the repository's default branch.
    pub git_ref: Option<String>,
}

/// An OCI reference: the registry, the repository, and an optional tag and digest.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct OciReference {
    /// The registry host in lowercase with its port, if any; Docker Hub is `docker.io`.
    pub registry: String,
    /// The repository path in the registry, such as `acme/reviewer`.
    pub repository: String,
    /// The tag, if any.
    pub tag: Option<String>,
    /// The digest, if any.
    pub digest: Option<Digest>,
}

impl OciReference {
    /// Reports whether the reference names a package by a tag or a digest; without either, a
    /// command fails with `reference_without_tag`.
    pub fn is_pinned(&self) -> bool {
        self.tag.is_some() || self.digest.is_some()
    }
}

impl Reference {
    /// Routes `input` by its form:
    ///
    /// 1. Text that starts with `.` or `/` is a local path.
    /// 2. `https://`, `ssh://`, `git+https://`, and `git+ssh://` force Git, and `oci://` forces
    ///    OCI; any other scheme is refused.
    /// 3. An scp-like address `user@host:path` is Git.
    /// 4. Text with a `/` is routed by its first segment, which must be a host (it has a `.` or a
    ///    `:`, is `localhost`, or is an IPv6 address in brackets): the recognized Git hosts mean
    ///    Git with any port, every other host an OCI registry.
    /// 5. `sha256:` and 64 lowercase hex digits is a digest, a local name followed by `@sha256:`
    ///    and the hex digits is a pinned local name, and anything else must be a local name.
    ///
    /// In a Git reference the ref follows the last `@` after the host, and `//` starts the
    /// subdirectory, as does the third segment on an `owner/name` host.
    ///
    /// # Errors
    ///
    /// Returns a [`ReferenceError`] naming the rule the input breaks. Its `input` hides the user
    /// information behind `***` (everything between `://` and the last `@`, or without a scheme
    /// everything up to the last `@` before the first `/` when that text has a `:`), and its
    /// message shows nothing else of the input, so that no credentials appear however they are
    /// malformed.
    pub fn parse(input: &str) -> Result<Self, ReferenceError> {
        if input.starts_with(['.', '/']) {
            return Ok(Self::LocalPath(input.to_owned()));
        }
        if let Some((scheme, rest)) = input.split_once(SCHEME_END)
            && is_scheme(scheme)
        {
            return Self::with_scheme(input, scheme, rest);
        }
        if let Some((host, path_start)) = scp_like(input) {
            let (base, path) = input.split_at(path_start);
            return git(input, base, host, path).map(Self::Git);
        }
        if let Some(slash) = input.find('/') {
            let (first, path) = input.split_at(slash);
            if !is_host(first) {
                return Err(ReferenceError::NotAHost {
                    input: shown(input),
                });
            }
            // The host decides the route whatever the port, as in `github.com:443/acme/agents`.
            let host = first.split_once(':').map_or(first, |(host, _)| host);
            if is_host_in(host, &RECOGNIZED_GIT_HOSTS) {
                return git(input, &format!("https://{first}"), host, path).map(Self::Git);
            }
            return oci(input, first, &path[1..]).map(Self::Oci);
        }
        let not_a_local_name = || ReferenceError::NotALocalName {
            input: shown(input),
        };
        let invalid_digest = |_| ReferenceError::InvalidDigest {
            input: shown(input),
        };
        if input.starts_with(DIGEST_PREFIX) {
            return input.parse().map(Self::Digest).map_err(invalid_digest);
        }
        if let Some((name, digest)) = input.split_once('@')
            && digest.starts_with(DIGEST_PREFIX)
        {
            let name = LocalName::try_new(name).map_err(|_| not_a_local_name())?;
            let digest = digest.parse().map_err(invalid_digest)?;
            return Ok(Self::PinnedLocalName { name, digest });
        }
        LocalName::try_new(input)
            .map(Self::LocalName)
            .map_err(|_| not_a_local_name())
    }

    /// Routes `input`, whose scheme is `scheme` and whose text after `://` is `rest`.
    fn with_scheme(input: &str, scheme: &str, rest: &str) -> Result<Self, ReferenceError> {
        if scheme == OCI_SCHEME {
            let (registry, path) = rest.split_once('/').unwrap_or((rest, ""));
            return oci(input, registry, path).map(Self::Oci);
        }
        if !GIT_SCHEMES.contains(&scheme) {
            return Err(ReferenceError::InvalidGit {
                input: shown(input),
                reason: "its scheme is not `https://`, `ssh://`, `git+https://`, `git+ssh://`, or `oci://`",
            });
        }
        let authority = &rest[..rest.find('/').unwrap_or(rest.len())];
        let (base, path) = input.split_at(scheme.len() + SCHEME_END.len() + authority.len());
        let host = authority
            .rsplit_once('@')
            .map_or(authority, |(_, host)| host);
        let host = host.split_once(':').map_or(host, |(host, _)| host);
        git(input, base, host, path).map(Self::Git)
    }
}

/// Why text is not a reference.
///
/// Each `input` is the text as given with its user information replaced by `***` (everything
/// between `://` and the last `@`, or without a scheme everything up to the last `@` before the
/// first `/` when that text has a `:`), and every message shows it through [`Untrusted`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ReferenceError {
    /// Text without `/` that is not a local name, a digest, or a pinned local name.
    #[error(
        "`{}` is not a local name: a local name has 1 to 64 characters from [a-z0-9-], starting and ending with a letter or digit, with no `--`",
        Untrusted(.input)
    )]
    NotALocalName {
        /// The text as given, credentials hidden.
        input: String,
    },
    /// Text with a `/` whose first segment is not a host, such as `acme/reviewer`: there are no
    /// Docker Hub short names.
    #[error(
        "`{}` does not start with a host: write `./{}` for a local path or `docker.io/{}` for Docker Hub",
        Untrusted(.input),
        Untrusted(.input),
        Untrusted(.input)
    )]
    NotAHost {
        /// The text as given, credentials hidden.
        input: String,
    },
    /// A Git reference that breaks a rule.
    #[error("`{}` is not a valid Git reference: {reason}", Untrusted(.input))]
    InvalidGit {
        /// The text as given, credentials hidden.
        input: String,
        /// The rule it breaks, which shows nothing of the input.
        reason: &'static str,
    },
    /// An OCI reference that breaks a rule.
    #[error("`{}` is not a valid OCI reference: {reason}", Untrusted(.input))]
    InvalidOci {
        /// The text as given, credentials hidden.
        input: String,
        /// The rule it breaks, which shows nothing of the input.
        reason: &'static str,
    },
    /// A digest, alone or after a local name, that is not `sha256:` and 64 lowercase hex digits.
    #[error(
        "`{}` has a digest that is not `sha256:` followed by 64 lowercase hex digits",
        Untrusted(.input)
    )]
    InvalidDigest {
        /// The text as given, credentials hidden.
        input: String,
    },
}

/// Returns `input` as an error shows it, without user information: after a scheme, everything
/// between `://` and the last `@` becomes `***`; without one, everything up to the last `@` before
/// the first `/` does when it has a `:`, as a password does, as in
/// `***@ghcr.io/acme/reviewer:1` for `user:token@ghcr.io/...`. A name before an `@`, as in
/// `reviewer@sha256:...` or `git@host:path`, stays visible.
fn shown(input: &str) -> String {
    if input
        .split_once(SCHEME_END)
        .is_some_and(|(scheme, _)| is_scheme(scheme))
    {
        return without_credentials(input).into_owned();
    }
    let first_segment = &input[..input.find('/').unwrap_or(input.len())];
    match first_segment.rfind('@') {
        Some(at) if first_segment[..at].contains(':') => format!("***{}", &input[at..]),
        _ => input.to_owned(),
    }
}

/// Reports whether a scheme-less reference's first segment is a host: it has a `.` or a `:`, is
/// `localhost`, or is an IPv6 address in brackets. Whether it is a valid one is checked later.
pub(crate) fn is_host(segment: &str) -> bool {
    segment.contains(['.', ':'])
        || segment.starts_with('[')
        || segment.eq_ignore_ascii_case(LOCALHOST)
}

/// Returns the host of an scp-like address `user@host:path` and where its path starts, or `None`
/// when `input` is not one: an `@` and then a `:` before any `/`, with a host between them and no
/// `:` before the `@`, as Git reads it.
fn scp_like(input: &str) -> Option<(&str, usize)> {
    let head = &input[..input.find('/').unwrap_or(input.len())];
    let (user, after) = head.split_once('@')?;
    if user.contains(':') {
        return None;
    }
    let host_len = if after.starts_with('[') {
        after.find("]:")? + 1
    } else {
        after.find(':')?
    };
    let host = &after[..host_len];
    // The path starts after the user, its `@`, the host, and its `:`.
    is_host(host).then_some((host, user.len() + 1 + host_len + 1))
}

/// Reads a Git reference: `input` is split into `base`, the URL up to the path, `host`, the host
/// name in `base`, and `path`, the rest with the subdirectory and ref.
fn git(input: &str, base: &str, host: &str, path: &str) -> Result<GitReference, ReferenceError> {
    let invalid = |reason| ReferenceError::InvalidGit {
        input: shown(input),
        reason,
    };
    if input.chars().any(char::is_control) {
        return Err(invalid("it has a control character"));
    }
    for (character, reason) in [
        ('\\', "its path has a backslash"),
        ('?', "it has a query"),
        ('#', "it has a fragment"),
    ] {
        if path.contains(character) {
            return Err(invalid(reason));
        }
    }
    let (path, git_ref) = match path.rsplit_once('@') {
        Some((_, "")) => return Err(invalid("its ref after `@` is empty")),
        Some((path, git_ref)) => (path, Some(git_ref)),
        None => (path, None),
    };
    let owner_name = is_host_in(host, &OWNER_NAME_HOSTS);
    let (repository, subdir) = match path.split_once(SUBDIR_SEPARATOR) {
        Some((repository, subdir)) => (repository, Some(subdir)),
        None if owner_name => split_owner_name(path),
        None => (path, None),
    };
    // A trailing slash ends the subdirectory without naming another directory.
    let subdir = subdir.map(|subdir| subdir.trim_suffix('/'));
    if subdir == Some("") {
        return Err(invalid("its subdirectory after `//` is empty"));
    }
    let segments = repository.trim_prefix('/');
    let segments = segments.trim_suffix('/');
    let count = count_segments(segments).map_err(invalid)?;
    if let Some(subdir) = subdir {
        count_segments(subdir).map_err(invalid)?;
    }
    if owner_name && count != 2 {
        return Err(invalid(
            "its repository is not `owner/name`, which every repository on its host is",
        ));
    }
    let repository = GitUrl::parse(&format!("{base}{repository}"), GitUrlInput::Argument)
        .map_err(|error| invalid(url_problem(&error)))?;
    Ok(GitReference {
        repository,
        subdir: subdir.map(str::to_owned),
        git_ref: git_ref.map(str::to_owned),
    })
}

/// Splits `path` on an `owner/name` host after its second segment into the repository and the
/// rest, the subdirectory, if any.
fn split_owner_name(path: &str) -> (&str, Option<&str>) {
    let start = usize::from(path.starts_with('/'));
    let Some((end, _)) = path[start..].match_indices('/').nth(1) else {
        return (path, None);
    };
    let slash = start + end;
    let (repository, subdir) = (&path[..slash], &path[slash + 1..]);
    (repository, (!subdir.is_empty()).then_some(subdir))
}

/// Counts the `/`-separated segments of `path`, which are neither empty, `.`, nor `..`, and have
/// no percent-encoded characters; an empty `path` has none.
///
/// # Errors
///
/// Returns the rule the first bad segment breaks.
fn count_segments(path: &str) -> Result<usize, &'static str> {
    if path.is_empty() {
        return Ok(0);
    }
    path.split('/').try_fold(0, |count, segment| match segment {
        "" => Err("its path has an empty segment"),
        "." | ".." => Err("its path has a `.` or `..` segment"),
        _ if segment.contains('%') => Err("its path has a percent-encoded character"),
        _ => Ok(count + 1),
    })
}

/// Names the problem `error` reports without the URL it shows, which is the part of the reference
/// before its subdirectory and ref: when a password holds a `/`, the `@` that ends the password
/// falls after that part, and the error's own redaction would leave the password visible.
fn url_problem(error: &GitUrlError) -> &'static str {
    match error {
        GitUrlError::Character { .. } => "its repository URL has whitespace or a control character",
        GitUrlError::Scheme { .. } => "its repository is not an `https://` or `ssh://` URL",
        GitUrlError::ScpLike { .. } | GitUrlError::ScpLikeHomePath { .. } => {
            "its scp-like address has no `ssh://` URL that Git reads the same way; write the `ssh://` URL instead"
        }
        GitUrlError::UserInfo { .. } => {
            "it has user information, which an `https://` Git URL must not carry"
        }
        GitUrlError::Password { .. } => "it has a password, which a Git URL must not carry",
        GitUrlError::User { .. } => "it has an invalid user name",
        GitUrlError::Query { .. } => "it has a query",
        GitUrlError::Fragment { .. } => "it has a fragment",
        GitUrlError::Port { .. } => "its port is not a number up to 65535",
        GitUrlError::Host { .. } => {
            "its host is neither a DNS name nor an IPv6 address in brackets"
        }
        GitUrlError::NonAsciiHost { .. } => "its host is not ASCII; write it in its `xn--` form",
        GitUrlError::NoRepository { .. } => "it names no repository",
        GitUrlError::DotSegment { .. } => "its path has a `.` or `..` segment",
        GitUrlError::EmptySegment { .. } => "its path has an empty segment",
        GitUrlError::PathCharacter { .. } => "its path has a character a URL does not allow",
    }
}

/// Reads an OCI reference: `input` with the registry `registry` and the rest `path`.
fn oci(input: &str, registry: &str, path: &str) -> Result<OciReference, ReferenceError> {
    let invalid = |reason| ReferenceError::InvalidOci {
        input: shown(input),
        reason,
    };
    let registry = normalized_registry(registry).map_err(invalid)?;
    let (name, digest) = match path.split_once('@') {
        Some((name, digest)) => {
            let digest = digest.parse::<Digest>().map_err(|_| {
                invalid("its digest is not `sha256:` followed by 64 lowercase hex digits")
            })?;
            (name, Some(digest))
        }
        None => (path, None),
    };
    // The registry is split off, so the only `:` left starts the tag.
    let (repository, tag) = match name.split_once(':') {
        Some((repository, tag)) => (repository, Some(tag)),
        None => (name, None),
    };
    if tag.is_some_and(|tag| !is_oci_tag(tag)) {
        return Err(invalid(
            "its tag is not 1 to 128 characters from [A-Za-z0-9_.-] that start with a letter, digit, or `_`",
        ));
    }
    if repository.is_empty() {
        return Err(invalid("it names no repository"));
    }
    if !repository.split('/').all(is_oci_path_component) {
        return Err(invalid(
            "its repository has a component other than [a-z0-9] runs joined by `.`, `_`, `__`, or `-`",
        ));
    }
    Ok(OciReference {
        registry,
        repository: repository.to_owned(),
        tag: tag.map(str::to_owned),
        digest,
    })
}

/// Checks `registry`, a host with an optional port, and returns it as identities write it: the host
/// in lowercase, and Docker Hub as `docker.io`.
///
/// # Errors
///
/// Returns the rule the registry breaks.
pub fn normalized_registry(registry: &str) -> Result<String, &'static str> {
    let (host, port) = split_host_port(registry);
    // A registry host follows the rules of a Git URL's host; the shown text is never displayed.
    if check_host(host, "").is_err() {
        return Err("its registry is neither a DNS name nor an IPv6 address in brackets");
    }
    let port_ok = port.is_empty()
        || port.strip_prefix(':').is_some_and(|digits| {
            digits.bytes().all(|b| b.is_ascii_digit())
                && digits.parse::<u16>().is_ok_and(|port| port != 0)
        });
    if !port_ok {
        return Err("its registry port is not a number from 1 to 65535");
    }
    let host = host.to_ascii_lowercase();
    if port.is_empty() && DOCKER_HUB_ALIASES.contains(&host.as_str()) {
        return Ok(DOCKER_HUB.to_owned());
    }
    Ok(format!("{host}{port}"))
}
