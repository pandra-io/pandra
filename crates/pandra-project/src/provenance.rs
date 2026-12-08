//! The package's source provenance: the repository URL, the commit, and the project's directory,
//! recorded only when the commit holds exactly the files that go into the package.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use pandra_git::{PathState, Repositories};
use pandra_package::{RECOGNIZED_GIT_HOSTS, SourceProvenance, UriKind, check_provenance_uri};
use pandra_protocol::{GitScheme, GitUrl, GitUrlInput};

use crate::error::{BuildError, BuildWarning, FileProblem, OmitReason, UncommittedFile};
use crate::{DEFINITION_FILE, LOCKFILE};

/// What marks a provenance URI as a Git URI.
const GIT_PREFIX: &str = "git+";
/// The port `https://` uses when a URL names none.
const HTTPS_PORT: u16 = 443;
/// The user name Git hosting services give to SSH access.
const SSH_USER: &str = "git";
/// Converts a remote's URL to the provenance URI that records it, or `None` when the package
/// format cannot record it.
///
/// On the recognized hosts, the spellings of one repository (`https://`, `ssh://git@`, and the
/// scp-like `git@host:path`) become one `git+https://` URI; elsewhere the URL keeps its scheme and
/// path as written, with an scp-like address turned into the `ssh://` URL it stands for, user
/// information removed from `https://`, and a password from `ssh://`.
pub fn provenance_uri(remote_url: &str) -> Option<String> {
    let url = GitUrl::parse(&without_secrets(remote_url), GitUrlInput::Argument).ok()?;
    let uri = if merges_spellings(&url) {
        // One repository has one provenance URI, the one its identity key names.
        format!("{GIT_PREFIX}https://{}", url.identity_key())
    } else {
        let user = url.user().map_or_default(|user| format!("{user}@"));
        let port = url.port().map_or_default(|port| format!(":{port}"));
        let scheme = match url.scheme() {
            GitScheme::Https => "https",
            GitScheme::Ssh => "ssh",
        };
        format!(
            "{GIT_PREFIX}{scheme}://{user}{}{port}{}",
            url.host(),
            url.path()
        )
    };
    check_provenance_uri(&uri, UriKind::Git).ok()?;
    Some(uri)
}

/// Whether the URL is on a recognized host in a spelling that the Git identity rules merge:
/// `https://` with the default port, or `ssh://` for the `git` user without a port.
fn merges_spellings(url: &GitUrl) -> bool {
    if !RECOGNIZED_GIT_HOSTS.contains(&url.host()) {
        return false;
    }
    match url.scheme() {
        GitScheme::Https => url.port().is_none_or(|port| port == HTTPS_PORT),
        GitScheme::Ssh => url.user() == Some(SSH_USER) && url.port().is_none(),
    }
}

/// The URL without user information on `https://` and without the password on `ssh://`, which
/// [`GitUrl`] refuses; other text is left for it to judge.
fn without_secrets(remote_url: &str) -> String {
    let Some((scheme, rest)) = remote_url.split_once("://") else {
        return remote_url.to_owned();
    };
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(authority_end);
    let Some((userinfo, host)) = authority.rsplit_once('@') else {
        return remote_url.to_owned();
    };
    match scheme {
        "https" => format!("{scheme}://{host}{tail}"),
        "ssh" => {
            let user = userinfo.split_once(':').map_or(userinfo, |(user, _)| user);
            format!("{scheme}://{user}@{host}{tail}")
        }
        _ => remote_url.to_owned(),
    }
}

/// The source provenance of a package built from `project_dir`, and the warning that explains why
/// there is none.
///
/// `found` finds the Git repository holding the project, if any, and reads its `HEAD` and status;
/// `packaged` are the absolute paths of the local files that go into the package. Nothing is
/// recorded, silently, outside a repository. Inside one, the package records the first acceptable remote, the commit `HEAD`
/// points to, and the project's directory inside the work tree, but only when every packaged
/// file, `pandra.toml`, and `pandra.lock` is committed unchanged; otherwise the warning says why
/// not.
///
/// # Errors
///
/// [`BuildError::Git`] when the repository cannot be read and [`BuildError::Io`] when a project
/// file cannot be examined.
pub fn source_provenance(
    project_dir: &Path,
    found: &Repositories,
    packaged: &[PathBuf],
) -> Result<(Option<SourceProvenance>, Option<BuildWarning>), BuildError> {
    let Some(repository) = found.discover(project_dir)? else {
        return Ok((None, None));
    };
    let omit = |reason| Ok((None, Some(BuildWarning::ProvenanceOmitted { reason })));
    // Without a remote URL, no remote names the source, and `HEAD` alone tells the two reasons
    // apart: `git status`, which reads the whole work tree, need not run.
    if !repository.has_remote_urls() {
        return omit(match found.head_commit(&repository)? {
            None => OmitReason::NoCommit,
            Some(_) => OmitReason::NoRemote,
        });
    }
    let status = found.status(&repository)?;
    let Some(head) = status.head() else {
        return omit(OmitReason::NoCommit);
    };
    let uri = status
        .remotes()
        .iter()
        .find_map(|remote| provenance_uri(&remote.url));
    let Some(uri) = uri else {
        return omit(OmitReason::NoRemote);
    };
    let path = match project_path(project_dir, repository.work_dir()) {
        Ok(path) => path,
        Err(reason) => return omit(reason),
    };

    let mut files = packaged.to_vec();
    for name in [DEFINITION_FILE, LOCKFILE] {
        let file = project_dir.join(name);
        if exists(&file)? {
            files.push(file);
        }
    }
    let path_states = status.path_states(&files);
    let problems: Vec<UncommittedFile> = files
        .into_iter()
        .zip(path_states)
        .filter_map(|(path, state)| {
            let problem = match state {
                PathState::Clean => return None,
                PathState::Modified => FileProblem::Modified,
                PathState::AssumeUnchanged => FileProblem::AssumeUnchanged,
                PathState::SkipWorktree => FileProblem::SkipWorktree,
                PathState::Untracked => FileProblem::Untracked,
                PathState::Outside => FileProblem::Outside,
            };
            Some(UncommittedFile { path, problem })
        })
        .collect();
    if !problems.is_empty() {
        return omit(OmitReason::Files(problems));
    }
    let provenance = SourceProvenance {
        uri,
        revision: head.to_string(),
        path,
    };
    Ok((Some(provenance), None))
}

/// The project's directory inside the work tree with `/` separators, or `None` at the root.
fn project_path(project_dir: &Path, work_dir: &Path) -> Result<Option<String>, OmitReason> {
    let relative = project_dir.strip_prefix(work_dir).map_err(|_| {
        OmitReason::Files(vec![UncommittedFile {
            path: project_dir.to_owned(),
            problem: FileProblem::Outside,
        }])
    })?;
    let parts = relative
        .iter()
        .map(|part| part.to_str())
        .collect::<Option<Vec<&str>>>()
        .ok_or(OmitReason::NotUtf8Path)?;
    Ok((!parts.is_empty()).then(|| parts.join("/")))
}

/// Whether something exists at `path`, links not followed.
fn exists(path: &Path) -> Result<bool, BuildError> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(source) => Err(BuildError::Io {
            path: path.to_owned(),
            source,
        }),
    }
}
