//! The inputs of `pandra add`: what users have at hand, read into the explicit source it stands
//! for.
//!
//! The text comes from users and from pages they copy URLs from, so every part that reaches
//! `pandra.toml` or a `git` command is checked here: paths stay relative, and ref names follow
//! Git's rules for ref names, so none can be read as an option.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use pandra_package::{RECOGNIZED_GIT_HOSTS, Untrusted, is_relative_path};
use pandra_protocol::{ComponentKind, GitUrl, GitUrlInput, Reference};

use crate::archive::archive_kind;
use crate::definition::GitRef;
use crate::definition::{full_commit, is_https_source_url, sha256_hex};
use crate::plugin::SKILL_MD;

/// The beginning of the URLs a browser shows and HTTPS sources use.
const HTTPS_PREFIX: &str = "https://";

/// The length of a full SHA-1 commit in hexadecimal.
const SHA1_HEX_LENGTH: usize = 40;

/// What a `pandra add` input stands for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AddInput {
    /// A local file or directory, resolved against the current directory.
    Local {
        /// The current directory joined with the input.
        path: PathBuf,
    },
    /// A Git repository.
    Git {
        /// The repository.
        url: GitUrl,
        /// The file or directory in the repository, when the input names it without a ref hint
        /// that still has to be split.
        path: Option<String>,
        /// What decides the ref, or `None` for the default branch.
        git_ref: Option<RefHint>,
    },
    /// An HTTPS file or archive.
    Https {
        /// The `https://` URL.
        url: String,
        /// The member of an archive.
        path: Option<String>,
        /// The declared SHA-256 of the download, 64 lowercase hexadecimal characters.
        sha256: Option<String>,
    },
}

/// What decides the ref of a Git input, which the remote's refs may still have to settle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RefHint {
    /// A ref whose kind the input states: `--tag`, `--branch`, `--rev`, a Codeberg URL, or a
    /// commit page.
    Explicit(GitRef),
    /// The `@ref` of a reference: a tag, a branch, or a full commit.
    FromReference(String),
    /// The segments of a browser URL after `tree`, `blob`, or `src`: a ref, which may contain
    /// `/`, followed by the path.
    FromBrowserPath(Vec<String>),
    /// The segments of a Codeberg URL after `src/branch` or `src/tag`: a ref of that kind, which
    /// may contain `/`, followed by the path; for a release or tag page, the whole tag alone.
    FromBrowserPathOfKind(RefKind, Vec<String>),
}

/// The kind of ref a Codeberg URL, a release page, or a tag page states.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefKind {
    /// `src/tag`.
    Tag,
    /// `src/branch`.
    Branch,
}

/// The ref and path a [`RefHint`] settles on against the remote's refs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedRef {
    /// The ref to write, or `None` for the default branch.
    pub git_ref: Option<GitRef>,
    /// The path a browser URL names after its ref, or `None` for the repository root.
    pub path: Option<String>,
    /// A tag with the branch's name, which the branch was preferred to.
    pub shadowed_tag: Option<String>,
}

/// Why a `pandra add` input cannot be read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AddInputError {
    /// A browser or Git URL with a query.
    #[error("{} has a query, which a Git source cannot record", Untrusted(.input))]
    Query {
        /// The input, without user information.
        input: String,
    },
    /// `--path` with an input that names its own path or is not an archive.
    #[error(
        "--path is allowed only with an archive URL or a repository that names no subdirectory, not with {}",
        Untrusted(.input)
    )]
    PathNotAllowed {
        /// The input, without user information.
        input: String,
    },
    /// A single-file URL given for a skill, which is a directory.
    #[error(
        "{} is a single file, and a skill is a directory: use `--git URL --path DIR` for a Git repository, `--url URL --path DIR` for an archive, or `--instructions` or `--prompt` for a file",
        Untrusted(.input)
    )]
    FileForSkill {
        /// The input, without user information.
        input: String,
    },
    /// A single-file URL given for a plugin, which is a directory.
    #[error(
        "{} is a single file, and a plugin is a directory: use `--git URL --path DIR` for a Git repository or `--url URL --path DIR` for an archive",
        Untrusted(.input)
    )]
    FileForPlugin {
        /// The input, without user information.
        input: String,
    },
    /// A hexadecimal ref shorter than a commit that names no ref.
    #[error(
        "{} names no branch or tag; give the full 40-character commit instead",
        Untrusted(.prefix)
    )]
    ShortCommit {
        /// The abbreviated commit.
        prefix: String,
    },
    /// The ref a browser URL or reference names is not on the remote.
    #[error("the remote has no branch or tag {}", Untrusted(&.segments.join("/")))]
    RefNotFound {
        /// The segments that were tried, joined by `/` in the message.
        segments: Vec<String>,
    },
    /// A host-less `owner/repo` that is not a local directory.
    #[error(
        "{} is not a local directory; for a GitHub repository write github.com/{}",
        Untrusted(.input),
        Untrusted(.input)
    )]
    NotAHost {
        /// The input as given.
        input: String,
    },
    /// Any other input that cannot be read.
    #[error("cannot read {}: {}", Untrusted(.input), Untrusted(.reason))]
    Invalid {
        /// The input, without user information.
        input: String,
        /// Why.
        reason: String,
    },
}

/// Reads the `SOURCE` argument of `pandra add`, with the `--path` given beside it.
///
/// Inputs that start with `.` or `/` are local paths; browser URLs of GitHub, GitLab, Bitbucket,
/// and Codeberg name a repository, a ref, and a path; other `https://` URLs are archives by their
/// suffix, Git repositories on the recognized hosts or with a `.git` suffix or `//`, and single
/// files otherwise; every other form is a Git reference, scp-like addresses included. `path` is
/// the member of an archive, or the path in a repository whose input names none.
///
/// # Errors
///
/// [`AddInputError`] says which rule the input breaks.
pub fn parse_add_input(
    input: &str,
    path: Option<&str>,
    kind: ComponentKind,
    current_dir: &Path,
) -> Result<AddInput, AddInputError> {
    parse_input(input, path, kind, Some(current_dir))
}

/// Reads `input` as [`parse_add_input`] does, without looking for a local file: for matching a
/// selector against the definition's remote sources, which reads no files.
pub(crate) fn parse_remote_input(
    input: &str,
    kind: ComponentKind,
) -> Result<AddInput, AddInputError> {
    parse_input(input, None, kind, None)
}

/// Reads `input`; `current_dir` is where a local source is looked for, or `None` for none.
fn parse_input(
    input: &str,
    path: Option<&str>,
    kind: ComponentKind,
    current_dir: Option<&Path>,
) -> Result<AddInput, AddInputError> {
    let local = current_dir.map(|dir| dir.join(input));
    if input.starts_with(['.', '/']) {
        return match (path, local) {
            (None, Some(local)) => Ok(AddInput::Local { path: local }),
            _ => Err(path_not_allowed(input)),
        };
    }
    if let Some(rest) = input.strip_prefix(HTTPS_PREFIX) {
        return https_input(input, rest, path, kind);
    }
    if !input.contains("://")
        && let Some(local) = local.filter(|local| local.symlink_metadata().is_ok())
    {
        return match path {
            Some(_) => Err(path_not_allowed(input)),
            None => Ok(AddInput::Local { path: local }),
        };
    }
    if !input.contains("://") && !is_host_or_scp(input) {
        return Err(AddInputError::NotAHost {
            input: input.to_owned(),
        });
    }
    reference_input(input, path)
}

/// Reads the input of `--git URL [--path P] [--tag T | --branch B | --rev R]`.
///
/// # Errors
///
/// [`AddInputError::Invalid`] for a URL that is not a Git URL, a path that leaves the repository,
/// or a ref that breaks Git's rules.
pub fn git_input(
    url: &str,
    path: Option<&str>,
    git_ref: Option<GitRef>,
) -> Result<AddInput, AddInputError> {
    let repository = GitUrl::parse(url, GitUrlInput::Argument)
        .map_err(|error| invalid(url, error.to_string()))?;
    let path = path.map(|path| inner_path(url, path)).transpose()?;
    let git_ref = git_ref
        .map(|git_ref| match git_ref {
            GitRef::Rev(rev) => full_commit(&rev)
                .map(GitRef::Rev)
                .map_err(|reason| invalid(url, reason)),
            GitRef::Tag(name) => checked_ref(url, &name).map(|()| GitRef::Tag(name)),
            GitRef::Branch(name) => checked_ref(url, &name).map(|()| GitRef::Branch(name)),
        })
        .transpose()?;
    Ok(AddInput::Git {
        url: repository,
        path,
        git_ref: git_ref.map(RefHint::Explicit),
    })
}

/// Reads the input of `--url URL [--path MEMBER] [--sha256 HEX]`.
///
/// # Errors
///
/// [`AddInputError::Invalid`] for a URL a definition cannot record, a member that leaves the
/// archive, or a digest that is not 64 lowercase hexadecimal characters;
/// [`AddInputError::PathNotAllowed`] for a member of a URL that is not an archive.
pub fn url_input(
    url: &str,
    path: Option<&str>,
    sha256: Option<&str>,
) -> Result<AddInput, AddInputError> {
    let shown = without_credentials(url);
    if !is_https_source_url(url) {
        return Err(AddInputError::Invalid {
            input: shown,
            reason: "an HTTPS source is an `https://` URL with a host and without user information, a fragment, or `.` and `..` segments".to_owned(),
        });
    }
    if path.is_some() && archive_kind(url_path(url)).is_none() {
        return Err(AddInputError::PathNotAllowed { input: shown });
    }
    let path = path.map(|path| inner_path(url, path)).transpose()?;
    let sha256 = sha256
        .map(|hex| sha256_hex(hex).map_err(|reason| invalid(url, format!("--sha256 {reason}"))))
        .transpose()?;
    Ok(AddInput::Https {
        url: url.to_owned(),
        path,
        sha256,
    })
}

/// Settles a ref hint against the remote's tags and branches, as `git ls-remote` lists them.
///
/// A full commit needs no remote. A browser URL's segments are split at the longest prefix that
/// names a branch or tag, so `feature/x/skills/tdd` with a branch `feature/x` is that branch and
/// the path `skills/tdd`. A branch is preferred to a tag of the same name, which is then reported
/// in [`ResolvedRef::shadowed_tag`].
///
/// # Errors
///
/// [`AddInputError::ShortCommit`] for a hexadecimal ref shorter than a commit that names no ref,
/// [`AddInputError::RefNotFound`] for any other ref the remote lacks, and
/// [`AddInputError::Invalid`] for a ref name or path that breaks Git's or the definition's rules.
pub fn resolve_ref_hint(
    hint: Option<&RefHint>,
    tags: &BTreeSet<String>,
    branches: &BTreeSet<String>,
) -> Result<ResolvedRef, AddInputError> {
    let resolved = |git_ref, path| ResolvedRef {
        git_ref,
        path,
        shadowed_tag: None,
    };
    let named = |name: &str| -> Option<(GitRef, Option<String>)> {
        if branches.contains(name) {
            let shadowed = tags.contains(name).then(|| name.to_owned());
            Some((GitRef::Branch(name.to_owned()), shadowed))
        } else if tags.contains(name) {
            Some((GitRef::Tag(name.to_owned()), None))
        } else {
            None
        }
    };
    match hint {
        None => Ok(resolved(None, None)),
        Some(RefHint::Explicit(git_ref)) => Ok(resolved(Some(git_ref.clone()), None)),
        Some(RefHint::FromReference(name)) => {
            if let Some(rev) = commit(name) {
                return Ok(resolved(Some(GitRef::Rev(rev)), None));
            }
            match named(name) {
                Some((git_ref, shadowed_tag)) => Ok(ResolvedRef {
                    git_ref: Some(git_ref),
                    path: None,
                    shadowed_tag,
                }),
                None => Err(not_found(std::slice::from_ref(name))),
            }
        }
        // A full commit is read before the refs, so it never needs one; a URL that states the
        // ref's kind reads a hexadecimal name as that kind of ref instead.
        Some(RefHint::FromBrowserPath(segments)) => split_browser_path(segments, |name: &str| {
            commit(name)
                .map(|rev| (GitRef::Rev(rev), None))
                .or_else(|| named(name))
        }),
        Some(RefHint::FromBrowserPathOfKind(kind, segments)) => {
            let kind_names = match kind {
                RefKind::Tag => tags,
                RefKind::Branch => branches,
            };
            split_browser_path(segments, |name: &str| {
                kind_names.contains(name).then(|| {
                    let name = name.to_owned();
                    let git_ref = match kind {
                        RefKind::Tag => GitRef::Tag(name),
                        RefKind::Branch => GitRef::Branch(name),
                    };
                    (git_ref, None)
                })
            })
        }
    }
}

/// Splits a browser URL's segments at the longest prefix that `named` finds a ref for.
fn split_browser_path(
    segments: &[String],
    named: impl Fn(&str) -> Option<(GitRef, Option<String>)>,
) -> Result<ResolvedRef, AddInputError> {
    let Some(first) = segments.first() else {
        return Err(not_found(segments));
    };
    let joined = |from: usize| {
        let path = segments[from..].join("/");
        if path.is_empty() {
            Ok(None)
        } else {
            inner_path(&path, &path).map(Some)
        }
    };
    for end in (1..=segments.len()).rev() {
        let name = segments[..end].join("/");
        if let Some((git_ref, shadowed_tag)) = named(&name) {
            checked_ref(&name, &name)?;
            return Ok(ResolvedRef {
                git_ref: Some(git_ref),
                path: joined(end)?,
                shadowed_tag,
            });
        }
    }
    if is_short_commit(first) {
        return Err(AddInputError::ShortCommit {
            prefix: first.clone(),
        });
    }
    Err(not_found(segments))
}

/// Reads an `https://` input; `rest` follows the scheme.
fn https_input(
    input: &str,
    rest: &str,
    path: Option<&str>,
    kind: ComponentKind,
) -> Result<AddInput, AddInputError> {
    let recognized = recognized_host(rest);
    if let Some(host) = recognized
        && let Some(browser) = browser_url(input, host, kind)?
    {
        return match path {
            Some(_) => Err(path_not_allowed(input)),
            None => Ok(browser),
        };
    }
    let path_part = url_path(input);
    if archive_kind(path_part).is_some() {
        return url_input(input, path, None);
    }
    // `.git` is judged before an optional `@<ref>`, which the reference parser reads.
    let before_ref = path_part
        .rsplit_once('@')
        .map_or(path_part, |(before, _)| before);
    let repository = recognized.is_some()
        || Path::new(before_ref)
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("git"))
        || path_part.contains("//");
    if repository {
        return reference_input(input, path);
    }
    match kind {
        ComponentKind::Skill => {
            return Err(AddInputError::FileForSkill {
                input: without_credentials(input),
            });
        }
        ComponentKind::Plugin => {
            return Err(AddInputError::FileForPlugin {
                input: without_credentials(input),
            });
        }
        // `add --base` refuses a download itself, and `add --hook` takes no source.
        ComponentKind::Instructions
        | ComponentKind::Prompt
        | ComponentKind::McpServer
        | ComponentKind::Base
        | ComponentKind::Hook => {}
    }
    url_input(input, path, None)
}

/// The host of an `https://` URL, `rest` following the scheme, when it is one of
/// [`RECOGNIZED_GIT_HOSTS`] in any letter case.
fn recognized_host(rest: &str) -> Option<&str> {
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    let host = host.split_once(':').map_or(host, |(host, _)| host);
    RECOGNIZED_GIT_HOSTS
        .iter()
        .any(|known| host.eq_ignore_ascii_case(known))
        .then_some(host)
}

/// Why a `git` value of a definition or a guild file is a page a browser shows rather than a
/// repository, with the keys to write, or `None` when it is no such page.
///
/// The page is read as [`parse_add_input`] reads it, without asking the remote, so the split of
/// a files page's path into a ref and a directory is given as an example. The reason quotes text
/// the file chose: each value suggested after `=` is written by [`toml_string`] and the rest
/// through [`Untrusted`], so the reason can be printed as it is.
pub(crate) fn browser_page_keys(value: &str) -> Option<String> {
    let host = recognized_host(value.strip_prefix(HTTPS_PREFIX)?)?;
    let read = browser_url(value, host, ComponentKind::Base).transpose()?;
    let lead = "is a page a browser shows, not a repository";
    let (url, path, git_ref) = match read {
        Ok(AddInput::Git { url, path, git_ref }) => (url, path, git_ref),
        Ok(AddInput::Local { .. } | AddInput::Https { .. }) => return None,
        Err(error) => {
            let repository = browser_repository(value, host);
            let reason = match (error, &repository) {
                // `pandra add`'s advice of `<repository>@<tag>` is no value of a `git` key.
                (_, Some((_, true))) => "it names no tag; write the tag in `tag`".to_owned(),
                (AddInputError::Invalid { reason, .. }, _) => Untrusted(reason).to_string(),
                (error, _) => error.to_string(),
            };
            return Some(match repository {
                Some((url, _)) => format!(
                    "{lead}: write `git = {}`; {reason}",
                    toml_string(url.as_written())
                ),
                None => format!("{lead}: {reason}"),
            });
        }
    };
    let git = format!("`git = {}`", toml_string(url.as_written()));
    let assign = |key: &str, value: &str| format!("`{key} = {}`", toml_string(value));
    let example = |keys: &str, segments: &[String], key: &str| match segments {
        [name] => format!("with the ref in {keys}, such as {}", assign(key, name)),
        [name, rest @ ..] => format!(
            "with the ref in {keys} and the directory in `path`, such as {} and {}",
            assign(key, name),
            assign("path", &rest.join("/"))
        ),
        [] => String::new(),
    };
    let keys = match (git_ref, path) {
        (Some(RefHint::FromBrowserPath(segments)), _) => {
            example("`tag`, `branch`, or `rev`", &segments, "branch")
        }
        (Some(RefHint::FromBrowserPathOfKind(kind, segments)), _) => {
            let key = match kind {
                RefKind::Tag => "tag",
                RefKind::Branch => "branch",
            };
            match segments.as_slice() {
                [name] => return Some(format!("{lead}: write {git} and {}", assign(key, name))),
                segments => example(&format!("`{key}`"), segments, key),
            }
        }
        (Some(RefHint::Explicit(GitRef::Rev(commit))), Some(path)) => {
            return Some(format!(
                "{lead}: write {git}, {}, and {}",
                assign("rev", &commit),
                assign("path", &path)
            ));
        }
        (Some(RefHint::Explicit(GitRef::Rev(commit))), None) => {
            return Some(format!(
                "{lead}: write {git} and {}",
                assign("rev", &commit)
            ));
        }
        // A browser URL names no other ref.
        (Some(RefHint::Explicit(_) | RefHint::FromReference(_)) | None, _) => String::new(),
    };
    Some(format!("{lead}: write {git} {keys}"))
}

/// The repository a browser URL of `host` names, when its segments name one that is a valid Git
/// URL, and whether its page is one that names no tag, such as the list of releases.
fn browser_repository(input: &str, host: &str) -> Option<(GitUrl, bool)> {
    let without_fragment = input.split_once('#').map_or(input, |(url, _)| url);
    let page = browser_page(without_fragment, &host.to_ascii_lowercase())?;
    let url = GitUrl::parse(&page.repository, GitUrlInput::Argument).ok()?;
    Some((url, matches!(page.page, Page::NoTag)))
}

/// `text` as a TOML basic string that pastes as it is: `"` and `\` escaped, and every character
/// outside printable ASCII written as `\uXXXX` or `\UXXXXXXXX`, so it holds no character a
/// terminal acts on or hides.
fn toml_string(text: &str) -> String {
    let mut quoted = String::with_capacity(text.len() + 2);
    quoted.push('"');
    for c in text.chars() {
        match c {
            '"' | '\\' => {
                quoted.push('\\');
                quoted.push(c);
            }
            ' '..='~' => quoted.push(c),
            c if u32::from(c) <= 0xFFFF => {
                let _ = write!(quoted, "\\u{:04X}", u32::from(c));
            }
            c => {
                let _ = write!(quoted, "\\U{:08X}", u32::from(c));
            }
        }
    }
    quoted.push('"');
    quoted
}

/// A browser URL without its fragment, split where its repository ends.
struct BrowserPage<'a> {
    /// The repository's URL: the scheme, the authority, and the repository's segments.
    repository: String,
    /// The segments of the URL's path.
    segments: Vec<&'a str>,
    /// The page the segments after the repository's show.
    page: Page<'a>,
}

/// Splits a browser URL of `host`, in lower case, at its repository: `None` when its segments
/// show no page and so name a repository.
fn browser_page<'a>(without_fragment: &'a str, host: &str) -> Option<BrowserPage<'a>> {
    let path_start = HTTPS_PREFIX.len()
        + without_fragment[HTTPS_PREFIX.len()..]
            .find('/')
            .unwrap_or(without_fragment.len() - HTTPS_PREFIX.len());
    let (base, path) = without_fragment.split_at(path_start);
    let segments: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    let (repo_end, page) = page(host, &segments)?;
    Some(BrowserPage {
        repository: format!("{base}/{}", segments[..repo_end].join("/")),
        segments,
        page,
    })
}

/// The page of a recognized host that a browser URL shows, after the repository's segments.
enum Page<'a> {
    /// Files at a ref: `tree`, `blob`, or `src`, with the index of the segments that follow it.
    Files(&'a str, usize),
    /// A release or a tag, with the index of the tag's segments.
    Tag(usize),
    /// A commit.
    Commit(&'a str),
    /// The list of releases or tags, or the latest release, which name no tag.
    NoTag,
}

/// Finds the page a browser URL's segments show on `host`, and where the repository ends.
fn page<'a>(host: &str, segments: &[&'a str]) -> Option<(usize, Page<'a>)> {
    let last = |index: usize| segments.len() == index || segments[index..] == [""];
    if host == "gitlab.com" {
        let dash = segments
            .iter()
            .position(|segment| *segment == "-")
            .filter(|&dash| dash >= 2)?;
        let marker = *segments.get(dash + 1)?;
        let page = match marker {
            "tree" | "blob" => Page::Files(marker, dash + 2),
            "tags" | "releases" if last(dash + 2) => Page::NoTag,
            "releases" if segments[dash + 2..] == ["permalink", "latest"] => Page::NoTag,
            "tags" | "releases" => Page::Tag(dash + 2),
            "commit" => Page::Commit(segments.get(dash + 2).copied().unwrap_or_default()),
            _ => return None,
        };
        return Some((dash, page));
    }
    let marker = *segments.get(2)?;
    let page = match (host, marker) {
        ("bitbucket.org" | "codeberg.org", "src") | ("github.com", "tree" | "blob") => {
            Page::Files(marker, 3)
        }
        ("bitbucket.org", "commits") | ("github.com" | "codeberg.org", "commit") => {
            Page::Commit(segments.get(3).copied().unwrap_or_default())
        }
        ("github.com" | "codeberg.org", "releases") if segments.get(3) == Some(&"tag") => {
            if last(4) { Page::NoTag } else { Page::Tag(4) }
        }
        ("github.com" | "codeberg.org", "releases") if last(3) || segments[3..] == ["latest"] => {
            Page::NoTag
        }
        ("github.com" | "codeberg.org", "tags") if last(3) => Page::NoTag,
        _ => return None,
    };
    Some((2, page))
}

/// Reads a browser URL of a recognized host: `None` when the URL shows no files, release, tag,
/// or commit and so names a repository.
fn browser_url(
    input: &str,
    host: &str,
    kind: ComponentKind,
) -> Result<Option<AddInput>, AddInputError> {
    let without_fragment = input.split_once('#').map_or(input, |(url, _)| url);
    let host = host.to_ascii_lowercase();
    let Some(BrowserPage {
        repository,
        segments,
        page,
    }) = browser_page(without_fragment, &host)
    else {
        return Ok(None);
    };
    if without_fragment.contains('?') {
        return Err(AddInputError::Query {
            input: without_credentials(input),
        });
    }
    let url = GitUrl::parse(&repository, GitUrlInput::Argument)
        .map_err(|error| invalid(input, error.to_string()))?;
    let (marker, rest_start) = match page {
        Page::Files(marker, rest_start) => (marker, rest_start),
        Page::Tag(rest_start) => ("tag", rest_start),
        Page::Commit(name) => {
            let Some(rev) = commit(name) else {
                return Err(if is_short_commit(name) {
                    AddInputError::ShortCommit {
                        prefix: name.to_owned(),
                    }
                } else {
                    invalid(input, "it names no commit")
                });
            };
            return Ok(Some(AddInput::Git {
                url,
                path: None,
                git_ref: Some(RefHint::Explicit(GitRef::Rev(rev))),
            }));
        }
        Page::NoTag => {
            return Err(invalid(
                input,
                format!(
                    "it names no tag; write the repository with the tag, as `{}@<tag>`",
                    without_credentials(&repository)
                ),
            ));
        }
    };
    let mut rest: Vec<String> = segments[rest_start..]
        .iter()
        .map(|segment| (*segment).to_owned())
        .collect();
    if rest.last().is_some_and(String::is_empty) {
        rest.pop();
    }
    if rest
        .iter()
        .any(|segment| segment.is_empty() || segment.contains('%'))
    {
        return Err(invalid(
            input,
            "its path has empty or percent-encoded segments",
        ));
    }
    if marker == "tag" {
        // A release or tag page names the whole tag, which may contain `/`, and no path.
        return Ok(Some(AddInput::Git {
            url,
            path: None,
            git_ref: Some(RefHint::FromBrowserPathOfKind(
                RefKind::Tag,
                vec![rest.join("/")],
            )),
        }));
    }
    if matches!(marker, "blob" | "src")
        && matches!(kind, ComponentKind::Skill | ComponentKind::Plugin)
        && rest.len() > 1
        && rest.last().is_some_and(|name| name == SKILL_MD)
    {
        rest.pop();
    }
    if host == "codeberg.org" {
        return codeberg(input, url, &rest).map(Some);
    }
    if rest.is_empty() {
        return Err(invalid(input, "it names no ref"));
    }
    Ok(Some(AddInput::Git {
        url,
        path: None,
        git_ref: Some(RefHint::FromBrowserPath(rest)),
    }))
}

/// Reads the part of a Codeberg URL after `src`: `branch`, `tag`, or `commit`, the ref, and the
/// path.
fn codeberg(input: &str, url: GitUrl, rest: &[String]) -> Result<AddInput, AddInputError> {
    let (Some(kind), Some(name)) = (rest.first(), rest.get(1)) else {
        return Err(invalid(input, "it names no branch, tag, or commit"));
    };
    let ref_kind = match kind.as_str() {
        "branch" => RefKind::Branch,
        "tag" => RefKind::Tag,
        "commit" => {
            let Some(rev) = commit(name) else {
                return Err(AddInputError::ShortCommit {
                    prefix: name.clone(),
                });
            };
            let path = rest[2..].join("/");
            let path = if path.is_empty() {
                None
            } else {
                Some(inner_path(input, &path)?)
            };
            return Ok(AddInput::Git {
                url,
                path,
                git_ref: Some(RefHint::Explicit(GitRef::Rev(rev))),
            });
        }
        _ => return Err(invalid(input, "it names no branch, tag, or commit")),
    };
    Ok(AddInput::Git {
        url,
        path: None,
        git_ref: Some(RefHint::FromBrowserPathOfKind(ref_kind, rest[1..].to_vec())),
    })
}

/// Reads a Git reference as the command line routes it.
fn reference_input(input: &str, path: Option<&str>) -> Result<AddInput, AddInputError> {
    let without_fragment = input.split_once('#').map_or(input, |(url, _)| url);
    if without_fragment.contains('?') {
        return Err(AddInputError::Query {
            input: without_credentials(input),
        });
    }
    let reference = match Reference::parse(without_fragment) {
        Ok(Reference::Git(reference)) => reference,
        Ok(_) => {
            return Err(invalid(
                input,
                "it is neither a local path, a Git repository, nor an HTTPS URL",
            ));
        }
        Err(error) => {
            return Err(AddInputError::Invalid {
                input: without_credentials(input),
                reason: error.to_string(),
            });
        }
    };
    let path = match (reference.subdir, path) {
        (Some(_), Some(_)) => return Err(path_not_allowed(input)),
        (Some(subdir), None) => Some(subdir),
        (None, path) => path.map(|path| inner_path(input, path)).transpose()?,
    };
    let git_ref = reference
        .git_ref
        .map(|name| checked_ref(input, &name).map(|()| RefHint::FromReference(name)))
        .transpose()?;
    Ok(AddInput::Git {
        url: reference.repository,
        path,
        git_ref,
    })
}

/// Whether text without a scheme is routed to a host or is an scp-like address, as references
/// are: a first segment with `.` or `:`, `localhost`, or a bracketed IPv6 address.
fn is_host_or_scp(input: &str) -> bool {
    let first = input.split('/').next().unwrap_or_default();
    first.contains(['.', ':']) || first == "localhost" || first.starts_with('[')
}

/// Accepts a path inside a repository or an archive: relative, without empty, `.`, or `..`
/// segments.
fn inner_path(input: &str, path: &str) -> Result<String, AddInputError> {
    let path = path.trim_suffix('/');
    if is_relative_path(path) {
        Ok(path.to_owned())
    } else {
        Err(invalid(
            input,
            "a path must be relative, without empty, `.`, or `..` segments",
        ))
    }
}

/// Checks a ref name against Git's rules for ref names (`git check-ref-format`), so that it can
/// never be read as an option or change the meaning of a refspec.
fn checked_ref(input: &str, name: &str) -> Result<(), AddInputError> {
    let bad_component = name.split('/').any(|component| {
        component.is_empty()
            || component.starts_with('.')
            || component
                .rsplit_once('.')
                .is_some_and(|(_, extension)| extension == "lock")
    });
    let bad = name.is_empty()
        || name == "@"
        || name.starts_with('-')
        || name.ends_with('.')
        || name.contains("..")
        || name.contains("@{")
        || name
            .chars()
            .any(|c| c.is_control() || matches!(c, ' ' | '~' | '^' | ':' | '?' | '*' | '[' | '\\'))
        || bad_component;
    if bad {
        Err(invalid(
            input,
            format!("`{name}` is not a valid Git ref name"),
        ))
    } else {
        Ok(())
    }
}

/// The full commit `name` stands for, in lower case, when it is 40 or 64 hexadecimal digits.
fn commit(name: &str) -> Option<String> {
    let lower = name.to_ascii_lowercase();
    full_commit(&lower).ok()
}

/// The error for a ref the remote lacks: a short commit when the only segment tried is
/// hexadecimal.
fn not_found(segments: &[String]) -> AddInputError {
    match segments {
        [single] if is_short_commit(single) => AddInputError::ShortCommit {
            prefix: single.clone(),
        },
        _ => AddInputError::RefNotFound {
            segments: segments.to_vec(),
        },
    }
}

/// Whether `name` is hexadecimal and shorter than a full commit.
fn is_short_commit(name: &str) -> bool {
    !name.is_empty() && name.len() < SHA1_HEX_LENGTH && name.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The path of an `https://` URL, without query and fragment, whose suffix decides whether a
/// download is an archive.
pub fn url_path(url: &str) -> &str {
    let rest = url.trim_prefix(HTTPS_PREFIX);
    let rest = rest.split(['?', '#']).next().unwrap_or_default();
    rest.find('/').map_or("", |slash| &rest[slash..])
}

fn path_not_allowed(input: &str) -> AddInputError {
    AddInputError::PathNotAllowed {
        input: without_credentials(input),
    }
}

fn invalid(input: &str, reason: impl Into<String>) -> AddInputError {
    AddInputError::Invalid {
        input: without_credentials(input),
        reason: reason.into(),
    }
}

/// The input with everything between `://` and the last `@` of the authority replaced by `***`,
/// so that no credentials reach a message.
fn without_credentials(input: &str) -> String {
    let Some((scheme, rest)) = input.split_once("://") else {
        return input.to_owned();
    };
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    match rest[..end].rfind('@') {
        Some(at) => format!("{scheme}://***{}", &rest[at..]),
        None => input.to_owned(),
    }
}
