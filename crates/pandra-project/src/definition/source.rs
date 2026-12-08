//! Sources: where a skill, instructions, or the prompt comes from.

use pandra_package::{UriKind, check_provenance_uri, is_relative_path};
use pandra_protocol::{GitUrl, GitUrlInput, OciReference, Reference};

use super::Content;
use super::parse::{Field, TableAt, Walker, find};
use crate::add_input::browser_page_keys;

/// The keys of a source table, in the order the specification lists them.
pub(crate) const SOURCE_KEYS: &[&str] = &["path", "git", "url", "tag", "branch", "rev", "sha256"];

/// The keys of an instructions or prompt table: a source, or inline text.
const CONTENT_KEYS: &[&str] = &[
    "path", "git", "url", "tag", "branch", "rev", "sha256", "text",
];

/// Makes the [`GitRef`] a reference key names.
type MakeRef = fn(String) -> GitRef;

/// The keys that choose a Git reference, of which a source has at most one, and the reference
/// each makes.
const REFS: [(&str, MakeRef); 3] = [
    ("tag", GitRef::Tag),
    ("branch", GitRef::Branch),
    ("rev", GitRef::Rev),
];

/// The beginning of an HTTPS source's URL.
const HTTPS_PREFIX: &str = "https://";

/// The length of a SHA-256 digest in hexadecimal.
const SHA256_HEX_LENGTH: usize = 64;

/// Where a component comes from; which key is present decides the kind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// A path relative to the project directory, read at build time. It is not absolute, and it
    /// may lead out of the project with `..`.
    Local {
        /// The path as written.
        path: String,
    },
    /// A Git repository, pinned in the lockfile.
    Git {
        /// The repository.
        url: GitUrl,
        /// The file or directory inside the repository, relative and without empty, `.`, or `..`
        /// segments; the root when absent.
        path: Option<String>,
        /// The reference to check out; the default branch when absent.
        git_ref: Option<GitRef>,
    },
    /// A file or archive downloaded over HTTPS, pinned in the lockfile.
    Https {
        /// The `https://` URL, without user information or fragment.
        url: String,
        /// The member of an archive, relative and without empty, `.`, or `..` segments.
        path: Option<String>,
        /// The expected SHA-256 digest of the download, 64 lowercase hexadecimal characters.
        sha256: Option<String>,
    },
    /// An agent's package in a registry.
    Oci {
        /// The reference as the definition writes it.
        written: String,
        /// The reference, with a tag, a digest, or both.
        reference: OciReference,
    },
}

impl Source {
    /// Reports whether the source is fetched (Git, HTTPS, or OCI) rather than read from the
    /// project.
    pub fn is_external(&self) -> bool {
        !matches!(self, Self::Local { .. })
    }

    /// The source as messages and progress name it, a label for people: the URL as written,
    /// then the path when it has one, joined as [`GitUrl::with_subdir`] joins it for Git and with
    /// `//` after one trailing `/` of the URL for HTTPS; or a local path. It is untrusted text,
    /// which a message shows only through `Untrusted`.
    pub fn shown(&self) -> String {
        match self {
            Self::Local { path } => path.clone(),
            Self::Git { url, path, .. } => match path {
                Some(path) => url.with_subdir(path),
                None => url.as_written().to_owned(),
            },
            Self::Https { url, path, .. } => match path {
                Some(path) => format!("{}//{path}", url.trim_suffix('/')),
                None => url.clone(),
            },
            Self::Oci { written, .. } => written.clone(),
        }
    }
}

/// The Git reference a source names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitRef {
    /// `tag`.
    Tag(String),
    /// `branch`.
    Branch(String),
    /// `rev`: a full commit hash, 40 or 64 lowercase hexadecimal characters.
    Rev(String),
}

/// Validates a `[skills.<name>]` table, which is a source.
pub(super) fn skill_source(walker: &mut Walker<'_>, at: &TableAt<'_>) -> Option<Source> {
    let fields = walker.fields(&at.path, at.table, SOURCE_KEYS);
    if refuse_browser_page(walker, &fields) {
        return None;
    }
    source(walker, at, &fields, "needs `path`, `git`, or `url`")
}

/// Validates an `[[instructions]]` entry or the `[prompt]` table, which is a source or
/// inline text.
pub(super) fn content_source(walker: &mut Walker<'_>, at: &TableAt<'_>) -> Option<Content> {
    let fields = walker.fields(&at.path, at.table, CONTENT_KEYS);
    let Some(text) = find(&fields, "text") else {
        if refuse_browser_page(walker, &fields) {
            return None;
        }
        return source(walker, at, &fields, "needs `path`, `git`, `url`, or `text`")
            .map(Content::Source);
    };
    let before = walker.problem_count();
    let text = walker.string(text);
    for field in fields.iter().filter(|field| field.key.get() != "text") {
        walker.invalid_key(field, "cannot be combined with `text`");
    }
    let text = text?;
    (walker.problem_count() == before).then(|| Content::Text(text.to_owned()))
}

/// Refuses a `git` value among `fields` that is a page a browser shows rather than a repository,
/// with the keys to write; `true` when it did, and the caller reads no source from `fields`, so
/// the refusal is the only problem at the key. A lockfile, which only Pandra writes, is not
/// checked.
pub(crate) fn refuse_browser_page(walker: &mut Walker<'_>, fields: &[Field<'_>]) -> bool {
    let Some(field) = find(fields, "git") else {
        return false;
    };
    let Some(reason) = field.item.as_str().and_then(browser_page_keys) else {
        return false;
    };
    walker.invalid_value(field, reason);
    true
}

/// Validates the source keys of a table, whose other keys have been checked; `none` is the reason
/// a table without `path`, `git`, or `url` is invalid.
pub(crate) fn source(
    walker: &mut Walker<'_>,
    at: &TableAt<'_>,
    fields: &[Field<'_>],
    none: &str,
) -> Option<Source> {
    let before = walker.problem_count();
    let git = find(fields, "git").map(|field| (field, git_url(walker, field)));
    let url = find(fields, "url").map(|field| (field, https_url(walker, field)));
    let external = git.is_some() || url.is_some();
    let path = find(fields, "path").and_then(|field| {
        let check = if external { inner_path } else { local_path };
        walker.checked(field, check)
    });
    let mut git_ref = None;
    let mut first_ref: Option<&str> = None;
    for (name, make) in REFS {
        let Some(field) = find(fields, name) else {
            continue;
        };
        let value = if name == "rev" {
            walker.checked(field, full_commit)
        } else {
            walker.string(field).map(str::to_owned)
        };
        if git.is_none() {
            walker.invalid_key(field, "is allowed only with `git`");
        } else if let Some(first) = first_ref {
            walker.invalid_key(field, format!("cannot be combined with `{first}`"));
        }
        first_ref.get_or_insert(name);
        git_ref = value.map(make);
    }
    let sha256 = find(fields, "sha256").and_then(|field| {
        if url.is_none() {
            walker.invalid_key(field, "is allowed only with `url`");
        }
        walker.checked(field, sha256_hex)
    });
    if let (Some(_), Some((field, _))) = (&git, &url) {
        walker.invalid_key(field, "cannot be combined with `git`");
    }
    if !external && find(fields, "path").is_none() {
        walker.invalid(at.offset, &at.path, none);
    }
    if walker.problem_count() != before {
        return None;
    }
    match (git, url) {
        (Some((_, url)), _) => Some(Source::Git {
            url: url?,
            path,
            git_ref,
        }),
        (None, Some((_, url))) => Some(Source::Https {
            url: url?,
            path,
            sha256,
        }),
        (None, None) => path.map(|path| Source::Local { path }),
    }
}

/// Validates the source keys of the `[base]` table, which may be `oci`; `none` is the reason a
/// table without a source is invalid.
pub(crate) fn base_source(
    walker: &mut Walker<'_>,
    at: &TableAt<'_>,
    fields: &[Field<'_>],
    none: &str,
) -> Option<Source> {
    let Some(oci) = find(fields, "oci") else {
        return source(walker, at, fields, none);
    };
    let before = walker.problem_count();
    for field in fields
        .iter()
        .filter(|field| SOURCE_KEYS.contains(&field.key.get()))
    {
        walker.invalid_key(field, "cannot be combined with `oci`");
    }
    let (written, reference) = walker.checked(oci, |text| {
        oci_reference(text)
            .map(|reference| (text.to_owned(), reference))
            .map_err(str::to_owned)
    })?;
    if walker.problem_count() != before {
        return None;
    }
    Some(Source::Oci { written, reference })
}

/// Refuses `url` and `sha256` among `fields`, which a table that takes a project or a package,
/// `what`, does not take.
pub(crate) fn refuse_archive(walker: &mut Walker<'_>, fields: &[Field<'_>], what: &str) {
    for field in fields
        .iter()
        .filter(|field| matches!(field.key.get(), "url" | "sha256"))
    {
        walker.invalid_key(
            field,
            format!("{what} is a project (`path` or `git`) or a package (`oci`)"),
        );
    }
}

/// Reads `text` as an OCI reference with a tag, a digest, or both.
///
/// # Errors
///
/// Why the text is no such reference, worded as a problem's reason.
pub(crate) fn oci_reference(text: &str) -> Result<OciReference, &'static str> {
    match Reference::parse(text) {
        Ok(Reference::Oci(reference)) if reference.is_pinned() => Ok(reference),
        Ok(Reference::Oci(_)) => Err("needs a tag or a digest"),
        // A path, a Git host, a local name, or text `Reference::parse` refuses.
        _ => Err("must be an OCI reference such as `ghcr.io/acme/reviewer:1.2.0`"),
    }
}

/// Reads a `git` value as a Git URL as a definition writes it.
fn git_url(walker: &mut Walker<'_>, field: &Field<'_>) -> Option<GitUrl> {
    walker.checked(field, |url| {
        GitUrl::parse(url, GitUrlInput::Definition).map_err(|error| error.to_string())
    })
}

/// Reads a `url` value: an `https://` URL that a package can record as provenance, so with a host
/// and without user information or fragment.
fn https_url(walker: &mut Walker<'_>, field: &Field<'_>) -> Option<String> {
    walker.checked(field, |url| {
        if is_https_source_url(url) {
            Ok(url.to_owned())
        } else {
            Err(
                "must be an `https://` URL with a host and without user information, a fragment, \
                 or `.` and `..` segments"
                    .to_owned(),
            )
        }
    })
}

/// Whether `url` is an `https://` URL a package can record as provenance: with a host and
/// without user information or fragment.
pub(crate) fn is_https_source_url(url: &str) -> bool {
    url.starts_with(HTTPS_PREFIX)
        && check_provenance_uri(url, UriKind::Https).is_ok()
        && !has_dot_segment(url)
}

/// Whether the path of `url` has a `.` or `..` segment, plain or percent-encoded: URL parsers
/// remove them before the request, so the URL recorded and shown would not be the one fetched.
fn has_dot_segment(url: &str) -> bool {
    let rest = url.trim_prefix(HTTPS_PREFIX);
    let rest = &rest[..rest.find(['?', '#']).unwrap_or(rest.len())];
    let Some((_, path)) = rest.split_once('/') else {
        return false;
    };
    path.split('/').any(|segment| {
        let decoded = segment.to_ascii_lowercase().replace("%2e", ".");
        decoded == "." || decoded == ".."
    })
}

/// Accepts the path of a local source: not empty and not absolute.
pub(super) fn local_path(path: &str) -> Result<String, String> {
    if path.is_empty() || path.starts_with('/') {
        Err("must be a relative path to the project directory".to_owned())
    } else {
        Ok(path.to_owned())
    }
}

/// Accepts a path inside a Git repository or an archive as provenance records it: relative, without
/// empty, `.`, or `..` segments, so it can never leave what it selects from.
fn inner_path(path: &str) -> Result<String, String> {
    if is_relative_path(path) {
        Ok(path.to_owned())
    } else {
        Err("must be a relative path without empty, `.`, or `..` segments".to_owned())
    }
}

/// Accepts a full commit hash: 40 or 64 lowercase hexadecimal characters.
pub(crate) fn full_commit(rev: &str) -> Result<String, String> {
    if pandra_package::is_full_commit(rev) {
        Ok(rev.to_owned())
    } else {
        Err("must be a full commit hash of 40 or 64 lowercase hexadecimal characters".to_owned())
    }
}

/// Accepts a SHA-256 digest written as 64 lowercase hexadecimal characters.
pub(crate) fn sha256_hex(digest: &str) -> Result<String, String> {
    if pandra_package::is_lower_hex(digest, SHA256_HEX_LENGTH) {
        Ok(digest.to_owned())
    } else {
        Err("must be 64 lowercase hexadecimal characters, without a `sha256:` prefix".to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(url: &str, path: Option<&str>) -> Source {
        Source::Git {
            url: GitUrl::parse(url, GitUrlInput::Definition).expect(url),
            path: path.map(str::to_owned),
            git_ref: None,
        }
    }

    fn https(url: &str, path: Option<&str>) -> Source {
        Source::Https {
            url: url.to_owned(),
            path: path.map(str::to_owned),
            sha256: None,
        }
    }

    #[test]
    fn a_source_is_shown_with_its_path_joined_as_its_kind_joins_it() {
        for (name, source, shown) in [
            (
                "git on an owner/name host",
                git("https://github.com/acme/skills", Some("review")),
                "https://github.com/acme/skills/review",
            ),
            (
                "git elsewhere",
                git("https://git.example.com/team/skills.git", Some("review")),
                "https://git.example.com/team/skills.git//review",
            ),
            (
                "git without a path",
                git("https://github.com/acme/skills/", None),
                "https://github.com/acme/skills/",
            ),
            (
                "https archive member",
                https("https://example.com/skills.tar.gz", Some("review")),
                "https://example.com/skills.tar.gz//review",
            ),
            (
                "https archive member after a trailing slash",
                https("https://example.com/skills/", Some("review")),
                "https://example.com/skills//review",
            ),
            (
                "https without a path",
                https("https://example.com/skills/", None),
                "https://example.com/skills/",
            ),
        ] {
            assert_eq!(source.shown(), shown, "{name}");
        }
    }
}
